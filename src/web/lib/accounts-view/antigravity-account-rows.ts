/**
 * Antigravity accounts (`GET /api/antigravity-accounts` + `/usage`) as `AccountRow`s.
 *
 * Quota comes per model group: the Gemini group's 5-hour and weekly windows lead (they are the
 * `session` / `weekly` buckets), then each other group's windows from `weeklyScoped`. Buckets are
 * brought up to now first, as the Antigravity app shows them. No rename, no priority.
 */
import type { LimitBucket, ScopedLimitBucket, UsageInfo } from "../../../types/chat";
import { AGY_GROUPS, capOf, type AgyCapState, type AgyGroup, type AgyUsageCaps } from "../../../shared/account-usage-caps";
import { currentAntigravityUsage, isAntigravityUsageStale } from "../antigravity-usage-view";
import { ALL_CAPABILITIES, toPct, type AccountRow, type UsageWindow } from "./account-row-model";
import { accountState, fullWindowResetsAt, isWindowFull } from "./account-state";

/** The list route's record. `authFailed` is sent by servers that report a refused Google sign-in. */
export interface AntigravityAccountRecord {
  id: string;
  label: string;
  email?: string | null;
  planType?: string | null;
  status: "active" | "disabled";
  dailyGuardEnabled?: boolean;
  usageCaps?: AgyUsageCaps;
  capState?: AgyCapState;
  authFailed?: boolean;
}

function bucket(key: UsageWindow["key"], label: string, b: LimitBucket | undefined, cap?: number): UsageWindow {
  return {
    key, label,
    usedPct: b ? toPct(b.utilization) : null,
    resetsAt: b?.resetsAt && Number.isFinite(Date.parse(b.resetsAt)) ? b.resetsAt : null,
    ...(cap != null && cap < 100 ? { capPct: cap } : {}),
  };
}

const groupOf = (b: ScopedLimitBucket): string => b.group ?? b.label.split(" · ")[0] ?? b.label;
const capGroup = (name: string): AgyGroup => (/gemini/i.test(name) ? "gemini" : "claudeGpt");

export function antigravityWindows(a: AntigravityAccountRecord, read: UsageInfo | undefined, now = Date.now()): UsageWindow[] {
  const u = read ? currentAntigravityUsage(read, now) : undefined;
  const gem = a.usageCaps?.groups?.gemini;
  const out = [
    bucket("5h", "Gemini · 5-hour", u?.session, capOf(gem, "session")),
    bucket("week", "Gemini · Weekly", u?.weekly, capOf(gem, "weekly")),
  ];
  for (const b of u?.weeklyScoped ?? []) {
    const g = groupOf(b);
    const caps = a.usageCaps?.groups?.[capGroup(g)];
    const five = b.windowHours === 5;
    out.push(bucket(`group:${g}:${five ? "5h" : "week"}`, `${g} · ${five ? "5-hour" : "Weekly"}`, b, capOf(caps, five ? "session" : "weekly")));
  }
  return out;
}

export function antigravityRows(
  accounts: AntigravityAccountRecord[],
  usages: Record<string, UsageInfo>,
  nextAccountId: string | null,
  now = Date.now(),
): AccountRow[] {
  return accounts.map((a) => {
    const read = usages[a.id];
    const windows = antigravityWindows(a, read, now);
    // Each model group runs on its own quota: one group full (or held by its cap) still serves the
    // other group's models, so the account is held only when both known groups are.
    const groupOfWindow = (w: UsageWindow): AgyGroup => (w.key === "5h" || w.key === "week" ? "gemini" : capGroup(w.label));
    const groupHeld = (g: AgyGroup) => !!a.capState?.groups?.[g]?.blocked || windows.some((w) => groupOfWindow(w) === g && isWindowFull(w, now));
    const allHeld = AGY_GROUPS.every(groupHeld);
    const capTimes = AGY_GROUPS.map((g) => a.capState?.groups?.[g]?.blocked?.resetsAt).filter((t): t is string => !!t);
    const holdUntil = allHeld ? [...capTimes, fullWindowResetsAt(windows, now) ?? ""].filter(Boolean).sort().pop() : undefined;
    const capBlock = AGY_GROUPS.map((g) => a.capState?.groups?.[g]?.blocked).find(Boolean);
    const on = a.status !== "disabled";
    const stale = isAntigravityUsageStale(read?.lastFetchedAt, now);
    return {
      provider: "antigravity",
      id: a.id,
      name: a.label || a.email || a.id,
      email: a.email ?? undefined,
      plan: [a.id === "default" ? "~/.gemini" : "Google", a.planType].filter(Boolean).join(" · "),
      on,
      state: accountState({ on, relogin: !!a.authFailed, holdUntil, capBlocked: allHeld, usageUnknown: !read?.lastFetchedAt || stale, blocking: [], watched: windows }, now),
      isNext: a.id === nextAccountId,
      windows,
      holdUntil,
      holdReason: allHeld ? capBlock?.message ?? "every model group is at its limit" : undefined,
      heldBy: allHeld && capBlock ? "cap" : undefined,
      freeResets: [],
      dailyGuardEnabled: !!a.dailyGuardEnabled,
      usageReadAt: read?.lastFetchedAt,
      usageError: stale ? "Usage has not been read for a while; the bars show the last reading." : undefined,
      capabilities: {
        ...ALL_CAPABILITIES, rename: false, priority: false, tokenTest: false, profile: false, export: false, refreshOne: false,
        // The local ~/.gemini sign-in belongs to Antigravity itself: switch it off here, never remove or re-sign it.
        remove: a.id !== "default", signIn: a.id !== "default",
      },
    };
  });
}
