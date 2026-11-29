/**
 * The Rules screen's line helpers (what a save adds and removes, which lines are rules) and how
 * the opener's request is read back out of a tab's metadata.
 */
import { describe, expect, it } from "bun:test";
import { editedLines, kilobytes, ruleLinesOf } from "../../../src/web/components/org-rules/org-rules-lines";
import { orgRulesRequestOf } from "../../../src/web/components/org-rules/open-org-rules";

describe("ruleLinesOf", () => {
  it("keeps the rule lines and drops blanks and headings", () => {
    expect(ruleLinesOf("# Title\n\n- a\n  - b\n## Sub\n")).toEqual(["- a", "  - b"]);
  });
});

describe("editedLines", () => {
  it("lists what a save adds and removes against the text in force", () => {
    expect(editedLines("- a\n- b\n- c", "- a\n- c\n- d")).toEqual({ added: ["- d"], removed: ["- b"] });
  });

  it("ignores spacing and moved lines", () => {
    expect(editedLines("- a\n- b", "-   b\n- a  ")).toEqual({ added: [], removed: [] });
  });

  it("counts a repeated line once per copy", () => {
    expect(editedLines("- a", "- a\n- a")).toEqual({ added: ["- a"], removed: [] });
    expect(editedLines("- a\n- a", "- a")).toEqual({ added: [], removed: ["- a"] });
  });

  it("is empty for the same text and sees a headings-only change as none", () => {
    expect(editedLines("- a", "- a")).toEqual({ added: [], removed: [] });
    expect(editedLines("# One\n- a", "# Two\n- a")).toEqual({ added: [], removed: [] });
  });
});

describe("kilobytes", () => {
  it("words a size the way the limits are worded", () => {
    expect(kilobytes(4096)).toBe("4.0 KB");
    expect(kilobytes(1536)).toBe("1.5 KB");
  });
});

describe("orgRulesRequestOf", () => {
  it("reads what the tab was asked to show, and ignores what is not a layer", () => {
    expect(orgRulesRequestOf({ sessionId: "s1", project: "ppm", layer: { kind: "project", id: "/p" }, orgRulesRequest: 7 }))
      .toEqual({ sessionId: "s1", project: "ppm", layer: { kind: "project", id: "/p" }, requestedAt: 7 });
    expect(orgRulesRequestOf({ sessionId: 4, layer: { kind: "project" } })).toEqual({ sessionId: undefined, project: undefined, layer: undefined });
    expect(orgRulesRequestOf(undefined)).toEqual({ sessionId: undefined, project: undefined, layer: undefined });
  });
});
