/**
 * The one rule that turns an account's facts into its state, shared by every provider adapter
 * so a row, the summary line and any later layout can never disagree.
 */
import type { AccountState, UsageWindow } from "./account-row-model";

/**
 * A window at or past this share used makes the account "Near limit". Bar colours keep the
 * app's 70 / 90 steps; this is only the state pill, kept above the first colour step so an
 * ordinary busy week does not light up every row.
 */
export const NEAR_PCT = 80;

export interface StateFacts {
  on: boolean;
  /** The provider refuses the sign-in (revoked, expired with no renewal). */
  relogin: boolean;
  /** ISO time a limit or cap holds the account until, if any. */
  holdUntil?: string;
  /** A cap holds the account now even with no time given. */
  capBlocked?: boolean;
  /** Usage reading failed, or nothing was ever read. */
  usageUnknown: boolean;
  windows: UsageWindow[];
}

/** The time a full window (100% used) refills: the hold time when no limit named one. */
export function fullWindowResetsAt(windows: UsageWindow[]): string | undefined {
  const full = windows.filter((w) => (w.usedPct ?? 0) >= 100 && w.resetsAt);
  // The latest refill decides, since the account stays held until every full window is back.
  return full.map((w) => w.resetsAt as string).sort().pop();
}

export function accountState(f: StateFacts, now = Date.now()): AccountState {
  if (!f.on) return "off";
  if (f.relogin) return "relogin";
  const holdAt = f.holdUntil ? Date.parse(f.holdUntil) : Number.NaN;
  const holding = (Number.isFinite(holdAt) && holdAt > now) || !!f.capBlocked;
  const full = f.windows.some((w) => (w.usedPct ?? 0) >= 100 && (!w.resetsAt || Date.parse(w.resetsAt) > now));
  if (holding || full) return "held";
  if (f.usageUnknown) return "unknown";
  if (f.windows.some((w) => (w.usedPct ?? 0) >= NEAR_PCT)) return "near";
  return "ready";
}

/**
 * The summary's "Usable now": ready or near limit. An account whose usage cannot be read is
 * not counted; rotation may still pick it, but nobody can tell how much it has left.
 */
export function isUsable(state: AccountState): boolean {
  return state === "ready" || state === "near";
}

/** The account needs the user to do something (the summary's "Needs you"). */
export function needsUser(state: AccountState): boolean {
  return state === "relogin" || state === "unknown";
}
