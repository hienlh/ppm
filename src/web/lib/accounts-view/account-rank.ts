/**
 * The order chats try Claude accounts in, as the # column shows it.
 *
 * The router takes the highest priority group that still has room, and the rotation strategy
 * decides inside a group (`top_priority_group` in `accounts/claude_accounts.rs`). So the rank is
 * dense over distinct priorities: the highest priority is #1, accounts with the same priority
 * share a number, the next lower priority is the next number.
 */

export function priorityRanks(accounts: { id: string; priority: number }[]): Map<string, number> {
  const levels = [...new Set(accounts.map((a) => a.priority))].sort((a, b) => b - a);
  return new Map(accounts.map((a) => [a.id, levels.indexOf(a.priority) + 1]));
}

/**
 * Rows ordered as chats try them: by priority, highest first; equal priority keeps the server's
 * order (the order accounts were added, which fill-first follows).
 */
export function byPriority<T extends { priority?: number }>(rows: T[]): T[] {
  return rows.map((r, i) => ({ r, i })).sort((a, b) => (b.r.priority ?? 0) - (a.r.priority ?? 0) || a.i - b.i).map((x) => x.r);
}

/**
 * The priority that moves `id` one rank up or down, or null when it is already at that end.
 *
 * Every press changes the account's rank by one:
 * - sharing a rank, the account first steps out ahead of (or behind) its equals, when the next
 *   whole number is free;
 * - otherwise it jumps just past the neighbouring group, or joins it when no whole number is
 *   left between that group and the next.
 * The result stays inside the range the server accepts; at the edge the move is refused (null)
 * rather than silently doing nothing.
 */
export function priorityForMove(
  accounts: { id: string; priority: number }[],
  id: string,
  direction: "up" | "down",
  range: { min: number; max: number },
): number | null {
  const me = accounts.find((a) => a.id === id);
  if (!me) return null;
  const sign = direction === "up" ? 1 : -1;
  const others = accounts.filter((a) => a.id !== id).map((a) => a.priority);
  const hasEquals = others.includes(me.priority);
  // Priorities on the side we move toward, nearest first.
  const ahead = others.filter((p) => (p - me.priority) * sign > 0).sort((a, b) => (a - b) * sign);
  const nearest = ahead[0];
  let target: number | null = null;
  if (hasEquals && !others.includes(me.priority + sign)) target = me.priority + sign;
  // Past the neighbour; when the next group sits right behind it there is no whole number in
  // between, so it shares the neighbour's rank instead (still one rank nearer the front).
  else if (nearest !== undefined) target = others.includes(nearest + sign) ? nearest : nearest + sign;
  if (target === null) return null;
  if (target > range.max || target < range.min) {
    // No room past the neighbour inside the server's range: share its rank instead (still one nearer).
    return nearest !== undefined && nearest <= range.max && nearest >= range.min ? nearest : null;
  }
  return target;
}
