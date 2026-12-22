/** The pure slot rule both tab drags use (ppm/240). */
import { describe, expect, it } from "bun:test";
import { panelInsertIndex, tabDropSlot, type TabBox } from "../../src/web/lib/tab-drop-slot";

const box = (i: number, row = 0, pinned = false): TabBox =>
  ({ left: i * 100, right: i * 100 + 100, top: row * 47, bottom: row * 47 + 41, pinned });
const three = [box(0), box(1), box(2)];
const outsider = { from: -1, pinned: false };

describe("tabDropSlot", () => {
  it("is before a tab on its left half and after it on its right half", () => {
    expect(tabDropSlot(149, 20, three, outsider)).toEqual({ slot: 1, anchor: 1, side: "before" });
    expect(tabDropSlot(151, 20, three, outsider)).toEqual({ slot: 2, anchor: 2, side: "before" });
    expect(tabDropSlot(900, 20, three, outsider)).toEqual({ slot: 3, anchor: 2, side: "after" });
  });

  it("takes the nearest row when the pointer is in a gap between rows or outside them", () => {
    const rows = [box(0), box(1), box(0, 1)];
    expect(tabDropSlot(900, 42, rows, outsider)).toEqual({ slot: 2, anchor: 1, side: "after" });
    expect(tabDropSlot(10, 46, rows, outsider)).toEqual({ slot: 2, anchor: 2, side: "before" });
    expect(tabDropSlot(900, -50, rows, outsider)?.slot).toBe(2);
  });

  it("is the start of an empty bar", () => {
    expect(tabDropSlot(10, 10, [], outsider)).toEqual({ slot: 0, anchor: -1, side: "before" });
  });

  it("is nothing on either side of the dragged tab's own place", () => {
    for (const x of [60, 140, 160, 240]) expect(tabDropSlot(x, 20, three, { from: 1, pinned: false })).toBeNull();
  });

  it("holds a tab from another bar at the pinned edge", () => {
    const tabs = [box(0, 0, true), box(1)];
    expect(tabDropSlot(5, 20, tabs, outsider)).toEqual({ slot: 1, anchor: 1, side: "before" });
    expect(tabDropSlot(900, 20, tabs, { from: -1, pinned: true })).toEqual({ slot: 1, anchor: 0, side: "after" });
    expect(tabDropSlot(900, 20, three, { from: -1, pinned: true })).toEqual({ slot: 0, anchor: 0, side: "before" });
  });
});

describe("panelInsertIndex", () => {
  it("counts past the tabs the bar does not show", () => {
    const all = ["hidden", "a", "b", "other"];
    expect(panelInsertIndex(all, ["a", "b"], 0)).toBe(1);
    expect(panelInsertIndex(all, ["a", "b"], 2)).toBe(3);
    expect(panelInsertIndex(all, [], 0)).toBe(4);
  });
});
