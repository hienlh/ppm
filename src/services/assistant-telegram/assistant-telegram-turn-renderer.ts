/**
 * One Assistant turn, written into one Telegram chat as it streams.
 *
 * The turn opens with "…" and is edited as text arrives; the edits go through the chat's send
 * lane, keyed so a burst of text becomes one edit. Near Telegram's 4096-character limit the
 * answer moves on to a new message (cut by `splitTelegramHtml`, which keeps every message valid
 * HTML on its own). Only the answer's own text and, if the setting asks for it, the bare names of
 * the tools it ran are sent — never a tool's input or output — and all of it after
 * `redactForTelegram`.
 *
 * Telegram does not notify anyone about an *edited* message. A turn that took a while (or one
 * started by a watch, which the user did not just ask for) therefore ends with its answer as a
 * new message, so the phone actually buzzes; the message that held the draft is deleted (or, if
 * Telegram refuses, collapsed to a pointer). A short turn's answer simply replaces its "…", which
 * the user is looking at anyway. A turn told to be silent (the user is at PPM, see
 * `assistant-telegram-silence.ts`) sends its new messages without a sound and finishes in place.
 */
import { primeTelegramPathLinks } from "../telegram/telegram-path-links.ts";
import { markdownToTelegramHtml, redactForTelegram, splitTelegramHtml } from "../telegram/telegram-html-format.ts";
import type { TelegramBotClient } from "../telegram/telegram-bot-client.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import type { ChatMessageOrigin } from "../chat-control/chat-control.ts";
import { outcomeOf, type AssistantTelegramSendQueue, type TaskOutcome } from "./assistant-telegram-send-queue.ts";
import type { BridgeStateStore } from "./assistant-telegram-state.ts";

/** A turn longer than this ends with its answer as a new message (see the header). */
export const LONG_TURN_MS = 15_000;
/** Below Telegram's 4096: measured on the HTML, which is never shorter than what Telegram counts. */
export const PAGE_MAX = 4000;
export const PLACEHOLDER = "…";
/** What the draft message becomes when the answer is sent again as a new message. */
export const MOVED_BELOW = "⤵️ <i>Answer below</i>";
const EMPTY_ANSWER = "<i>(no answer)</i>";

export interface TurnRendererDeps {
  queue: AssistantTelegramSendQueue;
  state: BridgeStateStore;
  chatId: string;
  /** Who started the turn: a `watch` turn always ends with a new message. */
  origin: ChatMessageOrigin;
  showToolCalls: () => boolean;
  /** The final answer reached the chat. */
  onDelivered?: () => void;
  now?: () => number;
  /**
   * Whether the turn's new messages go out without a sound, asked as each draft page is sent and
   * once for the final answer. A silent final answer is never re-sent as a new message: that only
   * exists to make the phone buzz. Left out, nothing is silent.
   */
  silent?: (phase: "draft" | "final") => boolean;
  /** Every message the turn sent, draft or final page: what a later reply can be told apart by. */
  onMessage?: (messageId: number) => void;
  /**
   * The final answer is on the phone and this is its last page's message: where a button under the
   * answer goes (the next-message suggestion). Called once, before `onDelivered`.
   */
  onFinal?: (lastMessageId: number) => void;
}

/** `mcp__ppm-assistant__chat_search` and `ppm_assistant:chat_search` are both `chat_search`. */
export function shortToolName(tool: string): string {
  const mcp = /^mcp__.+?__(.+)$/.exec(tool);
  if (mcp) return mcp[1]!;
  const colon = tool.lastIndexOf(":");
  return (colon > 0 ? tool.slice(colon + 1) : tool).slice(0, 60);
}

export class TurnRenderer {
  private md = "";
  /** Already-HTML line closing the answer (how the turn stopped). */
  private footer = "";
  /** What the turn is waiting on right now, shown under the draft only (plain text). */
  private status: string | null = null;
  /** The draft messages, in page order, and the HTML each shows (null once deleted). */
  private readonly ids: number[] = [];
  private readonly shown: Array<string | null> = [];
  /** Pages of the final answer sent as new messages so far (a retried final resumes after them). */
  private finalSent = 0;
  private finished = false;
  /** Whether the final answer goes out silently; decided when it is first written. */
  private finalSilent: boolean | null = null;
  /** A draft page went out without a sound: a final answer that must ring cannot be an edit of it. */
  private silentDraft = false;
  private attempts = 0;
  /** The message the final answer's last page went out in, once it has. */
  private lastFinalId: number | null = null;
  private readonly now: () => number;
  private readonly startedAt: number;
  private readonly key: string;

  constructor(private readonly deps: TurnRendererDeps) {
    this.now = deps.now ?? Date.now;
    this.startedAt = this.now();
    this.key = `turn:${crypto.randomUUID()}`;
  }

  get isFinished(): boolean {
    return this.finished;
  }

  start(): void {
    this.draft();
  }

  text(delta: string): void {
    if (this.finished || !delta) return;
    this.md += delta;
    this.draft();
  }

  tool(name: string): void {
    if (this.finished || !this.deps.showToolCalls()) return;
    this.md += `${this.md && !this.md.endsWith("\n") ? "\n" : ""}🔧 \`${shortToolName(name)}\`\n`;
    this.draft();
  }

  /**
   * A line under the draft saying what the turn waits on (plain text), or null to take it away.
   * Never part of the final answer.
   */
  waiting(note: string | null): void {
    if (this.finished || this.status === note) return;
    this.status = note;
    this.draft();
  }

  /** Ends the turn; `footerHtml` is already escaped (and redacted). */
  finish(footerHtml = ""): void {
    if (this.finished) return;
    this.finished = true;
    this.footer = footerHtml;
    this.deps.queue.enqueue(this.deps.chatId, {
      key: this.key, final: true, label: "answer",
      run: (client) => this.writeFinal(client),
    });
  }

  private draft(): void {
    this.deps.queue.enqueue(this.deps.chatId, {
      key: this.key, final: false, label: "answer draft",
      run: (client) => (this.finished ? Promise.resolve({ kind: "done" } as const) : this.writeDraft(client)),
    });
  }

  private pages(final: boolean): string[] {
    let html = this.md.trim() ? markdownToTelegramHtml(redactForTelegram(this.md.trim())) : "";
    if (this.footer) html += `${html ? "\n\n" : ""}${this.footer}`;
    const pages = html ? splitTelegramHtml(html, PAGE_MAX) : [];
    // The waiting line only ever edits the last page: one that would not fit is left out rather
    // than opening a page (a new message) of its own.
    if (!final && this.status) {
      const line = `⏳ <i>${escapeTelegramHtml(this.status)}</i>`;
      const last = pages.length ? pages[pages.length - 1]! : "";
      const withLine = `${last}${last ? "\n\n" : ""}${line}`;
      if (withLine.length + PLACEHOLDER.length + 1 <= PAGE_MAX) {
        if (pages.length) pages[pages.length - 1] = withLine;
        else pages.push(withLine);
      }
    }
    if (final) return pages.length ? pages : [EMPTY_ANSWER];
    if (!pages.length) return [PLACEHOLDER];
    pages[pages.length - 1] += ` ${escapeTelegramHtml(PLACEHOLDER)}`;
    return pages;
  }

  private async writeDraft(client: TelegramBotClient): Promise<TaskOutcome> {
    this.attempts++;
    const pages = this.pages(false);
    for (let i = 0; i < pages.length; i++) {
      const html = pages[i]!;
      if (i < this.ids.length) {
        if (this.shown[i] === html) continue;
        const res = await client.editMessageText(this.deps.chatId, this.ids[i]!, html);
        if (!res.ok) return outcomeOf(res, this.attempts);
        this.shown[i] = html;
      } else {
        const silent = this.isSilent("draft");
        const sent = await this.sendNew(client, html, "render", silent);
        if (sent.kind !== "done") return sent;
        if (silent) this.silentDraft = true;
      }
    }
    return { kind: "done" };
  }

  private isSilent(phase: "draft" | "final"): boolean {
    try {
      return this.deps.silent?.(phase) ?? false;
    } catch {
      return false;
    }
  }

  private async writeFinal(client: TelegramBotClient): Promise<TaskOutcome> {
    this.attempts++;
    // The final answer's folder and file paths become links into PPM's file browser once
    // checked; drafts go out without them rather than wait on the disk mid-stream.
    await primeTelegramPathLinks(this.md);
    const pages = this.pages(true);
    // Decided at the first attempt, so a retried final answer does not change its mind.
    const quiet = this.finalSilent ??= this.isSilent("final");
    // A final answer that must ring after a silent draft is a new message however short the turn:
    // Telegram never notifies about an edit.
    const asNew = !quiet && (this.silentDraft || this.deps.origin === "watch" || this.now() - this.startedAt > LONG_TURN_MS);
    const inPlace = Math.min(pages.length, asNew ? Math.max(0, this.ids.length - 1) : this.ids.length);
    for (let i = 0; i < inPlace; i++) {
      if (this.shown[i] === pages[i]) continue;
      const res = await client.editMessageText(this.deps.chatId, this.ids[i]!, pages[i]!, { final: true });
      if (!res.ok) return outcomeOf(res, this.attempts);
      this.shown[i] = pages[i]!;
    }
    // The rest goes out as new messages before any draft is removed, so the chat never shows a
    // gap where the answer was.
    for (let i = inPlace + this.finalSent; i < pages.length; i++) {
      const sent = await this.sendNew(client, pages[i]!, null, quiet);
      if (sent.kind !== "done") return sent;
      this.finalSent++;
    }
    // Drafts the answer no longer lives in are deleted; one Telegram will not delete is
    // collapsed to a pointer to the answer below instead.
    for (let i = inPlace; i < this.ids.length; i++) {
      if (this.shown[i] === null || this.shown[i] === MOVED_BELOW) continue;
      if ((await client.deleteMessage(this.deps.chatId, this.ids[i]!)).ok) {
        this.shown[i] = null;
        continue;
      }
      const res = await client.editMessageText(this.deps.chatId, this.ids[i]!, MOVED_BELOW, { final: true });
      if (!res.ok) return outcomeOf(res, this.attempts);
      this.shown[i] = MOVED_BELOW;
    }
    for (const id of this.ids) this.deps.state.remove(this.deps.chatId, "render", id);
    // The last page is a new message when one went out, else the draft it was edited into.
    const lastId = pages.length > inPlace ? this.lastFinalId : this.ids[pages.length - 1] ?? null;
    if (lastId !== null) {
      try { this.deps.onFinal?.(lastId); } catch { /* a listener's failure is not the answer's */ }
    }
    this.deps.onDelivered?.();
    return { kind: "done" };
  }

  /** Sends a message; a draft one is remembered so a restart can mark it as cut off. */
  private async sendNew(client: TelegramBotClient, html: string, remember: "render" | null, silent: boolean): Promise<TaskOutcome> {
    const res = await client.sendMessage(this.deps.chatId, html, silent ? { silent: true } : {});
    if (!res.ok) return outcomeOf(res, this.attempts);
    this.deps.queue.noteSent(this.deps.chatId);
    this.deps.onMessage?.(res.result.message_id);
    if (!remember) this.lastFinalId = res.result.message_id;
    if (remember) {
      this.ids.push(res.result.message_id);
      this.shown.push(html);
      this.deps.state.add(this.deps.chatId, remember, res.result.message_id);
    }
    return { kind: "done" };
  }
}
