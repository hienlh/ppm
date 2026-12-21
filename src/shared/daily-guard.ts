/**
 * The Daily guard's reading of one account, as the server answers it in the usage of Claude, Codex and Antigravity
 * accounts alike (`dailyGuard`). The server counts the weekdays by its own calendar, so a browser in another zone sees
 * the same day; the browser draws it and never works it out. Absent when the account reports no running weekly window.
 */
export interface DailyGuardState {
  day: number;
  cap: number;
  used: number;
  blocked: boolean;
}

export interface DailyGuardUsage extends DailyGuardState {
  /** The account's switch. */
  enabled: boolean;
  /** The words a refused turn carries. */
  message: string;
  /** Antigravity only: the reading of each model group that has a weekly window. */
  groups?: { gemini?: DailyGuardGroup; claudeGpt?: DailyGuardGroup };
}

export type DailyGuardGroup = DailyGuardState & { enabled: boolean; message: string };

/** The one tooltip, the same for every provider. */
export const DAILY_GUARD_HELP =
  "Spreads the weekly quota across the five weekdays, 20% more each Monday to Friday from 00:00 by the server's calendar. Weekends keep the previous cap; what you do not use carries forward. Turn it off any time to use the remaining quota freely.";
