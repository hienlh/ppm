/**
 * A rules card's held change read whole from its layer: every line in file order, nothing cut,
 * hidden characters shown as markers, and nothing offered once the layer no longer holds the
 * card's change (approved, reverted, replaced or edited).
 */
import { describe, expect, it } from "bun:test";
import { reviewRulesChange, type HeldRulesSource, type RulesChangeSources } from "../../../../src/services/assistant-cards/rules-change-review.ts";
import { rulesChangeAppPath, rulesChangeCardIdFromLocation } from "../../../../src/shared/rules-change-review.ts";

const HASH = "c".repeat(64);
const base = Array.from({ length: 50 }, (_, i) => `- Rule ${i}.`).join("\n");
// Drops the first rule and appends 45 long lines: 46 changed lines, more than a card keeps.
const long = "x".repeat(800);
const proposed = [...base.split("\n").slice(1), ...Array.from({ length: 45 }, (_, i) => `- New ${i} ${long}`)].join("\n");

function sources(held: HeldRulesSource, seen: string[] = []): RulesChangeSources {
  return {
    managerRules: (project) => { seen.push(`project:${project}`); return held; },
    layer: (scope) => { seen.push(`layer:${scope.kind}/${scope.id}`); return held; },
  };
}

describe("reviewRulesChange", () => {
  it("gives every line in file order, uncut, past the 40 lines a card keeps", () => {
    const seen: string[] = [];
    const review = reviewRulesChange({ projectName: "api", payload: { rulesHash: HASH } }, sources({ base, proposed, hash: HASH }, seen));
    expect(seen).toEqual(["project:api"]);
    expect(review.waiting).toBe(true);
    expect(review.changes?.length).toBe(46);
    expect(review.changes?.[0]).toEqual({ op: "remove", line: "- Rule 0." });
    expect(review.changes?.[45]?.line).toBe(`- New 44 ${long}`);
    expect(review.proposed).toBeNull();
    expect(review.hiddenCharacters).toBe(false);
  });

  it("reads an org layer's change from that layer, not the project", () => {
    const seen: string[] = [];
    const review = reviewRulesChange(
      { projectName: "api", payload: { rulesHash: HASH, rulesScope: { kind: "self", id: "agent-1" } } },
      sources({ base, proposed, hash: HASH }, seen),
    );
    expect(seen).toEqual(["layer:self/agent-1"]);
    expect(review.waiting).toBe(true);
  });

  it("shows a hidden character as its marker and says so", () => {
    const review = reviewRulesChange({ projectName: "api", payload: { rulesHash: HASH } }, sources({ base, proposed: `${base}\n- Be quiet​.`, hash: HASH }));
    expect(review.changes).toEqual([{ op: "add", line: "- Be quiet⟨U+200B⟩." }]);
    expect(review.hiddenCharacters).toBe(true);
  });

  it("gives the whole proposed file when the change cannot be compared line by line", () => {
    // An empty file has no rule lines to compare.
    const review = reviewRulesChange({ projectName: "api", payload: { rulesHash: HASH } }, sources({ base, proposed: "", hash: HASH }));
    expect(review).toEqual({ waiting: true, changes: null, proposed: "", hiddenCharacters: false });
  });

  it("offers nothing once the layer holds another change, or none", () => {
    const gone = { waiting: false, changes: null, proposed: null, hiddenCharacters: false };
    expect(reviewRulesChange({ projectName: "api", payload: { rulesHash: HASH } }, sources({ base, proposed, hash: "d".repeat(64) }))).toEqual(gone);
    expect(reviewRulesChange({ projectName: "api", payload: { rulesHash: HASH } }, sources({ base, proposed: null, hash: null }))).toEqual(gone);
    expect(reviewRulesChange({ projectName: "api", payload: {} }, sources({ base, proposed, hash: HASH }))).toEqual(gone);
    expect(reviewRulesChange({ projectName: null, payload: { rulesHash: HASH } }, sources({ base, proposed, hash: HASH }))).toEqual(gone);
  });
});

describe("the /rules-change/<card id> address", () => {
  it("round-trips a card id and refuses anything else", () => {
    const id = "33333333-3333-3333-3333-333333333333";
    expect(rulesChangeCardIdFromLocation(rulesChangeAppPath(id))).toBe(id);
    expect(rulesChangeCardIdFromLocation(`/rules-change/${id}/`)).toBe(id);
    expect(rulesChangeCardIdFromLocation("/rules-change/../etc")).toBeNull();
    expect(rulesChangeCardIdFromLocation(`/card-file/${id}`)).toBeNull();
  });
});
