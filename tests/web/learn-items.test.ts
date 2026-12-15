/** What PPM learned (ppm/154 phase B): the Learning window's lists and what "Learn from this turn" says. */
import { expect, it } from "bun:test";
import { isHeld, splitItems, type LearnItem } from "../../src/shared/learn-items";

const { learnTurnText } = await import("../../src/web/lib/learn-api");

const item = (over: Partial<LearnItem> = {}): LearnItem => ({
  id: "i", project: "p", scopeKind: "project", scopeId: "/p", target: "memory", targetRef: null,
  cue: "when", lesson: "do", evidence: "e", confidence: "high", status: "proposed", lint: null, cardId: null,
  baseRevision: null, adoptedRef: null, locked: false, sourceSession: "s", sourceTurns: null,
  createdAt: 0, decidedAt: null, retiredAt: null, retireReason: null, costUsd: null, ...over,
});

it("a lesson saved to rules waits on that change; one for memory never does", () => {
  expect(isHeld(item({ target: "project_rules", baseRevision: "h" }))).toBe(true);
  expect(isHeld(item({ target: "project_rules" }))).toBe(false);
  expect(isHeld(item({ target: "memory", baseRevision: "rev" }))).toBe(false);
  expect(isHeld(item({ target: "agent_rules", baseRevision: "h", status: "adopted" }))).toBe(false);
});

it("Proposals holds what waits on the person; Learned only what is in force", () => {
  const items = [
    item({ id: "a" }),
    item({ id: "b", status: "blocked" }),
    item({ id: "c", status: "adopted" }),
    item({ id: "d", status: "rejected" }),
    item({ id: "e", status: "retired" }),
  ];
  const { proposals, learned } = splitItems(items);
  expect(proposals.map((i) => i.id)).toEqual(["a", "b"]);
  expect(learned.map((i) => i.id)).toEqual(["c"]);
});

it("says what came of a Learn from this turn", () => {
  expect(learnTurnText("lesson")).toBe("PPM proposed a lesson: see the card.");
  expect(learnTurnText("no_entry")).toBe("Nothing worth keeping in that turn.");
  expect(learnTurnText("failed", "timed out")).toBe("The review failed: timed out");
  expect(learnTurnText("failed")).toBe("The review failed.");
  expect(learnTurnText("recent")).toBe("Not reviewed.");
});
