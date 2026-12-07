/**
 * The last few exchanges of every live chat, kept from the chat's own event stream so a
 * suggestion never reads a transcript (a long one costs seconds and GBs to read — see the Known
 * Gotchas on `getSessionMessages`). Every provider's events reach `chatLifecycle` in the same
 * normalised `ChatEvent` shape, which is what makes this provider-agnostic.
 *
 * Kept per exchange: what the person typed (PPM's own blocks and voice markers taken out) and the
 * assistant's top-level text. Never kept: tool calls, tool output, thinking, a subagent's text
 * (`parentToolUseId`). A vault tool call in the turn is remembered as a flag only.
 */
import { decodeMessageBlocks } from "../../shared/chat-message-blocks.ts";
import { voicePlainText } from "../../shared/voice-message.ts";
import { VAULT_TOOLS } from "../../shared/vault.ts";
import type { SuggestionExchange } from "./suggestion-prompt.ts";

/** Exchanges kept per chat: the largest `context_turns` setting. */
export const MAX_KEPT_EXCHANGES = 6;
/** Characters kept of one side of an exchange while it is being written. */
const MAX_SIDE_CHARS = 24_000;
/** A chat nobody touched for this long is forgotten. */
const IDLE_FORGET_MS = 2 * 60 * 60_000;
const MAX_SESSIONS = 500;

interface OpenTurn {
  user: string[];
  assistant: string;
  /** The newest message came from a socket but no person wrote it (a script schedule). */
  machineSent: boolean;
  usedVault: boolean;
}

interface SessionContext {
  done: SuggestionExchange[];
  open: OpenTurn | null;
  touched: number;
}

export interface ClosedTurn {
  exchanges: SuggestionExchange[];
  machineSent: boolean;
  usedVault: boolean;
}

function vaultToolName(tool: unknown): boolean {
  if (typeof tool !== "string") return false;
  // `mcp__ppm-sessions__vault_read` (Claude) or `ppm_sessions:vault_read` (Codex) or the bare name.
  const bare = tool.split(/__|:/).pop() ?? tool;
  return (VAULT_TOOLS as readonly string[]).includes(bare);
}

/** What the person typed, as words: no PPM block (reply quote, turn links), no voice marker. */
export function personText(text: string): string {
  try {
    return voicePlainText(decodeMessageBlocks(text).content).trim();
  } catch {
    return text.trim();
  }
}

function capped(s: string): string {
  return s.length > MAX_SIDE_CHARS ? s.slice(s.length - MAX_SIDE_CHARS) : s;
}

export class SuggestionContextBuffer {
  private sessions = new Map<string, SessionContext>();

  constructor(private now: () => number = Date.now) {}

  private get(sessionId: string): SessionContext {
    let s = this.sessions.get(sessionId);
    if (!s) {
      s = { done: [], open: null, touched: this.now() };
      this.sessions.set(sessionId, s);
      if (this.sessions.size > MAX_SESSIONS) this.forgetIdle(true);
    }
    s.touched = this.now();
    return s;
  }

  userMessage(sessionId: string, text: string, machineSent: boolean): void {
    const s = this.get(sessionId);
    const words = personText(text);
    if (!s.open) s.open = { user: [], assistant: "", machineSent, usedVault: false };
    // A message typed into a running turn joins it; the newest sender decides whose turn it is.
    if (words) {
      s.open.user.push(capped(words));
      while (s.open.user.length > 1 && s.open.user.reduce((n, u) => n + u.length, 0) > MAX_SIDE_CHARS) s.open.user.shift();
    }
    s.open.machineSent = machineSent;
  }

  /** One event the chat sent its browsers. Only top-level text and tool names are looked at. */
  streamEvent(sessionId: string, event: unknown): void {
    if (!event || typeof event !== "object") return;
    const ev = event as { type?: unknown; content?: unknown; parentToolUseId?: unknown; tool?: unknown };
    if (ev.type === "text") {
      if (ev.parentToolUseId || typeof ev.content !== "string") return;
      const s = this.get(sessionId);
      if (!s.open) s.open = { user: [], assistant: "", machineSent: false, usedVault: false };
      s.open.assistant = capped(s.open.assistant + ev.content);
    } else if (ev.type === "tool_use" && vaultToolName(ev.tool)) {
      const s = this.get(sessionId);
      if (!s.open) s.open = { user: [], assistant: "", machineSent: false, usedVault: false };
      s.open.usedVault = true;
    }
  }

  /** The turn ended: its exchange joins the history, which is handed back with how it was sent. */
  closeTurn(sessionId: string): ClosedTurn {
    const s = this.get(sessionId);
    const open = s.open;
    s.open = null;
    // A turn that read the vault is never kept as context: its answer may repeat a value in a form
    // the scrubber does not recognise, and later turns would otherwise send it to the model.
    if (open && !open.usedVault && (open.user.length || open.assistant.trim())) {
      s.done.push({ user: open.user.join("\n\n"), assistant: open.assistant.trim() });
      if (s.done.length > MAX_KEPT_EXCHANGES) s.done.splice(0, s.done.length - MAX_KEPT_EXCHANGES);
    }
    return { exchanges: [...s.done], machineSent: open?.machineSent ?? false, usedVault: open?.usedVault ?? false };
  }

  rename(oldId: string, newId: string): void {
    const s = this.sessions.get(oldId);
    if (!s) return;
    this.sessions.delete(oldId);
    this.sessions.set(newId, s);
  }

  forget(sessionId: string): void {
    this.sessions.delete(sessionId);
  }

  /** Drops chats idle past the limit (and, when `force`, the oldest until under the cap). */
  forgetIdle(force = false): void {
    const cutoff = this.now() - IDLE_FORGET_MS;
    for (const [id, s] of this.sessions) if (s.touched < cutoff) this.sessions.delete(id);
    if (!force || this.sessions.size <= MAX_SESSIONS) return;
    const oldest = [...this.sessions].sort((a, b) => a[1].touched - b[1].touched);
    for (const [id] of oldest.slice(0, this.sessions.size - MAX_SESSIONS)) this.sessions.delete(id);
  }

  size(): number {
    return this.sessions.size;
  }
}
