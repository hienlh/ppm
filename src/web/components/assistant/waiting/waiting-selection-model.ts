/**
 * Which request the "Waiting on you" window shows, as pure functions. The rules the user asked for:
 *   - the window never changes the open request by itself: a card that arrives, comes back with "Has update", is
 *     reopened or sorts differently never takes the screen, and what the user is reading stays put;
 *   - when the open request leaves the list (answered, held, dismissed), the next one in the order the user was walking
 *     opens: its neighbour in the list as it was just before it left, else the one before it. Never the top of the list,
 *     and never a card that only now arrived or came back;
 *   - the choice is kept as an id and written back (`pin`), so a card that left and returns later cannot take it back.
 */

/** The request to open after `gone` left: its neighbour in `order` (the ids as the user last saw them), else null. */
export function nextSelection(order: readonly string[], present: ReadonlySet<string>, gone: string): string | null {
  const at = order.indexOf(gone);
  if (at < 0) return null;
  for (let i = at + 1; i < order.length; i++) if (present.has(order[i]!)) return order[i]!;
  for (let i = at - 1; i >= 0; i--) if (present.has(order[i]!)) return order[i]!;
  return null;
}

/**
 * The id to show now. `selected` is what the window last pinned; `rowIds` the list now; `order` the list as it was the
 * last time the selection was in it. With nothing selected yet the first row opens (and is pinned, so a card sorting
 * above it later does not take over).
 */
export function resolveSelection({ selected, rowIds, order }: { selected: string | null; rowIds: readonly string[]; order: readonly string[] }): string | null {
  if (selected !== null && rowIds.includes(selected)) return selected;
  if (selected !== null) {
    const next = nextSelection(order, new Set(rowIds), selected);
    if (next !== null) return next;
  }
  return rowIds[0] ?? null;
}
