/**
 * The seven Claude accounts of the Settings → Accounts design (designs/settings-accounts-va-ai-provider/acct-kit.js),
 * as the server's list and usage routes answer. "Now" is Fri 25 Dec 2026 23:10 at GMT+7 (16:10Z).
 */
import type { AccountInfo, AccountUsageEntry } from "../../src/web/lib/api-settings";
import type { LimitBucket } from "../../src/types/chat";

export const ZONE = { timeZone: "Asia/Bangkok" }; // GMT+7, no daylight saving
export const NOW = Date.parse("2026-12-25T16:10:00Z");
const sec = (iso: string) => Math.floor(Date.parse(iso) / 1000);

/** A local GMT+7 time as UTC ISO: "2026-12-26 00:15" → 2026-12-25T17:15:00.000Z. */
export const local = (t: string) => new Date(Date.parse(t.replace(" ", "T") + ":00+07:00")).toISOString();

export function bucket(pct: number, resetsLocal: string | null, windowHours = 168): LimitBucket {
  return { utilization: pct / 100, resetsAt: resetsLocal ? local(resetsLocal) : "", resetsInMinutes: null, resetsInHours: null, windowHours };
}

export function info(id: string, over: Partial<AccountInfo> = {}): AccountInfo {
  return {
    id, label: id, email: `${id}@example.com`, expiresAt: sec("2027-01-01T00:00:00Z"), status: "active", cooldownUntil: null,
    priority: 0, totalRequests: 0, lastUsedAt: null, profileData: null, createdAt: 0, hasRefreshToken: true, grantedAt: null,
    reauthRequired: false, grantExpiresAt: sec("2027-01-20T00:00:00Z"), ...over,
  };
}

export function usage(id: string, u: AccountUsageEntry["usage"], over: Partial<AccountUsageEntry> = {}): AccountUsageEntry {
  return { accountId: id, accountLabel: id, accountStatus: "active", isOAuth: true, usage: { lastFetchedAt: "2026-12-25T16:09:50Z", ...u }, ...over };
}

const fable = (pct: number, at: string | null) => ({ ...bucket(pct, at), label: "Fable" });
const grant = (kind: "full" | "weekly" | "fable" | "session", left: number, endsLocal: string, usableNow = false) => ({
  id: `${kind}-${left}`, label: kind, kind, resetsLeft: left, resetsTotal: left, endsAt: local(endsLocal), clears: [], givesBackWeekly: false,
  paused: false, usableNow, useRequiresLimit: true, blocking: [], percentUsed: {},
});

export const CLAUDE_ACCOUNTS: AccountInfo[] = [
  info("work", { label: "Work Max", priority: 0 }),
  info("studio", { label: "Studio" }),
  info("lab", { label: "Lab", grantExpiresAt: sec("2026-12-29T16:00:00Z") }),
  info("night", { label: "Night shift", limitUntil: sec(local("2026-12-26 09:00")), limitReason: "weekly limit reached" }),
  info("oldpro", { label: "Old Pro", reauthRequired: true }),
  info("teamb", { label: "Team B" }),
  info("spare", { label: "Spare", status: "disabled" }),
];

export const CLAUDE_USAGE: AccountUsageEntry[] = [
  usage("work", { session: bucket(12, "2026-12-26 02:40", 5), weekly: bucket(34, "2026-12-30 16:00"), weeklyScoped: [fable(8, "2026-12-30 16:00")],
    limitResets: { grants: [grant("fable", 1, "2027-01-05 23:59")], atLimit: false, exhausted: [] } }),
  usage("studio", { session: bucket(86, "2026-12-26 00:15", 5), weekly: bucket(72, "2026-12-28 09:00"), weeklyScoped: [fable(0, "2026-12-28 09:00")],
    limitResets: { grants: [grant("full", 1, "2026-12-31 23:59")], atLimit: false, exhausted: [] } }),
  usage("lab", { session: bucket(0, null, 5), weekly: bucket(3, "2026-12-29 11:00"), weeklyScoped: [fable(0, "2026-12-29 11:00")] }),
  usage("night", { session: bucket(40, "2026-12-26 01:10", 5), weekly: bucket(100, "2026-12-26 09:00"), weeklyScoped: [fable(61, "2026-12-26 09:00")],
    limitResets: { grants: [grant("weekly", 2, "2027-01-04 23:59", true)], atLimit: true, exhausted: ["seven_day"] } }),
  usage("oldpro", {}, { usageError: { message: "token refused", at: "2026-12-23T16:00:00Z" } }),
  usage("teamb", { lastFetchedAt: "2026-12-25T13:10:00Z" }, { usageError: { message: "Usage could not be read", at: "2026-12-25T16:00:00Z" } }),
  usage("spare", { session: bucket(0, null, 5), weekly: bucket(18, "2026-12-31 20:00") }),
];
