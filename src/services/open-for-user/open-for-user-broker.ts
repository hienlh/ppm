/**
 * One `open_for_user` request on its way to a browser tab: sent over that tab's `/ws/global`
 * socket, settled by the first `user_open_result` naming it from that same tab, or given up after
 * `OPEN_FOR_USER_TIMEOUT_MS`. An answer from another tab, or for a request no longer pending, is
 * dropped.
 */
import { OPEN_FOR_USER_TIMEOUT_MS, type UserOpenRequest, type UserOpenResult } from "../../shared/open-for-user.ts";

export type UserOpenOutcome = { status: "opened" } | { status: "failed"; error: string } | { status: "no-device" } | { status: "timeout" };

/** Sends to the tab with this id; how many sockets it went to (0: the tab is not connected). */
export type SendToClient = (clientId: string, payload: object) => number;

export function createUserOpenBroker(timeoutMs = OPEN_FOR_USER_TIMEOUT_MS) {
  const pending = new Map<string, { clientId: string; settle: (outcome: UserOpenOutcome) => void }>();
  let send: SendToClient | null = null;
  return {
    /** Set by `/ws/global` once it loads; nothing is sent before that. */
    setSender(next: SendToClient | null): void {
      send = next;
    },
    open(clientId: string, request: Omit<UserOpenRequest, "requestId">): Promise<UserOpenOutcome> {
      const requestId = crypto.randomUUID();
      const payload = { ...request, requestId } as UserOpenRequest;
      return new Promise<UserOpenOutcome>((resolve) => {
        const timer = setTimeout(() => finish({ status: "timeout" }), timeoutMs);
        const finish = (outcome: UserOpenOutcome) => {
          if (!pending.delete(requestId)) return;
          clearTimeout(timer);
          resolve(outcome);
        };
        pending.set(requestId, { clientId, settle: finish });
        if (!send || send(clientId, payload) === 0) finish({ status: "no-device" });
      });
    },
    /** A tab's answer; true when it settled a request that tab was sent. */
    settle(clientId: string | undefined, result: UserOpenResult): boolean {
      const entry = pending.get(result.requestId);
      if (!entry || !clientId || entry.clientId !== clientId) return false;
      entry.settle(result.ok ? { status: "opened" } : { status: "failed", error: result.error ?? "The tab could not be opened." });
      return true;
    },
    get pendingCount(): number {
      return pending.size;
    },
  };
}

export type UserOpenBroker = ReturnType<typeof createUserOpenBroker>;

export const userOpenBroker = createUserOpenBroker();
