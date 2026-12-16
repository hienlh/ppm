/** What PPM learned (ppm/154 phase B): the Learning window's lists and what "Learn from this turn" says. */
import { expect, it } from "bun:test";
import { asSessionLessons, isHeld, lessonTargetLabel, proposalTargets, sessionLessonsText, splitItems, type LearnItem } from "../../src/shared/learn-items";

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

it("a skill lesson is saved in its skill or memory, a patch only in its skill, and never waits on a rules card (phase D)", () => {
  const md = "/p/.claude/skills/deploy/SKILL.md";
  expect(proposalTargets(item({ target: "skill", skill: "deploy", skillPath: md }))).toEqual(["skill", "memory"]);
  expect(proposalTargets(item({ target: "skill", skill: "deploy", skillPath: md, patchOld: "Run make ship." }))).toEqual(["skill"]);
  expect(proposalTargets(item({ target: "project_rules" }))).toEqual(["memory", "project_rules"]);
  expect(proposalTargets(item({ target: "agent_rules", replaces: "li-1" }))).toEqual(["agent_rules"]);
  expect(isHeld(item({ target: "skill", baseRevision: "saving:1" }))).toBe(false);
  expect(lessonTargetLabel("skill", "deploy")).toBe("Skill: deploy");
  expect(lessonTargetLabel("memory", "deploy")).toBe("Memory");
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

it("the line under a chat says what PPM suggested from it, or what it learned on its own (phase D3)", () => {
  expect(sessionLessonsText(null)).toBeNull();
  expect(sessionLessonsText({ suggested: 0, items: [], learned: [] })).toBeNull();
  // A short answer (an older server, a mocked fetch) draws nothing rather than throwing in the chat tab.
  for (const odd of [{}, { suggested: 1 }, { learned: null }, "x", 0]) {
    expect(() => sessionLessonsText(odd as never)).not.toThrow();
  }
  expect(sessionLessonsText({} as never)).toBeNull();
  expect(sessionLessonsText({ suggested: 2 } as never)).toBe("PPM suggested 2 lessons");
  expect(asSessionLessons({ learned: "no" })).toEqual({ suggested: 0, items: [], learned: [] });
  expect(asSessionLessons(null)).toBeNull();
  expect(sessionLessonsText({ suggested: 1, items: ["a"], learned: [] })).toBe("PPM suggested 1 lesson");
  expect(sessionLessonsText({ suggested: 3, items: [], learned: [] })).toBe("PPM suggested 3 lessons");
  const learned = { ledgerId: 1, itemId: "a", lesson: "Take the lock.", place: "memory" as const, canUndo: true };
  expect(sessionLessonsText({ suggested: 2, items: [], learned: [learned] })).toBe("PPM learned: Take the lock.");
  expect(sessionLessonsText({ suggested: 0, items: [], learned: [learned, { ...learned, ledgerId: 2 }] })).toBe("PPM learned: Take the lock. (+1 more)");
  // A learned item with no text says so in words, never "undefined".
  const noText = { ...learned, lesson: undefined } as never;
  expect(sessionLessonsText({ suggested: 0, items: [], learned: [noText] })).toBe("PPM learned something");
  expect(sessionLessonsText({ suggested: 0, items: [], learned: [{ ...learned, lesson: "  " }, learned] })).toBe("PPM learned something (+1 more)");
});
