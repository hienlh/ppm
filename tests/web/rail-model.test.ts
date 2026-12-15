/**
 * p164: which rail items are pinned, which wait in "⋯ More", and which a short window pushes there.
 */
import { describe, expect, it } from "bun:test";
import {
  fitRail, moreNeedsAttention, placementOf, sanitizeRailPlacements, splitRail, withPlacement,
  RAIL_DEFAULT_PINNED, RAIL_SIZES, type RailEntry,
} from "../../src/web/lib/rail/rail-model";

const P = (id: string): RailEntry => ({ id, group: "panel" });
const W = (id: string): RailEntry => ({ id, group: "window" });

// Every item the rail can show, in the order it lists them.
const ALL: RailEntry[] = [
  ...["history", "tasks", "journal", "teams", "designs", "specs", "explorer", "search", "git", "database", "tunnels", "ai-resources", "jira", "ext:todo"].map(P),
  ...["w:cloud", "w:files", "w:remote-desktop", "w:browser", "w:android", "w:assistant", "w:team", "w:schedules", "w:learning", "w:logs"].map(W),
];
const ids = (list: RailEntry[]) => list.map((e) => e.id);

describe("the default set", () => {
  it("pins the everyday items and puts the rest in More", () => {
    const { rail, more, hidden } = splitRail(ALL, {});
    expect(ids(rail)).toEqual([
      "history", "tasks", "specs", "explorer", "search", "git", "database", "tunnels",
      "w:browser", "w:assistant", "w:schedules",
    ]);
    expect(ids(more)).toEqual([
      "journal", "teams", "designs", "ai-resources", "jira", "ext:todo",
      "w:cloud", "w:files", "w:remote-desktop", "w:android", "w:team", "w:learning", "w:logs",
    ]);
    expect(hidden).toEqual([]);
  });

  it("an item a later build adds goes to More", () => {
    expect(placementOf("w:something-new", {})).toBe("more");
    expect(RAIL_DEFAULT_PINNED.has("tunnels")).toBe(true);
  });
});

describe("moving items", () => {
  it("stores only departures from the default", () => {
    let p = withPlacement({}, "journal", "rail");
    p = withPlacement(p, "git", "hidden");
    expect(p).toEqual({ journal: "rail", git: "hidden" });
    // Back to where the default has it: the entry goes.
    p = withPlacement(p, "journal", "more");
    expect(p).toEqual({ git: "hidden" });
    p = withPlacement(p, "git", null);
    expect(p).toEqual({});
  });

  it("a hidden item is on neither the rail nor More", () => {
    const { rail, more, hidden } = splitRail(ALL, { "w:logs": "hidden", tasks: "hidden" });
    expect(ids(hidden)).toEqual(["tasks", "w:logs"]);
    expect(ids(rail)).not.toContain("tasks");
    expect(ids(more)).not.toContain("w:logs");
  });

  it("the open section stays on the rail while open, even hidden or moved to More (review n2)", () => {
    const placements = { search: "hidden" as const, journal: "more" as const };
    const open = splitRail(ALL, placements, new Set(["search"]));
    expect(ids(open.rail)).toContain("search");
    expect(ids(open.hidden)).not.toContain("search");
    expect(ids(open.rail).indexOf("search")).toBe(ids(open.rail).indexOf("explorer") + 1);
    expect(ids(splitRail(ALL, placements, new Set(["journal"])).rail)).toContain("journal");
    // Closed, it goes where the user put it.
    expect(ids(splitRail(ALL, placements, new Set()).hidden)).toContain("search");
  });

  it("does not change the map it was given", () => {
    const before = { journal: "rail" as const };
    withPlacement(before, "teams", "rail");
    expect(before).toEqual({ journal: "rail" });
  });
});

describe("reading the pref back", () => {
  it("keeps valid entries and drops the rest", () => {
    expect(sanitizeRailPlacements({ journal: "rail", git: "pinned", "": "more", tasks: 3, "w:logs": "hidden" }))
      .toEqual({ journal: "rail", "w:logs": "hidden" });
  });
  it("is null for anything but a map", () => {
    expect(sanitizeRailPlacements(["journal"])).toBeNull();
    expect(sanitizeRailPlacements("x")).toBeNull();
    expect(sanitizeRailPlacements(null)).toBeNull();
  });
  it("caps the map at the server's bound", () => {
    const big = Object.fromEntries(Array.from({ length: 250 }, (_, i) => [`ext:v${i}`, "more"]));
    expect(Object.keys(sanitizeRailPlacements(big)!).length).toBe(200);
  });
});

describe("a short window", () => {
  const pinned = splitRail(ALL, {}).rail;
  const need = RAIL_SIZES.fixed + 8 * RAIL_SIZES.panel + 3 * RAIL_SIZES.window;

  it("shows everything when it fits", () => {
    expect(fitRail(pinned, { height: need }).overflow).toEqual([]);
    expect(fitRail(pinned, { height: 1400 }).shown.length).toBe(11);
  });

  it("moves panels into More from the bottom up, skipping Git and Port Forwarding", () => {
    const { shown, overflow } = fitRail(pinned, { height: need - 1 });
    expect(ids(overflow)).toEqual(["database"]);
    expect(ids(shown)).toContain("git");
    const tighter = fitRail(pinned, { height: need - 3 * RAIL_SIZES.panel });
    expect(ids(tighter.overflow)).toEqual(["explorer", "search", "database"]);
  });

  it("then windows, once every panel that may go has gone", () => {
    const { shown, overflow } = fitRail(pinned, { height: RAIL_SIZES.fixed + 2 * RAIL_SIZES.panel + RAIL_SIZES.window });
    expect(ids(shown)).toEqual(["git", "tunnels", "w:browser"]);
    expect(ids(overflow)).toEqual(["history", "tasks", "specs", "explorer", "search", "database", "w:assistant", "w:schedules"]);
  });

  it("never moves Git, Port Forwarding or the open section, even when they do not fit", () => {
    const { shown } = fitRail(pinned, { height: 10, keep: new Set(["search"]) });
    expect(ids(shown)).toEqual(["search", "git", "tunnels"]);
  });

  it("keeps the rail's order for what is shown and what overflows", () => {
    const { shown, overflow } = fitRail(pinned, { height: need - 2 * RAIL_SIZES.panel });
    expect(ids(overflow)).toEqual(["search", "database"]);
    expect(ids(shown)).toEqual(["history", "tasks", "specs", "explorer", "git", "tunnels", "w:browser", "w:assistant", "w:schedules"]);
  });
});

describe("More's own dot", () => {
  it("is red only when something inside waits on the user or went wrong", () => {
    expect(moreNeedsAttention([{ alert: 2 }])).toBe(true);
    expect(moreNeedsAttention([{ dot: true, dotTone: "error" }])).toBe(true);
    expect(moreNeedsAttention([{ dot: true, dotTone: "accent" }, { alert: 0 }, {}])).toBe(false);
    expect(moreNeedsAttention([])).toBe(false);
  });
});
