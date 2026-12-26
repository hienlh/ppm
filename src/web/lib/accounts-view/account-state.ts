/**
 * The one rule that turns an account's facts into its state, shared by every provider adapter
 * so a row, the summary line and any later layout can never disagree.
 *
 * It follows how the router picks accounts (`choose` in `ppm-server/src/accounts/claude_accounts.rs`):
 * an account has room while its 5-hour window is under 95% and its weekly window under 100%.
 * Per-model limits (Fable, Opus, Sonnet, scoped weeklies) only stop that model, so they never hold
 * the whole account: adapters pass only the windows that block every turn as `blocking`.
 */
import type { AccountState, UsageWindow } from "./account-row-model";

/**
 * A watched window at or past this share used makes the account "Near limit". Bar colours keep the
 * app's 70 / 90 steps; this is only the state pill, kept above the first colour step so an
 * ordinary busy week does not light up every row.
 */
export const NEAR_PCT = 80;

/** The share at which a window stops every turn: the router's `session < 0.95 && weekly < 1`. */
export function blockLevel(key: UsageWindow["key"]): number {
  return key === "5h" ? 95 : 100;
}

/** The window's limit is reached and its refill is still ahead (or unknown). */
export function isWindowFull(w: UsageWindow, now = Date.now()): boolean {
  return (w.usedPct ?? 0) >= blockLevel(w.key) && (!w.resetsAt || Date.parse(w.resetsAt) > now);
}

export interface StateFacts {
  on: boolean;
  /** The provider refuses the sign-in (revoked, expired with no renewal). */
  relogin: boolean;
  /** ISO time a limit, cap or parking holds the account until, if any. */
  holdUntil?: string;
  /** Something holds the account now even with no time given (a cap, every model group full…). */
  capBlocked?: boolean;
  /** Usage could not be read (never read, or failing and the last reading is old). */
  usageUnknown: boolean;
  /** The windows that stop every turn when full (Claude and Codex: 5-hour and weekly). */
  blocking: UsageWindow[];
  /** The windows whose share decides "Near limit". */
  watched: UsageWindow[];
}

/** When the account is back: the latest refill among its full blocking windows. */
export function fullWindowResetsAt(windows: UsageWindow[], now = Date.now()): string | undefined {
  return windows.filter((w) => isWindowFull(w, now) && w.resetsAt).map((w) => w.resetsAt as string).sort().pop();
}

export function accountState(f: StateFacts, now = Date.now()): AccountState {
  if (!f.on) return "off";
  if (f.relogin) return "relogin";
  const holdAt = f.holdUntil ? Date.parse(f.holdUntil) : Number.NaN;
  const holding = (Number.isFinite(holdAt) && holdAt > now) || !!f.capBlocked;
  if (holding || f.blocking.some((w) => isWindowFull(w, now))) return "held";
  if (f.usageUnknown) return "unknown";
  if (f.watched.some((w) => (w.usedPct ?? 0) >= NEAR_PCT)) return "near";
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

/** A failing read only makes usage "unknown" once the last good reading is this old. */
export const STALE_READING_MS = 30 * 60_000;

/** Usage is unknown: never read, or reads are failing and the last good one is old. */
export function usageIsUnknown(readAt: string | undefined, failing: boolean, now = Date.now()): boolean {
  if (!readAt) return true;
  const at = Date.parse(readAt);
  return failing && (!Number.isFinite(at) || now - at > STALE_READING_MS);
}

/** A window whose refill time has passed has started over: its old share no longer applies. */
export function settleWindow(w: UsageWindow, now = Date.now()): UsageWindow {
  if (!w.resetsAt || Date.parse(w.resetsAt) > now || w.usedPct == null) return w;
  return { ...w, usedPct: 0 };
}
