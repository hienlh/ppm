/**
 * Per-account usage caps, as the server stores and reports them (`ppm-server/src/accounts/usage_caps.rs`).
 *
 * A cap is a whole percent from 1 to 100; an unset one is 100 and changes nothing. Below 100 the
 * server keeps the account out of every pick once it reaches the cap (or is projected to reach it
 * before the next usage reading), and moves a chat on it at its next turn. The decision is the
 * server's: this file only names the shapes and draws the text, so the card can never disagree
 * with the router.
 */

export type CapWindow = "session" | "weekly" | "fable" | "dailyWeek" | "daily5h";

/** The two caps on how much one day may spend, counted from local midnight. */
export const DAILY_WINDOWS: CapWindow[] = ["dailyWeek", "daily5h"];
/** `daily5h` adds up several 5-hour windows, so it may pass 100. */
export const DAILY_5H_MAX = 1000;

/** What the account record carries. A missing window is 100. */
export type UsageCaps = Partial<Record<CapWindow, number>>;

/** What a PATCH sends: `null` removes a cap. */
export type UsageCapsPatch = Partial<Record<CapWindow, number | null>>;

/** Why the server holds an account back right now. */
export interface CapBlock {
  window: CapWindow;
  cap: number;
  /** Percent, as last read. */
  used: number;
  /** Percent, projected to the next reading. */
  projected: number;
  /** Percentage points per minute, when two readings gave one. */
  rate: number | null;
  ageMinutes: number;
  /** Only the projection crossed the cap, not the reading itself. */
  early: boolean;
  resetsAt: string | null;
  message: string;
}

/**
 * A cap below 100 the newest reading has no figure for (none read yet, every read failing, or a
 * reading without that window). The server keeps the account serving and says so here.
 */
export interface CapUnchecked {
  window: CapWindow;
  cap: number;
  /** "no usage has been read yet" / "its last usage reading has no Fable weekly figure". */
  reason: string;
  /** The whole sentence, with the account's name: what the Assistant and refusals say. */
  message: string;
}

/** `capState` on an account from the list routes. */
export interface CapState {
  /** Held back from every turn. */
  blocked: CapBlock | null;
  /** Held back from Fable turns only. */
  fableBlocked: CapBlock | null;
  /** Caps PPM cannot check right now. Absent from servers older than this field. */
  unchecked?: CapUnchecked[];
  /** What today has spent against each daily cap (percent), null when that cap is off or unread. */
  dailyUsed?: { dailyWeek: number | null; daily5h: number | null };
}

/** Antigravity: caps and state per model group. */
export type AgyGroup = "gemini" | "claudeGpt";
export const AGY_GROUPS: AgyGroup[] = ["gemini", "claudeGpt"];
export const AGY_GROUP_LABEL: Record<AgyGroup, string> = { gemini: "Gemini", claudeGpt: "Claude & GPT" };
export interface AgyUsageCaps { groups?: Partial<Record<AgyGroup, UsageCaps>> }
export interface AgyCapState { groups: Partial<Record<AgyGroup, CapState>> }

export const CAP_PRESETS = [80, 90, 95, 100] as const;

export const CAP_WINDOW_LABEL: Record<CapWindow, string> = {
  session: "5-hour",
  weekly: "Weekly",
  fable: "Fable weekly",
  dailyWeek: "Weekly per day",
  daily5h: "5-hour per day",
};

/** One line under a window's field in the caps dialog. */
export const CAP_WINDOW_HINT: Partial<Record<CapWindow, string>> = {
  dailyWeek: "Most of the weekly quota one day may use, counted from midnight.",
  daily5h: "Most 5-hour usage one day may add up to, counted from midnight. Several windows count together, so it may pass 100%.",
};

export function capMax(w: CapWindow): number {
  return w === "daily5h" ? DAILY_5H_MAX : 100;
}

/** The cap of one window, 100 when unset or out of range. */
export function capOf(caps: UsageCaps | null | undefined, w: CapWindow): number {
  const v = caps?.[w];
  return typeof v === "number" && Number.isInteger(v) && v >= 1 && v <= capMax(w) ? v : 100;
}

/**
 * Whether a window has a cap. For `daily5h` 100 is a real cap (one full window a day), so only
 * an absent value means off; for every other window 100 is "no cap".
 */
export function isCapSet(caps: UsageCaps | null | undefined, w: CapWindow): boolean {
  return w === "daily5h" ? typeof caps?.daily5h === "number" && capOf(caps, w) === caps.daily5h : capOf(caps, w) < 100;
}

export function hasAnyCap(caps: UsageCaps | null | undefined, windows: CapWindow[] = ["session", "weekly", "fable", "dailyWeek", "daily5h"]): boolean {
  return windows.some((w) => isCapSet(caps, w));
}

/**
 * The windows a Claude account's caps are shown and edited for: 5-hour and weekly, and Fable when
 * the account reports a Fable bar or already has a Fable cap (one set before its reading lost the
 * Fable figure must stay visible, and removable).
 */
export function claudeCapWindows(
  usage: { weeklyScoped?: { label: string }[] } | null | undefined,
  caps: UsageCaps | null | undefined,
): CapWindow[] {
  const fable = usage?.weeklyScoped?.some((b) => b.label.trim().toLowerCase() === "fable") || capOf(caps, "fable") < 100;
  return fable ? ["session", "weekly", "fable", ...DAILY_WINDOWS] : ["session", "weekly", ...DAILY_WINDOWS];
}

/**
 * "" when the text is a valid cap, else why not. Mirrors the server, which is what enforces it.
 * `daily5h` may be left empty: that is "off".
 */
export function capInputError(text: string, w: CapWindow = "session"): string {
  const t = text.trim();
  if (w === "daily5h" && t === "") return "";
  const max = capMax(w);
  const bad = "Enter a whole number from 1 to " + max;
  if (!/^\d+$/.test(t)) return bad;
  const n = Number(t);
  return n >= 1 && n <= max ? "" : bad;
}

/** What the dialog sends for a window: `null` removes the cap. */
export function capPatchValue(text: string, w: CapWindow): number | null {
  const t = text.trim();
  if (w === "daily5h" && t === "") return null;
  return Number(t);
}

/** "5-hour 95% · Weekly 95%", or null when nothing is capped. */
export function capSummary(caps: UsageCaps | null | undefined, windows: CapWindow[]): string | null {
  const set = windows.filter((w) => isCapSet(caps, w));
  if (set.length === 0) return null;
  return set.map((w) => `${CAP_WINDOW_LABEL[w]} ${capOf(caps, w)}%`).join(" · ");
}

/** The chip on a held-back card: "Cap reached · 95%". */
export function capChipText(block: CapBlock): string {
  return block.early ? `Near cap · ${block.cap}%` : `Cap reached · ${block.cap}%`;
}

/** The line under the bars of a held-back card. `now` is injectable for tests. */
export function capHeldBackText(block: CapBlock, fableOnly = false, now = Date.now()): string {
  const what = fableOnly ? "Held back from Fable turns." : "Held back from new turns.";
  const back = block.resetsAt ? ` ${CAP_WINDOW_LABEL[block.window]} resets ${formatBack(block.resetsAt, now)}.` : "";
  if (!block.early) return `${what}${back}`;
  const why = block.rate != null
    ? ` ${Math.round(block.used)}% read ${Math.round(block.ageMinutes)} min ago, rising about ${block.rate.toFixed(1)}%/min.`
    : ` ${Math.round(block.used)}% read ${Math.round(block.ageMinutes)} min ago.`;
  return `${what.replace(".", " early.")}${why}${back}`;
}

function formatBack(iso: string, now: number): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return "soon";
  const time = at.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return at.getTime() - now < 20 * 3_600_000 ? time : `${at.toLocaleDateString(undefined, { weekday: "short" })} ${time}`;
}

/**
 * "Weekly cap 95% not checked: no usage has been read yet. PPM may spend past it." for each cap
 * the server cannot check. The server's own `message` leads with the account's name, which the
 * card already shows above it.
 */
export function capUncheckedLines(state: CapState | null | undefined): string[] {
  return (state?.unchecked ?? []).map((u) =>
    `${CAP_WINDOW_LABEL[u.window]} cap ${u.cap}% not checked: ${u.reason}. PPM may spend past it.`);
}

/** The reason a chat may not switch onto this account, or null. */
export function capRefusal(state: CapState | null | undefined): string | null {
  const b = state?.blocked;
  return b ? `At its ${b.cap}% ${CAP_WINDOW_LABEL[b.window].toLowerCase()} cap` : null;
}

/** "Today: 12% of weekly · 140% of 5-hour", from the server's `dailyUsed`; null when no daily cap has a figure. */
export function capTodayText(state: CapState | null | undefined): string | null {
  const u = state?.dailyUsed;
  if (!u) return null;
  const parts: string[] = [];
  if (typeof u.dailyWeek === "number") parts.push(u.dailyWeek + "% of weekly");
  if (typeof u.daily5h === "number") parts.push(u.daily5h + "% of 5-hour");
  return parts.length ? "Today: " + parts.join(" · ") : null;
}
