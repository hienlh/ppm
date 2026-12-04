/**
 * The deferred cards' lifecycle: proposed (the tool call returns at once), answered by the user in
 * PPM (allowed or denied), or expired after a day. Whatever happens, the asking chat is told in a
 * message from PPM, and the card leaves every screen that shows it. See `shared/deferred-approvals.ts`.
 *
 * Every outside effect goes through {@link DeferredApprovalsEnv}, so the rules are tested without a
 * server. The live wiring is `deferred-approvals-live.ts`.
 */
import { createHash } from "node:crypto";
import { createLogger } from "../logger.ts";
import { DEFERRED_APPROVAL_TTL_MS, MAX_DEFERRED_PER_CHAT, type DeferredApprovalKind, type DeferredApprovalView } from "../../shared/deferred-approvals.ts";
import type { SessionCollabApprovalInput } from "../../shared/session-collab.ts";
import type { DeferredApprovalRecord, DeferredApprovalsStore } from "./deferred-approvals-store.ts";

const log = createLogger("deferred-approvals");

/** Decided cards are kept this long, so a late press is told the card was already answered. */
const KEEP_DECIDED_MS = 7 * 24 * 60 * 60_000;

export type DeferredExecution = { status: "allowed" | "stale" | "failed"; message: string };

export interface DeferredApprovalsEnv {
  store: DeferredApprovalsStore;
  now(): number;
  setTimer(fn: () => void, ms: number): () => void;
  newId(): string;
  /** The chat's id as it is known now (a chat renamed by its provider follows its new id). */
  canonical(sessionId: string): string;
  /** Carries out an allowed card. Re-checks everything the card was built on; never throws. */
  execute(record: DeferredApprovalRecord): Promise<DeferredExecution>;
  /** A card appeared: devices showing the chat, the Assistant and Telegram hear of it. */
  shown(record: DeferredApprovalRecord): void;
  /** A card left (`approved` false for a denial, an expiry or a stale/failed run). */
  resolved(record: DeferredApprovalRecord, approved: boolean, reason: string): void;
  /** Tells the chat how its card ended, as a message from PPM. */
  tell(record: DeferredApprovalRecord, text: string): Promise<void>;
}

export interface NewDeferredApproval {
  sessionId: string;
  projectName: string;
  projectPath: string;
  providerId: string;
  kind: DeferredApprovalKind;
  input: SessionCollabApprovalInput;
  payload: unknown;
  dedupeKey: string;
}

export type ProposeResult =
  | { ok: true; id: string; existing: boolean; expiresAt: number }
  | { ok: false; error: string };

export type DeferredAnswerResult =
  | { ok: true; status: DeferredApprovalRecord["status"]; message: string }
  | { ok: false; status: 404 | 409 | 503; error: string };

/** What the user is shown and what runs, as one hash: the card's kind, its summary and its payload. */
export function deferredContentHash(r: Pick<DeferredApprovalRecord, "kind" | "input" | "payload">): string {
  return createHash("sha256").update(JSON.stringify({ kind: r.kind, input: r.input, payload: r.payload })).digest("hex");
}

const view = (r: DeferredApprovalRecord): DeferredApprovalView => ({
  id: r.id, sessionId: r.sessionId, projectName: r.projectName, kind: r.kind, input: r.input,
  createdAt: r.createdAt, expiresAt: r.expiresAt,
});

export function createDeferredApprovals(env: DeferredApprovalsEnv) {
  let records: DeferredApprovalRecord[] = [];
  let loaded = false;
  const timers = new Map<string, () => void>();
  /** Cards being carried out: a second press while the first runs is refused. */
  const inFlight = new Set<string>();

  function ensureLoaded(): void {
    if (loaded) return;
    loaded = true;
    records = env.store.load();
  }

  /**
   * Writes the records. A failure is logged and the in-memory list goes on, except with `strict`,
   * where it is thrown: a card is never carried out before PPM has recorded that it is.
   */
  function persist(strict = false): void {
    const now = env.now();
    records = records.filter((r) => r.status === "waiting" || now - (r.decidedAt ?? r.createdAt) < KEEP_DECIDED_MS);
    try {
      env.store.save(records);
    } catch (e) {
      if (strict) throw e;
      log.warn(`deferred cards not saved: ${(e as Error).message}`);
    }
  }

  function find(id: string): DeferredApprovalRecord | undefined {
    ensureLoaded();
    return records.find((r) => r.id === id);
  }

  function arm(r: DeferredApprovalRecord): void {
    timers.get(r.id)?.();
    timers.set(r.id, env.setTimer(() => { timers.delete(r.id); void expire(r.id); }, Math.max(0, r.expiresAt - env.now())));
  }

  /** Ends a waiting card: records how, persists, and takes it off every screen. */
  function settle(r: DeferredApprovalRecord, status: DeferredApprovalRecord["status"], outcome: string): void {
    r.status = status;
    r.decidedAt = env.now();
    r.outcome = outcome;
    timers.get(r.id)?.();
    timers.delete(r.id);
    persist();
    try { env.resolved(r, status === "allowed", status); } catch (e) { log.warn(`card ${r.id}: could not take it off the screens: ${(e as Error).message}`); }
  }

  async function tell(r: DeferredApprovalRecord, text: string): Promise<void> {
    try { await env.tell(r, text); } catch (e) { log.warn(`card ${r.id}: the chat could not be told how it ended: ${(e as Error).message}`); }
  }

  async function expire(id: string): Promise<void> {
    const r = find(id);
    if (!r || r.status !== "waiting" || inFlight.has(id)) return;
    const outcome = "Nobody answered the card within a day, so nothing was done.";
    settle(r, "expired", outcome);
    log.info(`card ${id} (${r.kind}) of session ${r.sessionId} expired`);
    await tell(r, outcome);
  }

  return {
    /**
     * Loads what a previous run left: waiting cards are armed again, overdue ones expire now. One
     * the server stopped in the middle of carrying out is never run again: whether it got as far
     * as saving is not known, so the chat is told to check.
     */
    start(): void {
      ensureLoaded();
      for (const r of records) {
        if (r.status === "waiting") arm(r);
        else if (r.status === "executing") {
          const outcome = "PPM stopped while carrying this out after the user allowed it, so it may or may not have been "
            + "created. Check the project's schedules (session_schedule_list) before proposing it again.";
          settle(r, "failed", outcome);
          void tell(r, outcome);
        }
      }
    },

    stop(): void {
      for (const cancel of timers.values()) cancel();
      timers.clear();
    },

    /**
     * A new card, or the one already waiting for the same request. Refused past
     * {@link MAX_DEFERRED_PER_CHAT} waiting cards in the chat.
     */
    propose(input: NewDeferredApproval): ProposeResult {
      ensureLoaded();
      const sessionId = env.canonical(input.sessionId);
      const waiting = records.filter((r) => r.status === "waiting" && env.canonical(r.sessionId) === sessionId);
      const same = waiting.find((r) => r.dedupeKey === input.dedupeKey && r.kind === input.kind);
      if (same) return { ok: true, id: same.id, existing: true, expiresAt: same.expiresAt };
      if (waiting.length >= MAX_DEFERRED_PER_CHAT) {
        return {
          ok: false,
          error: `${waiting.length} of this chat's proposals already wait for the user in PPM; nothing new is proposed `
            + "until one of them is answered. PPM tells you in a message when that happens.",
        };
      }
      const now = env.now();
      const r: DeferredApprovalRecord = {
        id: env.newId(), sessionId, projectName: input.projectName, projectPath: input.projectPath, providerId: input.providerId,
        kind: input.kind, input: input.input, payload: input.payload, dedupeKey: input.dedupeKey,
        contentHash: deferredContentHash(input),
        status: "waiting", createdAt: now, expiresAt: now + DEFERRED_APPROVAL_TTL_MS,
      };
      records.push(r);
      persist();
      arm(r);
      try { env.shown(r); } catch (e) { log.warn(`card ${r.id}: could not be announced: ${(e as Error).message}`); }
      log.info(`card ${r.id} (${r.kind}) deferred for session ${sessionId} in project "${r.projectName}"`);
      return { ok: true, id: r.id, existing: false, expiresAt: r.expiresAt };
    },

    /**
     * The user's answer, given in PPM (Telegram may only deny). The chat hears the outcome either way.
     * 404 for an unknown card, 409 for one already decided or being carried out.
     */
    async answer(id: string, approved: boolean): Promise<DeferredAnswerResult> {
      const r = find(id);
      if (!r) return { ok: false, status: 404, error: "This card is not known: it may be from before a reset." };
      if (r.status !== "waiting" || inFlight.has(id)) {
        return { ok: false, status: 409, error: `This card was already ${r.status === "waiting" ? "being carried out" : r.status}.` };
      }
      // Past its deadline but not yet expired (the timer is late after a sleep or a stalled event
      // loop): it expires now, and the press runs nothing.
      if (env.now() >= r.expiresAt) {
        await expire(id);
        return { ok: false, status: 409, error: "This card expired before it was answered, so nothing was done." };
      }
      if (!approved) {
        const outcome = "The user denied it, so nothing was done. Do not propose it again unless they ask for it.";
        settle(r, "denied", outcome);
        log.info(`card ${id} (${r.kind}) of session ${r.sessionId} denied`);
        await tell(r, outcome);
        return { ok: true, status: "denied", message: outcome };
      }
      // What runs must be what was shown: a card whose stored request changed since it was made
      // (the file edited by hand or by another process) runs nothing.
      if (!r.contentHash || r.contentHash !== deferredContentHash(r)) {
        const outcome = "The stored card no longer matches what was shown when it was made, so nothing was done. "
          + "Propose it again if it is still wanted.";
        settle(r, "failed", outcome);
        log.warn(`card ${id} (${r.kind}) of session ${r.sessionId} not run: its stored content changed after it was shown`);
        await tell(r, outcome);
        return { ok: false, status: 409, error: outcome };
      }
      inFlight.add(id);
      // Saved before it runs: a server dying half-way must not leave a card that can be allowed
      // again. If that cannot be saved (a full disk, a rename refused), it does not run at all.
      r.status = "executing";
      try {
        persist(true);
      } catch (e) {
        r.status = "waiting";
        inFlight.delete(id);
        log.warn(`card ${id} (${r.kind}) not run: could not record that it is being carried out: ${(e as Error).message}`);
        return { ok: false, status: 503, error: "PPM could not record that it is carrying this card out, so it did not run it. Try again in a moment." };
      }
      let done: DeferredExecution;
      try {
        done = await env.execute(r);
      } catch (e) {
        done = { status: "failed", message: `It could not be carried out: ${(e as Error).message}` };
      } finally {
        inFlight.delete(id);
      }
      settle(r, done.status, done.message);
      log.info(`card ${id} (${r.kind}) of session ${r.sessionId} ${done.status}`);
      await tell(r, done.message);
      return { ok: true, status: done.status, message: done.message };
    },

    has: (id: string): boolean => !!find(id),
    /** The waiting card, or null once it no longer waits. */
    waiting(id: string): DeferredApprovalView | null {
      const r = find(id);
      return r && r.status === "waiting" ? view(r) : null;
    },
    /** A chat's waiting cards, oldest first. */
    listForSession(sessionId: string): DeferredApprovalView[] {
      ensureLoaded();
      const id = env.canonical(sessionId);
      return records.filter((r) => r.status === "waiting" && env.canonical(r.sessionId) === id).map(view);
    },
    /** Every waiting card (the Assistant's restore after a restart). */
    listWaiting(): DeferredApprovalView[] {
      ensureLoaded();
      return records.filter((r) => r.status === "waiting").map(view);
    },
  };
}

export type DeferredApprovals = ReturnType<typeof createDeferredApprovals>;
