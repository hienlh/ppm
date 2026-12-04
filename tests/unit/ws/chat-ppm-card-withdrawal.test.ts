/**
 * A real message reaching a chat that waits on one of PPM's own cards withdraws the card: nothing
 * is done, the waiting call returns with words saying so, and the chat reads the message. The same
 * request withdrawn twice within ten minutes is kept the third time. A late press on a withdrawn
 * card does nothing and names the card asking the same thing again.
 */
import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import "../../test-setup.ts";
import {
  collabApprovalBroker, currentCollabApprovalChat, setCollabApprovalChat, type CollabApprovalOutcome,
} from "../../../src/services/session-collab/collab-approval-broker.ts";
import {
  interruptedMessage, resetCardWithdrawals, withdrawnCardNote, withdrawPpmCardsForMessage, WITHDRAW_WINDOW_MS,
} from "../../../src/server/ws/chat-ppm-card-withdrawal.ts";
import type { SessionCollabApprovalInput } from "../../../src/shared/session-collab.ts";
import { vaultUnlockBroker } from "../../../src/services/vault/vault-unlock-broker.ts";

const CHAT = "chat-withdraw-1";
const input = { kind: "pair_limit", grant: 5, sessionTitle: "Other chat" } as unknown as SessionCollabApprovalInput;
const t0 = Date.UTC(2026, 11, 3, 8, 0, 0);

/** Asks the card and returns its request id with the pending answer. */
function ask(): { requestId: string; outcome: Promise<CollabApprovalOutcome> } {
  const outcome = collabApprovalBroker.request(CHAT, input);
  const requestId = collabApprovalBroker.pendingEvent(CHAT)!.requestId;
  return { requestId, outcome };
}

// Whatever the chat socket layer registered (when another file loaded it first) is put back after.
let registered: ReturnType<typeof currentCollabApprovalChat>;
beforeEach(() => {
  resetCardWithdrawals();
  registered = currentCollabApprovalChat();
  setCollabApprovalChat({ announce: () => true, resolved: () => {} });
});
afterEach(() => {
  collabApprovalBroker.cancelSession(CHAT, "test over");
  setCollabApprovalChat(registered.chat, registered.canonical);
});

describe("withdrawing PPM's own card when a message arrives", () => {
  it("settles the card as not allowed, with nothing done, and tells the AI to read the message first", async () => {
    const { requestId, outcome } = ask();
    const result = withdrawPpmCardsForMessage(CHAT, "assistant", false, t0);
    expect(result).toEqual({ withdrawn: [requestId], kept: [] });
    const out = await outcome;
    expect(out).toMatchObject({ allowed: false, reason: "cancelled" });
    const message = (out as { message: string }).message;
    expect(message).toStartWith("Interrupted:");
    expect(message).toContain("NOTHING was done");
    expect(message).toContain("read that message first");
    expect(message).toContain("ask again with exactly the same request");
    expect(collabApprovalBroker.pendingEvent(CHAT)).toBeNull();
  });

  it("tells the AI to end its turn when the message waits for the next one", () => {
    expect(interruptedMessage("assistant", true)).toContain("End this turn now");
  });

  it("keeps the same request the third time within ten minutes, and the message waits behind it with a reason", async () => {
    const first = ask();
    withdrawPpmCardsForMessage(CHAT, "user", false, t0);
    await first.outcome;
    const second = ask();
    withdrawPpmCardsForMessage(CHAT, "user", false, t0 + 60_000);
    await second.outcome;

    const third = ask();
    const kept = withdrawPpmCardsForMessage(CHAT, "session", false, t0 + 2 * 60_000);
    expect(kept.withdrawn).toEqual([]);
    expect(kept.kept).toEqual([{ requestId: third.requestId, tool: expect.any(String), reason: expect.stringContaining("withdrawn 2 times") }]);
    expect(collabApprovalBroker.pendingEvent(CHAT)?.requestId).toBe(third.requestId);

    // Once the window has passed, a message withdraws it again.
    const later = withdrawPpmCardsForMessage(CHAT, "session", false, t0 + WITHDRAW_WINDOW_MS + 61_000);
    expect(later.withdrawn).toEqual([third.requestId]);
    await third.outcome;
  });

  it("answers a late press on a withdrawn card with nothing done, naming the card that asks again", async () => {
    const first = ask();
    withdrawPpmCardsForMessage(CHAT, "assistant", false, t0);
    await first.outcome;
    // Pressed before the chat asked again: no replacement yet.
    expect(withdrawnCardNote(first.requestId)).toMatchObject({ sessionId: CHAT, message: expect.stringContaining("nothing was done") });
    expect(withdrawnCardNote(first.requestId)?.replacedBy).toBeUndefined();
    // The answer itself is refused by the broker: nothing runs.
    expect(collabApprovalBroker.answer(first.requestId, { answer: "allow_once" })).toMatchObject({ ok: false, status: 404 });

    const again = ask();
    expect(withdrawnCardNote(first.requestId)).toMatchObject({ replacedBy: again.requestId, message: expect.stringContaining("see the new card") });
    // A card that was never withdrawn has no such note.
    expect(withdrawnCardNote(again.requestId)).toBeNull();
  });

  it("keeps a card whose answer is being checked right now (a vault password), and says why", () => {
    const pending = spyOn(vaultUnlockBroker, "pendingEvent").mockReturnValue({ type: "approval_request", requestId: "vault-1", tool: "ppm:vault", input: {} } as never);
    const answering = spyOn(vaultUnlockBroker, "isAnswering").mockReturnValue(true);
    const cancel = spyOn(vaultUnlockBroker, "cancelSession");
    try {
      const result = withdrawPpmCardsForMessage(CHAT, "user", false, t0);
      expect(result.withdrawn).toEqual([]);
      expect(result.kept).toEqual([{ requestId: "vault-1", tool: "ppm:vault", reason: expect.stringContaining("answering it right now") }]);
      expect(cancel).not.toHaveBeenCalled();
    } finally {
      pending.mockRestore(); answering.mockRestore(); cancel.mockRestore();
    }
  });

  it("withdraws nothing from a chat with no PPM card", () => {
    expect(withdrawPpmCardsForMessage("chat-with-nothing", "assistant", false, t0)).toEqual({ withdrawn: [], kept: [] });
  });
});
