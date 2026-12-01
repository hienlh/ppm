/**
 * How each PPM Assistant turn started, and whether text from anyone but the user reached it, as
 * the server saw it — the source of the provenance block on every message the Assistant sends a
 * manager chat. Nothing here is read from what the Assistant's AI wrote.
 *
 * A turn is everything from the message that opened it to the chat's `turn_ended`. Its starter is
 * fixed by that first message: the user in PPM, the user on Telegram, or PPM itself (a watch
 * report, a scheduled script) — and a turn PPM began keeps "PPM" even after the user types into
 * it. It is marked untrusted, with the reason, when it carried watch news, a forwarded Telegram
 * message (or a reply quoting one, or quoting a card), or a scheduled script's text, or when the
 * Assistant ran a tool in it that can bring outside
 * text — a file read or search, a shell command, a git, schedule or tunnel read, another chat or a
 * tab (`assistant-outside-text.ts`: every tool but a short allowlist).
 */
import { quotesOutsideText } from "../assistant-telegram/assistant-telegram-reply-quote.ts";
import { chatLifecycle } from "../chat-control/chat-lifecycle.ts";
import { chatControl, type ChatMessageOrigin } from "../chat-control/chat-control.ts";
import { decodeMessageBlocks } from "../../shared/chat-message-blocks.ts";
import {
  normalizeOpening, PROVENANCE_RESTART_CHATS_MAX, type AssistantProvenance, type ProvenanceStartedBy,
} from "../../shared/assistant-provenance.ts";
import { restartChatsCarried } from "../restart-news/restart-news-source.ts";
import type { TraceOrigin } from "../../shared/session-trace.ts";
import { hasForwardedPart } from "../assistant-telegram/assistant-telegram-inbound-text.ts";
import { isAssistantSession } from "./assistant-session.ts";
import { toolUseBringsOutsideText } from "./assistant-outside-text.ts";
import { assistantWakeQueue } from "../assistant-wake/assistant-wake-queue.ts";

/**
 * `restart` is not text from outside: it says the PPM-started turn carries PPM's own restart news,
 * which is what lets a manager chat resume the chats a restart cut off (`manager-context-entry.ts`).
 * `cards`: the turn's context listed cards the user answered, with their titles and choices (a manager's words).
 */
export type UntrustedReason = "news" | "forwarded" | "read" | "scheduled" | "digest" | "late_reply" | "restart" | "cards" | "unknown";

interface TurnRecord {
  startedBy: ProvenanceStartedBy;
  opening?: string;
  reasons: Set<UntrustedReason>;
}

export interface TurnProvenanceDeps {
  isAssistant(sessionId: string): boolean;
  /** Whose message the session's running turn belongs to, from the live chat; undefined when none. */
  liveOrigin(sessionId: string): ChatMessageOrigin | undefined;
  /**
   * The chats of `projectName` that the restart news carried by the session's running wake turn
   * lists (cut off mid-turn, or with their background work stopped), by session id; empty when it
   * carries none for that project.
   */
  restartChatsFor?(sessionId: string, projectName: string): string[];
}

/** Who a message goes to, as far as the provenance cares: the recipient's project. */
export interface ProvenanceRecipient {
  projectName: string;
}

const startedByOrigin = (origin: ChatMessageOrigin | undefined, scripted: boolean): ProvenanceStartedBy =>
  scripted ? "ppm" : origin === "ws" ? "user_ppm" : origin === "telegram" ? "user_telegram" : "ppm";

export function createTurnProvenanceTracker(deps: TurnProvenanceDeps) {
  const turns = new Map<string, TurnRecord>();

  function recordFor(sessionId: string): TurnRecord {
    let rec = turns.get(sessionId);
    if (!rec) {
      // A mark without a message seen first (a restart mid-turn): the live chat says who started it.
      rec = { startedBy: startedByOrigin(deps.liveOrigin(sessionId), false), reasons: new Set(["unknown"]) };
      turns.set(sessionId, rec);
    }
    return rec;
  }

  function markUntrusted(sessionId: string, reason: UntrustedReason): void {
    if (!deps.isAssistant(sessionId)) return;
    const rec = recordFor(sessionId);
    rec.reasons.delete("unknown");
    rec.reasons.add(reason);
  }

  return {
    /** A message entered a chat: the opening one of an Assistant turn fixes who started it. */
    noteMessage(m: { sessionId: string; text: string; origin: ChatMessageOrigin; traceOrigin?: TraceOrigin }): void {
      if (m.origin === "session" || !deps.isAssistant(m.sessionId)) return;
      const scripted = !!m.traceOrigin;
      let rec = turns.get(m.sessionId);
      if (!rec) {
        rec = { startedBy: startedByOrigin(m.origin, scripted), reasons: new Set() };
        turns.set(m.sessionId, rec);
      }
      if (m.origin === "watch") rec.reasons.add("news");
      if (scripted) rec.reasons.add("scheduled");
      if (scripted || (m.origin !== "ws" && m.origin !== "telegram")) return;
      const decoded = decodeMessageBlocks(m.text);
      const body = decoded.content;
      // A reply that quotes a card, or a message someone else wrote, carries their text too: the
      // quote is data, but what the turn then does with it must not count as the user's own ask.
      if (m.origin === "telegram" && decoded.replyTo && quotesOutsideText(decoded.replyTo.messageId)) rec.reasons.add("forwarded");
      // A reply in PPM quotes a bubble as it was: a Telegram message holding a forward is someone else's text too.
      if (decoded.replyTo && hasForwardedPart(decoded.replyTo.quote)) rec.reasons.add("forwarded");
      if (m.origin === "telegram" && hasForwardedPart(body)) {
        // Someone else's words: never quoted as the user's opening.
        rec.reasons.add("forwarded");
        return;
      }
      if (!rec.opening) {
        const opening = normalizeOpening(body);
        if (opening) rec.opening = opening;
      }
    },

    /** Text from outside the user reached the session's running turn. */
    markUntrusted,

    /**
     * The provider is about to run a tool in the session's turn. A file read, a search, a shell
     * command, a web fetch or a subagent can each bring outside text, so the turn is marked
     * before the result comes back; PPM's own tools are judged by their endpoints instead.
     */
    noteToolUse(sessionId: string, event: unknown): void {
      const e = event as { type?: unknown; tool?: unknown } | null;
      if (!e || e.type !== "tool_use" || typeof e.tool !== "string") return;
      if (toolUseBringsOutsideText(e.tool)) markUntrusted(sessionId, "read");
    },

    turnEnded(sessionId: string): void {
      turns.delete(sessionId);
    },

    migrated(from: string, to: string): void {
      const rec = turns.get(from);
      if (!rec) return;
      turns.delete(from);
      turns.set(to, rec);
    },

    /**
     * The provenance block for a message the session sends now. Unknown means untrusted. `restart`
     * is named only for a message to a project whose chats the turn's restart news lists (cut off, or
     * with their background work stopped), and the block then carries those chats' ids: any other
     * recipient in the same turn reads an ordinary status ask.
     */
    provenance(sessionId: string, recipient?: ProvenanceRecipient): AssistantProvenance {
      const rec = turns.get(sessionId) ?? {
        startedBy: startedByOrigin(deps.liveOrigin(sessionId), false), reasons: new Set<UntrustedReason>(["unknown"]),
      };
      // Asked at send time, once the wake queue counts the turn as running; only a turn PPM started.
      let restartChats: string[] = [];
      try {
        if (rec.startedBy === "ppm" && recipient) restartChats = [...new Set(deps.restartChatsFor?.(sessionId, recipient.projectName) ?? [])];
      } catch { /* not marked */ }
      restartChats = restartChats.slice(0, PROVENANCE_RESTART_CHATS_MAX);
      const reasons = [...new Set([...rec.reasons, ...(restartChats.length ? ["restart" as const] : [])])].sort();
      return {
        startedBy: rec.startedBy,
        ...(rec.opening ? { opening: rec.opening } : {}),
        untrusted: reasons.length > 0,
        ...(reasons.length ? { reason: reasons.join(", ") } : {}),
        ...(restartChats.length ? { restartChats } : {}),
      };
    },
  };
}

export type TurnProvenanceTracker = ReturnType<typeof createTurnProvenanceTracker>;

export const assistantTurnProvenance = createTurnProvenanceTracker({
  isAssistant: (sessionId) => isAssistantSession(sessionId),
  liveOrigin: (sessionId) => chatControl()?.liveState(sessionId)?.turnOrigin,
  restartChatsFor: (sessionId, projectName) => restartChatsCarried(assistantWakeQueue, sessionId, projectName),
});

chatLifecycle.on("user_message", (m) => assistantTurnProvenance.noteMessage(m));
chatLifecycle.on("stream", (s) => assistantTurnProvenance.noteToolUse(s.sessionId, s.event));
// A builtin answered mid-turn (`turnStillRunning`) is not the end: forgetting the turn there would
// let the user's next message re-open a PPM-started turn as their own (Full mode reads `startedBy`).
chatLifecycle.on("turn_ended", (e) => { if (!e.turnStillRunning) assistantTurnProvenance.turnEnded(e.sessionId); });
chatLifecycle.on("migrated", (e) => assistantTurnProvenance.migrated(e.oldSessionId, e.newSessionId));
