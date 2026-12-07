/**
 * The next-message suggestion on Telegram: one button under the last page of the Assistant's
 * answer, in every Telegram chat that answer went to. Pressing it sends the suggestion as the
 * user's next message (`pressSuggestion` in `assistant-telegram-inbound.ts`).
 *
 * The suggestion service (`next-message-suggestions.service.ts`) offers a suggestion only after a
 * turn a person typed ended cleanly, and withdraws it ("cleared") the moment anything newer happens
 * in the chat. Its answer and the answer's last page race: the page is sent through the chat's
 * send lane after the turn ends, and the suggestion can come before or after that. So each ended
 * turn is remembered with the turn id it ended on and, per chat, the message its last page went
 * out in once known; a suggestion is put on a page only when both name the same turn. A
 * suggestion withdrawn before its page is sent is never attached at all.
 *
 * Only the Assistant session a chat is bound to gets a button: the mirror reports only its own
 * renderers, which exist only for bound, connected chats. Editing a message's buttons makes no
 * sound, so quiet hours do not apply.
 */
import { chatControl } from "../chat-control/chat-control.ts";
import type { InlineKeyboardButton } from "../telegram/telegram-types.ts";
import type { NextMessageSuggestionService, ShownSuggestion, SuggestionNews } from "../next-message-suggestions/next-message-suggestions.service.ts";
import { nextMessageSuggestions, suggestionSettings } from "../next-message-suggestions/next-message-suggestions-runtime.ts";
import type { AssistantTelegramSendQueue } from "./assistant-telegram-send-queue.ts";
import type { ButtonCodes } from "./assistant-telegram-button-codes.ts";
import type { BridgeAction, SuggestionPress } from "./assistant-telegram-actions.ts";
import { markupTask, suggestionFitsLabel, suggestionLabel } from "./assistant-telegram-suggestion-parts.ts";

/** One ended turn's answer in one chat: the renderer that wrote it, and its last page once sent. */
interface AnswerPage { renderer: object; messageId: number | null; baseRows: InlineKeyboardButton[][] }

interface SessionState {
  /** The latest ended turn this mirror wrote an answer for. */
  answer: { turnId: string | undefined; chats: Map<string, AnswerPage> } | null;
  /** The suggestion shown for the chat, until withdrawn. */
  suggestion: ShownSuggestion | null;
  /** Chats the suggestion's button is on: chat id → the page it is on. */
  attached: Map<string, AnswerPage>;
}

export interface SuggestionButtonsDeps {
  queue: AssistantTelegramSendQueue;
  codes: ButtonCodes<BridgeAction>;
  /** Left out: the running service (`nextMessageSuggestions()`), asked again until there is one. */
  service?: () => Pick<NextMessageSuggestionService, "onNews" | "current"> | null;
  /** Left out: the stored settings. */
  settings?: () => { enabled: boolean; telegram: boolean };
  /** The turn id a session's latest turn opened; left out, the live chat's. */
  turnIdOf?: (sessionId: string) => string | undefined;
}

export class AssistantTelegramSuggestionButtons {
  private readonly sessions = new Map<string, SessionState>();
  private off: (() => void) | null = null;

  constructor(private readonly deps: SuggestionButtonsDeps) {}

  /** Listens to the suggestion service if it is running yet; called again until it is. */
  subscribe(): void {
    if (this.off) return;
    const service = this.service();
    if (!service) return;
    this.off = service.onNews((n) => this.onNews(n));
  }

  detach(): void {
    this.off?.();
    this.off = null;
    this.sessions.clear();
  }

  /** Stops putting buttons in a chat; its lane is emptied by the caller. */
  forgetChat(chatId: string): void {
    for (const s of this.sessions.values()) {
      s.answer?.chats.delete(chatId);
      s.attached.delete(chatId);
    }
  }

  /**
   * A turn ended and its answer is being finished in these chats, by these renderers. Called by the
   * mirror before it finishes them, so a fast last page always finds its turn.
   */
  turnEnded(sessionId: string, renderers: ReadonlyArray<{ chatId: string; renderer: object }>): void {
    this.subscribe();
    // Every chat in PPM ends turns; one never shown on Telegram needs no entry.
    if (!renderers.length && !this.sessions.has(sessionId)) return;
    const state = this.state(sessionId);
    const chats = new Map<string, AnswerPage>();
    for (const { chatId, renderer } of renderers) chats.set(chatId, { renderer, messageId: null, baseRows: [] });
    state.answer = { turnId: this.turnIdOf(sessionId), chats };
    // A suggestion that came before this turn end (Claude's own can) or before the listener was there.
    let current: ShownSuggestion | null = null;
    try { current = this.service()?.current(sessionId) ?? null; } catch { /* none */ }
    if (current && current.id !== state.suggestion?.id) this.suggested(current);
    else this.attachWaiting(sessionId, state);
  }

  /** A renderer's final answer is on the phone; `messageId` holds its last page. */
  pageSent(chatId: string, renderer: object, messageId: number, baseRows: InlineKeyboardButton[][] = []): void {
    for (const [sessionId, state] of this.sessions) {
      const page = state.answer?.chats.get(chatId);
      if (!page || page.renderer !== renderer) continue;
      page.messageId = messageId;
      page.baseRows = baseRows;
      this.attachWaiting(sessionId, state);
      return;
    }
  }

  renamed(oldId: string, newId: string): void {
    const state = this.sessions.get(oldId);
    if (!state) return;
    this.sessions.delete(oldId);
    this.sessions.set(newId, state);
  }

  private onNews(n: SuggestionNews): void {
    if (n.kind === "suggested") this.suggested(n.suggestion);
    else this.cleared(n.sessionId, n.id);
  }

  private suggested(s: ShownSuggestion): void {
    let on = false;
    try {
      const settings = (this.deps.settings ?? suggestionSettings)();
      on = settings.enabled && settings.telegram;
    } catch { /* unreadable settings: no button */ }
    if (!on) return;
    // A press sends the whole suggestion, so the label must show all of it: one too long for a
    // button gets no button rather than one that sends words nobody saw.
    if (!suggestionFitsLabel(s.text)) return;
    const state = this.state(s.sessionId);
    // Offering a new one withdraws the old first, so whatever was attached is already going.
    if (state.suggestion && state.suggestion.id !== s.id) this.removeAll(state);
    state.suggestion = s;
    this.attachWaiting(s.sessionId, state);
  }

  private cleared(sessionId: string, id: string): void {
    const state = this.sessions.get(sessionId);
    if (!state?.suggestion || state.suggestion.id !== id) return;
    this.removeAll(state);
  }

  /** Puts the button on every page of the suggestion's turn that is sent and has none yet. */
  private attachWaiting(sessionId: string, state: SessionState): void {
    const s = state.suggestion;
    const answer = state.answer;
    if (!s || !answer) return;
    // Both name a turn and they differ: the answer is another turn's (Claude's own suggestion can
    // arrive before its turn end reached the mirror), so the button waits for the right one.
    if (s.turnId && answer.turnId && s.turnId !== answer.turnId) return;
    for (const [chatId, page] of answer.chats) {
      if (page.messageId === null || state.attached.has(chatId)) continue;
      const action: SuggestionPress = {
        kind: "suggestion", sessionId, suggestionId: s.id, text: s.text, ...(s.turnId ? { turnId: s.turnId } : {}),
      };
      const data = this.deps.codes.mint(chatId, groupOf(s.id, chatId), action);
      const markup = { inline_keyboard: [...page.baseRows, [{ text: suggestionLabel(s.text), callback_data: data }]] };
      state.attached.set(chatId, page);
      this.deps.queue.enqueue(chatId, markupTask(chatId, page.messageId, markup, "suggestion button", false));
    }
  }

  private removeAll(state: SessionState): void {
    const s = state.suggestion;
    if (!s) return;
    // The codes stay (until pressed, or a day): a press racing the removal is then told the
    // suggestion is out of date, rather than that the button means nothing.
    for (const [chatId, page] of state.attached) {
      if (page.messageId === null) continue;
      const rest = page.baseRows.length ? { inline_keyboard: page.baseRows } : null;
      this.deps.queue.enqueue(chatId, markupTask(chatId, page.messageId, rest, "remove suggestion button", true));
    }
    state.attached.clear();
    state.suggestion = null;
  }

  private state(sessionId: string): SessionState {
    let state = this.sessions.get(sessionId);
    if (!state) {
      // Sessions come and go; a long-running server must not keep one entry per chat ever seen.
      if (this.sessions.size > 500) this.prune();
      this.sessions.set(sessionId, state = { answer: null, suggestion: null, attached: new Map() });
    }
    return state;
  }

  /** Drops the sessions with no button on the phone. */
  private prune(): void {
    for (const [id, s] of this.sessions) if (!s.attached.size) this.sessions.delete(id);
  }

  private service(): Pick<NextMessageSuggestionService, "onNews" | "current"> | null {
    try {
      return (this.deps.service ?? nextMessageSuggestions)();
    } catch {
      return null;
    }
  }

  private turnIdOf(sessionId: string): string | undefined {
    try {
      return this.deps.turnIdOf ? this.deps.turnIdOf(sessionId) : chatControl()?.liveState(sessionId)?.turnId;
    } catch {
      return undefined;
    }
  }
}

/** One suggestion's codes in one chat: spent together (a press, a withdrawal). */
function groupOf(suggestionId: string, chatId: string): string {
  return `suggestion:${suggestionId}:${chatId}`;
}
