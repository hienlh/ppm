/**
 * Whether a turn that just ended gets a suggestion. Pure, so every rule has a table test.
 *
 * A suggestion is a reply the person is about to type, so it is only offered when the person is
 * at the chat: the turn was theirs (typed on a PPM screen or on Telegram), it ended normally, and
 * nothing else is waiting on them or still running. Turns PPM or another chat started (schedules,
 * watches, the session tools, extensions, a script) get none — that is what keeps automated chats
 * such as a manager's from spending on suggestions nobody reads.
 */
import type { ChatMessageOrigin } from "../chat-control/chat-control.ts";
import type { SuggestionSkipReason } from "../../shared/next-message-suggestions.ts";

export interface SuggestionGateInput {
  enabled: boolean;
  outcome: "done" | "stopped" | "failed";
  cancelled: boolean;
  turnStillRunning: boolean;
  running: boolean;
  card: boolean;
  queuedCards: number;
  backgroundWork: boolean;
  turnOrigin: ChatMessageOrigin | undefined;
  /** The message came from a socket but a script wrote it (`traceOrigin`). */
  machineSent: boolean;
  planMode: boolean;
  design: boolean;
  usedVault: boolean;
  sensitive: boolean;
  hasContext: boolean;
}

/** Origins that are a person typing. */
const PERSON_ORIGINS: ReadonlySet<ChatMessageOrigin> = new Set<ChatMessageOrigin>(["ws", "telegram"]);

export function suggestionGate(i: SuggestionGateInput): { ok: true } | { ok: false; reason: SuggestionSkipReason } {
  if (!i.enabled) return { ok: false, reason: "disabled" };
  if (i.turnStillRunning || i.running) return { ok: false, reason: "still-running" };
  if (i.cancelled) return { ok: false, reason: "cancelled" };
  if (i.outcome !== "done") return { ok: false, reason: "not-done" };
  if (i.card || i.queuedCards > 0) return { ok: false, reason: "card" };
  if (i.backgroundWork) return { ok: false, reason: "background-work" };
  if (!i.turnOrigin || !PERSON_ORIGINS.has(i.turnOrigin) || i.machineSent) return { ok: false, reason: "not-a-person" };
  if (i.planMode) return { ok: false, reason: "plan-mode" };
  if (i.design) return { ok: false, reason: "design" };
  if (i.usedVault || i.sensitive) return { ok: false, reason: "vault" };
  if (!i.hasContext) return { ok: false, reason: "no-context" };
  return { ok: true };
}
