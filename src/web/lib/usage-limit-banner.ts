/**
 * The usage-limit banner over the composer (ppm/152, from Claude Code's "You've used 76% of your
 * weekly limit · resets …" notice): which window to warn about, whether the person dismissed it
 * for this window already, and which other account still has room.
 *
 * The footer's rings show the same figures, but a ring does not say when the window resets, and
 * nobody reads a ring until it is too late.
 */
import { antigravityRingBuckets } from "@/lib/antigravity-usage-view";
import { highestPct, orderSwitchAccounts, percent, type SwitchAccount } from "@/lib/chat-account-switch";
import { bucketResetsAt, formatResetClock } from "@/components/settings/accounts/account-usage-format";
import type { UsageInfo } from "../../types/chat";

/** The banner shows from this share of a window. */
export const USAGE_BANNER_PCT = 75;

export type UsageWindowKey = "five_hour" | "week";

export interface UsageLimitWindow {
  key: UsageWindowKey;
  pct: number;
  resetsAt: string | null;
}

const NAMES: Record<UsageWindowKey, string> = { five_hour: "5-hour limit", week: "weekly limit" };

/**
 * This chat's windows, read the way the footer's ring reads them. Nothing while the chat is moving
 * to an account whose figures have not arrived: the previous account's numbers would be wrong.
 */
export function chatLimitWindows({ usageInfo, providerId, model, pickedAccountId, now = Date.now() }: {
  usageInfo: UsageInfo;
  providerId: string | undefined;
  model: string | null | undefined;
  pickedAccountId: string | null | undefined;
  now?: number;
}): UsageLimitWindow[] {
  if (providerId === "antigravity") {
    const ring = antigravityRingBuckets(usageInfo, model, now);
    return windows(
      percent(ring.session?.utilization), bucketResetsAt(ring.session, now),
      percent(ring.weekly?.utilization), bucketResetsAt(ring.weekly, now),
    );
  }
  if (pickedAccountId && pickedAccountId !== usageInfo.activeAccountId) return [];
  return windows(
    percent(usageInfo.fiveHour), bucketResetsAt(usageInfo.session, now) ?? usageInfo.fiveHourResetsAt ?? null,
    percent(usageInfo.sevenDay), bucketResetsAt(usageInfo.weekly, now) ?? usageInfo.sevenDayResetsAt ?? null,
  );
}

function windows(fivePct: number | null, fiveAt: string | null, weekPct: number | null, weekAt: string | null): UsageLimitWindow[] {
  const out: UsageLimitWindow[] = [];
  if (fivePct != null) out.push({ key: "five_hour", pct: fivePct, resetsAt: fiveAt });
  if (weekPct != null) out.push({ key: "week", pct: weekPct, resetsAt: weekAt });
  return out;
}

/** Where a dismissal is kept: one per provider, account and window. */
export function dismissKey(providerId: string | undefined, accountId: string | null | undefined, key: UsageWindowKey): string {
  return `${providerId || "claude"}:${accountId ?? "default"}:${key}`;
}

/**
 * The window to warn about: the fullest one at or past the threshold that was not dismissed for
 * its current period. A dismissal names the reset it was made for, so the next period warns again.
 */
export function bannerWindow(
  list: readonly UsageLimitWindow[],
  dismissed: Readonly<Record<string, string>>,
  keyOf: (key: UsageWindowKey) => string,
): UsageLimitWindow | null {
  const shown = list
    .filter((w) => w.pct >= USAGE_BANNER_PCT && dismissed[keyOf(w.key)] !== periodOf(w))
    // Fullest first; on a tie the weekly window, which takes longer to come back.
    .sort((a, b) => b.pct - a.pct || (a.key === "week" ? -1 : 1));
  return shown[0] ?? null;
}

/** The period a dismissal belongs to: its reset time, or "unknown" when the API gave none. */
export function periodOf(w: UsageLimitWindow): string {
  return w.resetsAt ?? "unknown";
}

/** "You've used 76% of your weekly limit", and the reset as its own part. */
export function bannerText(w: UsageLimitWindow, now = Date.now()): { used: string; resets: string | null } {
  const used = w.pct >= 100 ? `You've hit your ${NAMES[w.key]}` : `You've used ${w.pct}% of your ${NAMES[w.key]}`;
  const clock = formatResetClock(w.resetsAt, now);
  return { used, resets: clock ? `resets ${clock}` : null };
}

/** Another signed-in account below the threshold on both windows, the one with most room first. */
export function accountWithRoom(accounts: readonly SwitchAccount[], currentId: string | null | undefined): SwitchAccount | null {
  const { usable } = orderSwitchAccounts(accounts, currentId ?? null);
  return usable.find((a) => {
    if (a.id === currentId || a.signedOut || a.refusal) return false;
    const top = highestPct(a);
    return top != null && top < USAGE_BANNER_PCT;
  }) ?? null;
}

const STORAGE_KEY = "ppm.usage-banner-dismissed";

/** Dismissals on this device, `{ [dismissKey]: period }`. */
export function readDismissed(): Record<string, string> {
  try {
    const raw = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(raw)) if (typeof v === "string") out[k] = v;
    return out;
  } catch {
    return {};
  }
}

/**
 * Remember a dismissal for this window's current period. Periods already over are dropped on the
 * way, so the record stays one entry per account and window.
 */
export function writeDismissed(key: string, period: string, now = Date.now()): Record<string, string> {
  const next: Record<string, string> = {};
  for (const [k, v] of Object.entries(readDismissed())) {
    const at = Date.parse(v);
    if (Number.isFinite(at) && at <= now) continue;
    next[k] = v;
  }
  next[key] = period;
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify(next)); } catch { /* private mode: this page only */ }
  return next;
}
