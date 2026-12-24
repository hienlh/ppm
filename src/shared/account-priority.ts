/**
 * An account's priority: which Claude account chats try first. The router (`claude_accounts.rs`) takes the
 * highest priority that still has room, so a full priority account hands over to the next one by itself; accounts
 * with the same priority follow the rotation strategy. 0 is what every account has until someone sets one.
 */

/** The range the server accepts (`MIN_PRIORITY` / `MAX_PRIORITY` in `accounts/claude_accounts.rs`). */
export const MIN_PRIORITY = -100;
export const MAX_PRIORITY = 100;

/**
 * The priority of an account as the router uses it (`priority_of` in `claude_accounts.rs`): 0 when it has none or
 * the value is not a whole number, a whole number outside the range as the nearest end of it.
 */
export function priorityOf(account?: { priority?: unknown } | null): number {
  const n = account?.priority;
  return typeof n === "number" && Number.isInteger(n) ? Math.min(MAX_PRIORITY, Math.max(MIN_PRIORITY, n)) : 0;
}

/** Why `raw` cannot be saved as a priority, or "" when it can. */
export function priorityInputError(raw: string): string {
  const text = raw.trim();
  const ok = /^-?\d+$/.test(text) && Number(text) >= MIN_PRIORITY && Number(text) <= MAX_PRIORITY;
  return ok ? "" : `Enter a whole number from ${MIN_PRIORITY} to ${MAX_PRIORITY}`;
}

/** One line for the card: the number, and what it means for the order. */
export function prioritySummary(priority: number): string {
  if (priority === 0) return "Priority 0 (default order)";
  return `Priority ${priority} · used ${priority > 0 ? "first" : "last"}`;
}
