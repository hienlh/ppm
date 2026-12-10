/**
 * Wakes no turn answers. When PPM wakes a chat (the memory guard's "Memory is back") or a
 * background task the chat started ends (its notification goes to the CLI), a turn should follow.
 * One that never comes leaves the chat silent for good: on 09/12/2026 chat 97762c36 got both and
 * stood still for nineteen hours. A wake opens a debt; the end of a turn that started after it, or
 * a card the chat shows, pays it. A debt still open {@link WAKE_ANSWER_MS} later, with no turn
 * running, becomes a `wake_unanswered` finding (`child-chat-alerts.ts` decides who hears of it).
 *
 * - A wake queued behind a running turn is not answered by that turn's end (unless that turn had
 *   already ended by the time the wake was announced), and its 5 minutes start when that turn ends.
 *   One inserted into a running turn is answered by its end.
 * - A turn running at the deadline extends it: that turn's end settles the debt either way (a
 *   failed end is told as the failure).
 * - Not caught: a background task that ends inside a running turn is counted as answered by that
 *   turn's end, though the CLI may answer its notification in a turn of its own afterwards.
 * - The end of a background task within {@link STOP_GRACE_MS} of the user stopping the chat is not a
 *   wake: the stop is what ended it, and nothing is owed.
 * - Once told, further wakes of the chat are not told again until a turn ends.
 */
import type { ChatLifecycleEvents } from "../../chat-control/chat-lifecycle.ts";
import { cleanedDetail } from "./child-check-findings.ts";

/** How long a wake may go unanswered. A proposal, not yet tuned on real data. */
export const WAKE_ANSWER_MS = 5 * 60_000;
/** A background task that ends this soon after the user stopped the chat was ended by the stop. */
export const STOP_GRACE_MS = 60_000;
const MAX_TRACKED = 500;

interface Debt { kind: "memory" | "background"; detail: string; at: number; skip: number; told: boolean }

export interface WakeDebtsDeps {
  now(): number;
  resolve(sessionId: string): string;
  /** Whether a turn runs or a card is on screen in the chat now. */
  busy(sessionId: string): boolean;
}

/** A debt due now: the chat and what to say about it. */
export interface DueWake { sessionId: string; since: number; reason: string }

const minutes = (ms: number): number => Math.max(1, Math.round(ms / 60_000));

export function createWakeDebts(deps: WakeDebtsDeps) {
  const debts = new Map<string, Debt>();
  const stoppedAt = new Map<string, number>();
  /** When each chat's last turn ended: tells a `queued` wake whether its turn ended meanwhile. */
  const endedAt = new Map<string, number>();

  const note = <V>(map: Map<string, V>, id: string, value: V): void => {
    map.delete(id);
    map.set(id, value);
    while (map.size > MAX_TRACKED) map.delete(map.keys().next().value!);
  };

  function woken(p: ChatLifecycleEvents["woken"]): void {
    const id = deps.resolve(p.sessionId);
    const now = deps.now();
    const stop = stoppedAt.get(id);
    if (p.kind === "background" && stop !== undefined && now - stop < STOP_GRACE_MS) return;
    const old = debts.get(id);
    if (old?.told) return;
    // The turn it queued behind may have ended while the message was being handed over.
    const behind = p.queued && !(p.sentAt !== undefined && (endedAt.get(id) ?? -Infinity) >= p.sentAt);
    // An untold debt keeps its first wake's time: the chat has owed an answer since then.
    note(debts, id, { kind: p.kind, detail: cleanedDetail(p.detail), at: old?.at ?? now, skip: behind ? 1 : old?.skip ?? 0, told: false });
  }

  function turnEnded(p: ChatLifecycleEvents["turn_ended"]): void {
    if (p.turnStillRunning) return;
    const id = deps.resolve(p.sessionId);
    const now = deps.now();
    note(endedAt, id, now);
    if (p.cancelledBy) {
      note(stoppedAt, id, now);
      debts.delete(id);
      return;
    }
    const debt = debts.get(id);
    if (!debt) return;
    // The turn it waited behind is over: the wake's own turn starts now, and its time with it.
    if (debt.skip > 0) { debt.skip--; debt.at = now; } else debts.delete(id);
  }

  /** The provider renamed the chat: what is kept about it follows the new id. */
  function migrated(oldId: string, newId: string): void {
    for (const map of [debts, stoppedAt, endedAt] as Array<Map<string, unknown>>) {
      const v = map.get(oldId);
      if (v !== undefined) { map.delete(oldId); map.set(newId, v); }
    }
  }

  /** A card on screen is an answer: the chat is waiting on someone who can see it. */
  function cardShown(sessionId: string): void {
    if (debts.size) debts.delete(deps.resolve(sessionId));
  }

  /** Debts past their deadline, untold, with no turn running; `drop` forgets one nobody should hear of. */
  function due(): DueWake[] {
    const now = deps.now();
    const out: DueWake[] = [];
    for (const [id, d] of debts) {
      if (d.told || now - d.at < WAKE_ANSWER_MS || deps.busy(id)) continue;
      const ago = `${minutes(now - d.at)} min ago`;
      const what = d.kind === "memory" ? `PPM woke it ${ago} (${d.detail})` : `${d.detail} ${ago}`;
      out.push({ sessionId: id, since: d.at, reason: `${what} and no turn has answered; it may be stuck` });
    }
    return out;
  }

  return {
    woken, turnEnded, cardShown, due, migrated,
    drop: (sessionId: string): void => { debts.delete(sessionId); },
    told(sessionId: string): void { const d = debts.get(sessionId); if (d) d.told = true; },
    /** Told, and no turn has ended since: the checker's "went idle" would be the same stop. */
    covers: (sessionId: string): boolean => debts.get(sessionId)?.told ?? false,
  };
}
