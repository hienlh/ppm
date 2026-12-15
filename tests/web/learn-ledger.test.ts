/** The ledger's words (ppm/154 phase D5): what each change says, and the before and after it shows. */
import { expect, it } from "bun:test";
import { ledgerDiff, ledgerHeadline, skillFromFile, type LedgerEntry } from "../../src/shared/learn-ledger";

const entry = (over: Partial<LedgerEntry> = {}): LedgerEntry => ({
  id: 1, itemId: "li-1", project: "p", at: 0, by: "person", action: "saved", place: "memory",
  before: null, after: { memory: "m-1", text: "Take the lock." }, undoneAt: null, cue: "running cargo", canUndo: true, ...over,
});

it("says what happened, and who did it when it was PPM's own lane", () => {
  expect(ledgerHeadline(entry())).toBe("Saved to Memory");
  expect(ledgerHeadline(entry({ by: "auto" }))).toBe("PPM saved it to Memory");
  expect(ledgerHeadline(entry({ place: "project_rules" }))).toBe("Rules change approved: Project rules");
  expect(ledgerHeadline(entry({ action: "removed", before: { lesson: "x" }, after: null }))).toBe("Removed from Memory");
  expect(ledgerHeadline(entry({ action: "archived", by: "auto" }))).toBe("PPM archived it from Memory (unused 30 days)");
  expect(ledgerHeadline(entry({ action: "restored" }))).toBe("Brought back to Memory");
});

it("names the skill a change touched, from its file when nothing else says", () => {
  const add = entry({ place: "skill", after: { file: "/p/.claude/skills/deploy/references/ppm-lessons.md", line: "Lock first." } });
  expect(ledgerHeadline(add)).toBe("Saved to Skill: deploy");
  expect(skillFromFile("/p/.agents/skills/release/SKILL.md")).toBe("release");
  expect(skillFromFile("/p/notes.md")).toBeNull();
  expect(ledgerHeadline(entry({ place: "skill", action: "removed", before: { lesson: "x", skill: "ship" }, after: null }))).toBe("Removed from Skill: ship");
});

it("shows the text before and after, each side only when something stood there", () => {
  expect(ledgerDiff(entry())).toEqual({ before: null, after: "Take the lock." });
  const patch = entry({ place: "skill", before: { file: "f", text: "Run make ship." }, after: { file: "f", text: "Run make ship from the root." } });
  expect(ledgerDiff(patch)).toEqual({ before: "Run make ship.", after: "Run make ship from the root." });
  expect(ledgerDiff(entry({ action: "removed", before: { lesson: "Old." }, after: null }))).toEqual({ before: "Old.", after: null });
  expect(ledgerDiff(entry({ place: "project_rules", before: null, after: { layer: "project:/p", line: "- Be brief" } }))).toEqual({ before: null, after: "- Be brief" });
});
