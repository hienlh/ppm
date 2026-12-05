import { dbApprovalBroker } from "../../services/db-ai-tools/db-approval-broker.ts";
import { collabApprovalBroker } from "../../services/session-collab/collab-approval-broker.ts";
import { vaultUnlockBroker } from "../../services/vault/vault-unlock-broker.ts";

/**
 * PPM's own approvals, as the chat's one approval slot sees them: a `db_execute` change, the
 * session tools' cards (create, pair limit, escalation) and the vault's cards. Each is answered over authenticated HTTP,
 * never over the chat socket, and waits behind a provider's own approval rather than replacing it.
 * The slot code in `ws/chat.ts` treats them alike through this one object, so a new kind needs
 * only its broker added here.
 */

interface PpmApprovalBroker {
  has(requestId: string): boolean;
  /** The user's answer is being checked right now (a vault password); absent when a broker answers at once. */
  isAnswering?(requestId: string): boolean;
  pendingEvent(sessionId: string): { type: string; requestId: string; tool: string; input: unknown } | null;
  cancelSession(sessionId: string, message: string): boolean;
}

const brokers: readonly PpmApprovalBroker[] = [dbApprovalBroker, collabApprovalBroker, vaultUnlockBroker];

export const ppmApprovals = {
  /** Whether `requestId` is one of PPM's own approvals, still pending. */
  has: (requestId: string): boolean => brokers.some((b) => b.has(requestId)),
  /** The session's first PPM approval still waiting for the slot, or null. */
  pendingEvent(sessionId: string) {
    for (const b of brokers) {
      const event = b.pendingEvent(sessionId);
      if (event) return event;
    }
    return null;
  },
  /** The session's waiting PPM approvals, one per broker, each with a way to settle only that one. */
  pendingCards(sessionId: string): Array<{
    event: { requestId: string; tool: string; input: unknown }; answering: boolean; cancel: (message: string) => boolean;
  }> {
    return brokers.flatMap((b) => {
      const event = b.pendingEvent(sessionId);
      return event ? [{ event, answering: b.isAnswering?.(event.requestId) ?? false, cancel: (message: string) => b.cancelSession(sessionId, message) }] : [];
    });
  },
  /** Settles every PPM approval the session has as not allowed; true when there was one. */
  cancelSession(sessionId: string, message: string): boolean {
    let any = false;
    for (const b of brokers) any = b.cancelSession(sessionId, message) || any;
    return any;
  },
};
