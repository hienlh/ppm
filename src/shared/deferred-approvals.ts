/**
 * Deferred approvals: a card that only PPM's own screen can allow (a script schedule runs code
 * unattended, so its whole script must be read in PPM) never holds the asking AI's tool call. The
 * tool answers "pending" at once and goes on; the card waits in the chat, in the PPM Assistant and
 * on Telegram (as a notice that links to it) for up to a day, and whatever the user decides comes
 * back to the chat later as a message from PPM.
 *
 * Holding the call was what stopped a manager chat for an hour on 03/12/2026: a model reads nothing
 * until its tool call returns, so every message sent to it — the Assistant's included — sat queued
 * while the user, on Telegram, could not allow the card from there.
 */
import type { SessionCollabApprovalInput } from "./session-collab.ts";

/** How long a deferred card waits for the user: it holds nothing, so it may wait a day. */
export const DEFERRED_APPROVAL_TTL_MS = 24 * 60 * 60_000;
/** Deferred cards one chat may have waiting at once; one more is refused until one is answered. */
export const MAX_DEFERRED_PER_CHAT = 3;

/** What a deferred card does once allowed. */
export type DeferredApprovalKind = "create_script";

/** How it ended; `waiting` until then. */
export type DeferredApprovalStatus = "waiting" | "executing" | "allowed" | "denied" | "expired" | "stale" | "failed";

/** A deferred card as the chat and the Assistant show it. */
export interface DeferredApprovalView {
  id: string;
  /** The asking chat, by its canonical id. */
  sessionId: string;
  projectName: string;
  kind: DeferredApprovalKind;
  /** The card, as the chat's own approval slot would show it (`CollabApprovalCard`). */
  input: SessionCollabApprovalInput;
  createdAt: number;
  expiresAt: number;
}

/** Broadcast on `/ws/global` when a chat's deferred cards change; the chat re-reads its list. */
export const DEFERRED_APPROVALS_CHANGED_EVENT = "deferred-approvals:changed";

export interface DeferredApprovalsChangedEvent {
  type: typeof DEFERRED_APPROVALS_CHANGED_EVENT;
  projectName: string;
  sessionId: string;
}

/** Deferred card ids are UUIDs with this prefix, so a request id names its kind of card. */
export const DEFERRED_ID_PREFIX = "deferred-";
export const isDeferredApprovalId = (id: string): boolean =>
  /^deferred-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(id);
