import type { HardLimitHit } from "../../shared/hard-limit-category.ts";
import type { ApprovalSummary } from "../../shared/assistant-approval.ts";
import type { NormalizedQuestion } from "../../shared/approval-questions.ts";
import type { CardRememberOffer } from "../../shared/remembered-approvals.ts";

/**
 * The approval card a chat session is waiting on, one at a time.
 *
 * Three sources ask: the session's provider (Claude's canUseTool, Codex's command and patch
 * approvals), in a PPM Assistant session the Assistant's tool endpoint, and PPM's own approvals
 * (a `db_execute` change, a session tool's card). They land on the same single card the chat
 * shows. Provider and endpoint cards queue behind each other instead of overwriting: a card
 * replaced by a newer one could never be answered, and its tool call would wait forever. PPM's
 * own approvals are never queued here: each waits in its broker, gives the slot up to any other
 * card, and is shown again once the slot is free (`idle`). They are answered over authenticated
 * HTTP, never through this module.
 *
 * Every way a card leaves goes through {@link PendingApprovals.clear}/{@link PendingApprovals.clearAll},
 * which finish the request on the side that is waiting for it: a provider's request is refused
 * when told to (so its blocked tool call returns), an endpoint request ends with the reason
 * (so its HTTP call answers "not run"), a PPM approval is settled as not allowed when told to.
 * When the shown card leaves, the next one is shown.
 */

export interface PendingApprovalEvent {
  type: "approval_request";
  requestId: string;
  tool: string;
  input: unknown;
  /** Present on an endpoint card: what will happen, built by the server. */
  summary?: ApprovalSummary;
  /**
   * "endpoint" for a request the Assistant's tool endpoint holds, "ppm" for one of PPM's own
   * approvals (answered over HTTP); absent for the provider's own.
   */
  origin?: "endpoint" | "ppm";
  /** A question card's questions in the shape every surface answers by id, whichever provider asked. */
  questions?: NormalizedQuestion[];
  /** What the card offers to remember, worked out by PPM (never taken from the provider). */
  remember?: CardRememberOffer;
  /** The Smart hard limits the call hits, worked out by PPM: why the card asks even in Bypass. */
  hardLimits?: HardLimitHit[];
}

/** Where a session keeps its cards: the one shown and those queued behind it. */
export interface ApprovalSlot {
  pendingApprovalEvent?: PendingApprovalEvent;
  approvalQueue?: PendingApprovalEvent[];
}

/** Why a card went: `code` for the trace, `message` for the agent whose request it was. */
export interface ApprovalEndReason {
  code: string;
  message: string;
}

export interface ClearHow {
  /** Refuse a provider's request, so its blocked tool call returns. Endpoint requests always end. */
  deny?: boolean;
  /** Tell every device the provider's card is gone. An endpoint card is always announced. */
  announce?: boolean;
  /** Only cards from this source. */
  only?: "provider" | "endpoint";
  /** The answer carried by the announcement, when a device answered. */
  approved?: boolean;
  answers?: unknown;
}

export interface PendingApprovalOps {
  /** Puts a card in front of every device showing the session and sends its notification. */
  show(sessionId: string, event: PendingApprovalEvent): void;
  /** Tells every device showing the session that a card is gone. */
  announceResolved(sessionId: string, requestId: string, approved: boolean, answers: unknown): void;
  /** Refuses a provider's request. */
  denyProvider(sessionId: string, requestId: string, reason: ApprovalEndReason): void;
  /** Ends an endpoint request without running what it asked for; a no-op once it has ended. */
  endEndpoint(requestId: string, reason: ApprovalEndReason): void;
  /** Settles the session's PPM approvals as not allowed; their brokers report each one back. */
  denyPpm?(sessionId: string, reason: ApprovalEndReason): void;
  /**
   * A provider or endpoint card went into the queue behind the card shown: it cannot be answered
   * yet, but the chat waits on it too, so a listener may say so. `show` follows once it is in front.
   */
  queued?(sessionId: string, event: PendingApprovalEvent): void;
  /** The slot is empty and nothing is queued: one of PPM's own approvals still waiting may be shown. */
  idle?(sessionId: string, slot: ApprovalSlot): void;
  /**
   * Told of every card that leaves, shown or queued, announced or not, after its request was
   * finished — the one place a listener hears that a card is gone, whatever took it.
   */
  ended?(sessionId: string, event: PendingApprovalEvent, reason: ApprovalEndReason, how: ClearHow): void;
}

export const isEndpointApproval = (event: PendingApprovalEvent): boolean => event.origin === "endpoint";
export const isPpmApproval = (event: PendingApprovalEvent): boolean => event.origin === "ppm";

export function createPendingApprovals(ops: PendingApprovalOps) {
  const all = (slot: ApprovalSlot): PendingApprovalEvent[] =>
    [...(slot.pendingApprovalEvent ? [slot.pendingApprovalEvent] : []), ...(slot.approvalQueue ?? [])];

  function has(slot: ApprovalSlot, requestId: string): boolean {
    return all(slot).some((e) => e.requestId === requestId);
  }

  /**
   * Shows `event` now when nothing is shown, otherwise queues it behind what is. A PPM approval
   * holding the slot gives it up to any other card; a PPM approval offered while another card is
   * shown is not queued (`waiting`): its broker keeps it until the slot is free again.
   */
  function offer(sessionId: string, slot: ApprovalSlot, event: PendingApprovalEvent): "shown" | "queued" | "waiting" | "duplicate" {
    if (has(slot, event.requestId)) return "duplicate";
    const holder = slot.pendingApprovalEvent;
    if (holder && isPpmApproval(holder) && !isPpmApproval(event)) slot.pendingApprovalEvent = undefined;
    if (!slot.pendingApprovalEvent) {
      slot.pendingApprovalEvent = event;
      ops.show(sessionId, event);
      return "shown";
    }
    if (isPpmApproval(event)) return "waiting";
    (slot.approvalQueue ??= []).push(event);
    ops.queued?.(sessionId, event);
    return "queued";
  }

  function promote(sessionId: string, slot: ApprovalSlot): void {
    if (slot.pendingApprovalEvent) return;
    const next = slot.approvalQueue?.shift();
    if (!next) {
      ops.idle?.(sessionId, slot);
      return;
    }
    slot.pendingApprovalEvent = next;
    ops.show(sessionId, next);
  }

  function finish(sessionId: string, event: PendingApprovalEvent, reason: ApprovalEndReason, how: ClearHow): void {
    const endpoint = isEndpointApproval(event);
    if (endpoint) ops.endEndpoint(event.requestId, reason);
    else if (isPpmApproval(event)) { if (how.deny) ops.denyPpm?.(sessionId, reason); }
    else if (how.deny) ops.denyProvider(sessionId, event.requestId, reason);
    if (endpoint || how.announce) ops.announceResolved(sessionId, event.requestId, how.approved ?? false, how.answers ?? null);
    ops.ended?.(sessionId, event, reason, how);
  }

  /** Removes one card; false when the session holds no card with that id. */
  function clear(sessionId: string, slot: ApprovalSlot, requestId: string, reason: ApprovalEndReason, how: ClearHow = {}): boolean {
    let event: PendingApprovalEvent | undefined;
    if (slot.pendingApprovalEvent?.requestId === requestId) {
      event = slot.pendingApprovalEvent;
      slot.pendingApprovalEvent = undefined;
    } else {
      const at = slot.approvalQueue?.findIndex((e) => e.requestId === requestId) ?? -1;
      if (at < 0) return false;
      event = slot.approvalQueue!.splice(at, 1)[0]!;
    }
    finish(sessionId, event, reason, how);
    promote(sessionId, slot);
    return true;
  }

  /** Removes every card (or every card of one source), shown and queued. */
  function clearAll(sessionId: string, slot: ApprovalSlot, reason: ApprovalEndReason, how: ClearHow = {}): void {
    const matches = (e: PendingApprovalEvent) => !how.only || (how.only === "endpoint") === isEndpointApproval(e);
    const going = all(slot).filter(matches);
    if (going.length === 0) return;
    if (slot.pendingApprovalEvent && matches(slot.pendingApprovalEvent)) slot.pendingApprovalEvent = undefined;
    slot.approvalQueue = (slot.approvalQueue ?? []).filter((e) => !matches(e));
    for (const event of going) finish(sessionId, event, reason, how);
    promote(sessionId, slot);
  }

  return { offer, has, clear, clearAll };
}

export type PendingApprovals = ReturnType<typeof createPendingApprovals>;

/** The reasons a card goes without being answered, worded for the agent that asked. */
export const APPROVAL_END = {
  answered: { code: "answered", message: "The user answered." },
  /** An endpoint request that ended by itself — its tool call went away, or its answer window ran out. */
  requestEnded: { code: "request_ended", message: "The request ended before the user answered; not run." },
  /** One of PPM's own cards (a session tool's) gave up: nobody answered before its deadline. */
  expired: { code: "expired", message: "Nobody answered in time; not run." },
  turnStarted: { code: "turn_started", message: "A new turn started before the user answered; not run." },
  turnEnded: { code: "turn_ended", message: "The turn ended before the user answered; not run." },
  superseded: { code: "superseded_by_message", message: "The user sent another message instead of answering; not run." },
  cancelled: { code: "ws_cancel", message: "The user stopped the turn; not run." },
  sessionClosed: { code: "session_closed", message: "The chat was closed before the user answered; not run." },
  /** An extension started the turn and no device was showing the chat to answer it. */
  extensionUnattended: { code: "extension_turn_unattended", message: "An extension started this turn and nobody was there to answer; not run." },
  /** An extension's turn asked a device that left the card unanswered past the deadline. */
  extensionDeadline: { code: "extension_approval_deadline", message: "Nobody answered within the time an extension's turn allows; not run." },
  /** The turn was stopped for a new permission mode before the call ran; the chat asks again in that mode. */
  modeChanged: { code: "mode_changed", message: "The chat's permission mode changed, so the turn was stopped before this ran; it asks again in the new mode." },
} satisfies Record<string, ApprovalEndReason>;
