import { expect, test } from "bun:test";
import { noPressReason } from "../../src/web/lib/card-no-press-reason";
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const card = (extra: Partial<Card>, payload: Card["payload"] = {}) =>
  ({ id: "c", kind: "needs_decision", title: "Send it?", body: "", status: "open", sessionId: "m", payload, ...extra }) as unknown as Card;

test("a hidden value is named as the reason, for a draft, choices and a plain OK", () => {
  const draft = noPressReason(card({ okWithheld: "hidden" }, { draft: { to: "#x", text: "y" } }), "Answer with Reply");
  expect(draft).toBe("A part of this card was hidden as a secret, so the draft cannot be approved with a button. Answer with Reply, or open the manager chat.");
  expect(noPressReason(card({ okWithheld: "hidden" }, { options: [{ id: "a", label: "A" }, { id: "b", label: "B" }] }), "Answer in words"))
    .toContain("so its choices cannot be pressed with a button. Answer in words");
  expect(noPressReason(card({ okWithheld: "hidden" }), "Answer in words")).toContain("so it cannot be approved with a button");
});

test("length is never given as a reason in PPM", () => {
  for (const extra of [{ okWithheld: "hidden" as const }, { sessionId: null }, {}]) {
    expect(noPressReason(card(extra as Partial<Card>, { draft: { to: "#x", text: "y" } }), "Answer in words")).not.toMatch(/too long/i);
  }
});

test("a card with no manager chat says so", () => {
  expect(noPressReason(card({ sessionId: null }, { draft: { to: "#x", text: "y" } }), "Answer in words"))
    .toBe("This card has no manager chat to take a press, so the draft cannot be approved here. Answer in words.");
});
