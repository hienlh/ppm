/**
 * A chat waiting on one of PPM's own cards (a session tool's card, a `db_execute` change, a vault
 * unlock) reads nothing: its tool call holds until the card is answered, for up to an hour. So
 * when a real message reaches such a chat — the user's words from Telegram or the Assistant, the
 * PPM Assistant, another chat — the card is withdrawn: settled as not allowed with nothing done,
 * the call returns, and the chat reads the message. It asks again if it still needs to.
 *
 * Rules (decided 03/12/2026 with the manager):
 * - Only a real message withdraws. PPM's own messages (news, a schedule, restart news, the digest)
 *   never do, or a card could be withdrawn over and over with the user never in time to answer.
 *   Callers pass only those doors; nothing here guesses from the text.
 * - A loop guard: the same request in the same chat (same tool, same input) withdrawn
 *   {@link WITHDRAW_LIMIT} times within {@link WITHDRAW_WINDOW_MS} is kept the next time, and the
 *   message waits behind it with the reason said.
 * - Withdrawing is never answering: nothing runs, and the result tells the AI so in those words.
 * - A late press on a withdrawn card (in PPM or on Telegram) does nothing and says the card was
 *   replaced, naming the card that replaced it when the same request is waiting again.
 *
 * A provider's own card (a Bash approval, a question) is never withdrawn: answering it either way
 * would be deciding for the user.
 */
import { createHash } from "node:crypto";
import { createLogger } from "../../services/logger.ts";
import { ppmApprovals } from "./chat-ppm-approvals.ts";

const log = createLogger("chat");

/** How many times one request may be withdrawn within {@link WITHDRAW_WINDOW_MS} before it is kept. */
export const WITHDRAW_LIMIT = 2;
export const WITHDRAW_WINDOW_MS = 10 * 60_000;
/** Withdrawn cards remembered for a late press; the oldest go first. */
const MAX_REMEMBERED = 500;

/** Who sent the message that withdraws a card. */
export type WithdrawBy = "user" | "assistant" | "session";

const SENDER: Record<WithdrawBy, string> = {
  user: "The user wrote to this chat",
  assistant: "The PPM Assistant sent this chat a message",
  session: "Another chat sent this chat a message",
};

/**
 * What the AI reads in place of an answer. `queued`: the message joins only once this turn is
 * over, so the turn has to end for it to be read.
 */
export function interruptedMessage(by: WithdrawBy, queued: boolean): string {
  return `Interrupted: ${SENDER[by]} while this card waited, so the card was withdrawn and NOTHING was done — `
    + (queued
      ? "the message is delivered when this turn ends. End this turn now (say briefly what you were about to do), read it, "
      : "read that message first (it is next in this chat), ")
    + "then, if this is still needed, ask again with exactly the same request.";
}

/**
 * Fields that change between two asks of the same request: the AI's own words for why (reworded
 * each time) and the card's countdowns. Left out of a request's identity, or a chatty sender could
 * withdraw the same card forever.
 */
const VOLATILE_FIELDS = new Set(["reason", "purpose", "attemptsLeft", "lockedUntil", "retryAfterMs", "expiresAt", "shownAt"]);

function stableInput(value: unknown, depth = 0): unknown {
  if (depth > 8 || !value || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map((v) => stableInput(v, depth + 1));
  return Object.fromEntries(Object.entries(value as Record<string, unknown>)
    .filter(([k]) => !VOLATILE_FIELDS.has(k)).sort(([a], [b]) => a.localeCompare(b))
    .map(([k, v]) => [k, stableInput(v, depth + 1)]));
}

/** A request's identity in a chat: its tool and what it asks for, whatever the request id. */
function requestKey(sessionId: string, event: { tool: string; input: unknown }): string {
  const input = createHash("sha256").update(JSON.stringify(stableInput(event.input ?? null))).digest("hex");
  return `${sessionId}\n${event.tool}\n${input}`;
}

/** When each request was withdrawn lately, by {@link requestKey}. */
const withdrawals = new Map<string, number[]>();
/** Withdrawn cards by request id, for a late press. */
const withdrawn = new Map<string, { sessionId: string; key: string; at: number }>();

function remember(requestId: string, sessionId: string, key: string, at: number): void {
  withdrawn.set(requestId, { sessionId, key, at });
  while (withdrawn.size > MAX_REMEMBERED) withdrawn.delete(withdrawn.keys().next().value!);
  if (withdrawals.size > MAX_REMEMBERED) {
    for (const [k, times] of withdrawals) if (!times.some((t) => at - t < WITHDRAW_WINDOW_MS)) withdrawals.delete(k);
  }
}

export interface WithdrawResult {
  /** Request ids withdrawn. */
  withdrawn: string[];
  /** Cards kept by the loop guard: the message waits behind them. */
  kept: Array<{ requestId: string; tool: string; reason: string }>;
}

/**
 * Withdraws the PPM cards `sessionId` waits on, because a real message from `by` reached it.
 * Call only after the message is in (a refused message withdraws nothing). The loop guard holds
 * back only other AIs' messages: the user's own words always withdraw, since they may well be
 * what the user wants the chat to do instead.
 */
export function withdrawPpmCardsForMessage(sessionId: string, by: WithdrawBy, queued: boolean, now = Date.now()): WithdrawResult {
  const result: WithdrawResult = { withdrawn: [], kept: [] };
  for (const { event, answering, cancel } of ppmApprovals.pendingCards(sessionId)) {
    const key = requestKey(sessionId, event);
    // The user is answering it this moment (a vault password being checked): withdrawing it would
    // throw away an answer they already gave. It settles in a moment either way.
    if (answering) {
      result.kept.push({ requestId: event.requestId, tool: event.tool, reason: "the user is answering it right now, so it settles in a moment" });
      continue;
    }
    const recent = (withdrawals.get(key) ?? []).filter((t) => now - t < WITHDRAW_WINDOW_MS);
    if (by !== "user" && recent.length >= WITHDRAW_LIMIT) {
      withdrawals.set(key, recent);
      const reason = `the same request was already withdrawn ${recent.length} times in the last ${WITHDRAW_WINDOW_MS / 60_000} minutes, `
        + "so this time its card stays and the message waits until the user answers it";
      result.kept.push({ requestId: event.requestId, tool: event.tool, reason });
      log.info(`session=${sessionId} card ${event.requestId} (${event.tool}) kept: ${reason}`);
      continue;
    }
    // Remembered before the cancel: it announces the card's end at once, and Telegram's end line
    // asks whether the card was withdrawn while handling that.
    remember(event.requestId, sessionId, key, now);
    if (!cancel(interruptedMessage(by, queued))) {
      withdrawn.delete(event.requestId);
      continue;
    }
    recent.push(now);
    withdrawals.set(key, recent);
    result.withdrawn.push(event.requestId);
    log.info(`session=${sessionId} card ${event.requestId} (${event.tool}) withdrawn: a message from ${by} arrived`);
  }
  return result;
}

/** What a late press on a withdrawn card is told, or null for a card that was not withdrawn. */
export interface WithdrawnNote {
  message: string;
  sessionId: string;
  /** The card asking the same thing now, when there is one. */
  replacedBy?: string;
}

export function withdrawnCardNote(requestId: string): WithdrawnNote | null {
  const w = withdrawn.get(requestId);
  if (!w) return null;
  const again = ppmApprovals.pendingCards(w.sessionId).find(({ event }) => event.requestId !== requestId && requestKey(w.sessionId, event) === w.key);
  return again
    ? { message: "This card was replaced: a new message reached the chat, so it was withdrawn and nothing was done. The chat asked again — see the new card.", sessionId: w.sessionId, replacedBy: again.event.requestId }
    : { message: "This card was withdrawn when a new message reached the chat, so nothing was done. If the chat still needs it, it asks again with a new card.", sessionId: w.sessionId };
}

/** Tests only: forgets every withdrawal. */
export function resetCardWithdrawals(): void {
  withdrawals.clear();
  withdrawn.clear();
}
