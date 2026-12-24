/**
 * "Send all" and the choosing key hints show only while some card in the set can take an answer
 * (rr ppm/213, applied to this branch's decision set, which has no card without a manager chat:
 * the one card that takes nothing is an Overnight card whose choices are not shown here).
 */
import { describe, expect, it } from "bun:test";
import { cardTakesAnswer } from "../../../src/web/lib/decision-set/decision-set-model";
import type { AssistantCard } from "../../../src/shared/assistant-cards";

const card = (over: Partial<AssistantCard> & { payload?: Partial<AssistantCard["payload"]> }): AssistantCard =>
  ({ id: "c1", sessionId: "s1", okOffered: true, ...over, payload: { title: "t", ...over.payload } }) as unknown as AssistantCard;

describe("cardTakesAnswer", () => {
  it("a card from a manager chat always takes an answer (its reply box), tiles or not", () => {
    expect(cardTakesAnswer(card({}))).toBe(true);
    expect(cardTakesAnswer(card({ okOffered: false }))).toBe(true);
  });

  it("an Overnight card takes an answer while its choices are shown", () => {
    const overnight = { sessionId: undefined, payload: { overnight: { project: "p" }, options: [{ id: "a", label: "A" }] } } as never;
    expect(cardTakesAnswer(card(overnight))).toBe(true);
  });

  it("an Overnight card whose choices are not shown here takes nothing", () => {
    const overnight = { sessionId: undefined, okOffered: false, payload: { overnight: { project: "p" }, options: [{ id: "a", label: "A" }] } } as never;
    expect(cardTakesAnswer(card(overnight))).toBe(false);
  });
});
