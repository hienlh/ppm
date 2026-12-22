/**
 * Where a dragged tab would land in a tab bar, from the pointer and the tabs' boxes on screen.
 * The mouse drag and the touch drag both use this, so the drop line and the drop agree.
 */

export interface TabBox {
  left: number;
  right: number;
  top: number;
  bottom: number;
  pinned: boolean;
}

export interface TabDropSlot {
  /** Insert before the tab at this index; `tabs.length` is the end. Counted with the dragged tab still there. */
  slot: number;
  /** The tab the line is drawn against (-1 in an empty bar), and on which of its sides. */
  anchor: number;
  side: "before" | "after";
}

/** The slot the pointer is at, ignoring pins: left half of a tab is before it, right half after. */
function slotAt(x: number, y: number, tabs: TabBox[]): TabDropSlot {
  if (tabs.length === 0) return { slot: 0, anchor: -1, side: "before" };
  // The row under the pointer, or the nearest one (a wrapped bar has several, with gaps in some styles).
  const distance = (t: TabBox) => Math.max(t.top - y, y - t.bottom, 0);
  let nearest = tabs[0]!;
  for (const t of tabs) if (distance(t) < distance(nearest)) nearest = t;
  let last = 0;
  for (const [i, t] of tabs.entries()) {
    if (t.top !== nearest.top) continue;
    if (x < (t.left + t.right) / 2) return { slot: i, anchor: i, side: "before" };
    last = i;
  }
  return { slot: last + 1, anchor: last, side: "after" };
}

/**
 * The slot for a drop at (`x`, `y`), or null when it would leave the tab where it is.
 * `from` is the dragged tab's index in this bar, -1 when it comes from another bar.
 * Pins stay first, so a slot across the pinned edge is held at the edge.
 */
export function tabDropSlot(
  x: number, y: number, tabs: TabBox[], dragged: { from: number; pinned: boolean },
): TabDropSlot | null {
  let at = slotAt(x, y, tabs);
  const pins = tabs.filter((t) => t.pinned).length;
  if (dragged.pinned && at.slot > pins) {
    at = pins > 0 ? { slot: pins, anchor: pins - 1, side: "after" } : { slot: 0, anchor: 0, side: "before" };
  } else if (!dragged.pinned && at.slot < pins) {
    at = pins < tabs.length ? { slot: pins, anchor: pins, side: "before" } : { slot: pins, anchor: pins - 1, side: "after" };
  }
  if (dragged.from >= 0 && (at.slot === dragged.from || at.slot === dragged.from + 1)) return null;
  return at;
}

/**
 * The index in a panel's full tab list for a slot among the tabs its bar shows: a panel can hold
 * tabs the bar hides (another project's), so the two lists do not count alike.
 */
export function panelInsertIndex(allIds: string[], shownIds: string[], slot: number): number {
  const next = shownIds[slot];
  if (next !== undefined) return allIds.indexOf(next);
  const last = shownIds[shownIds.length - 1];
  return last === undefined ? allIds.length : allIds.indexOf(last) + 1;
}
