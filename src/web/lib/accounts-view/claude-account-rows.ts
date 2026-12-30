/**
 * Claude accounts (`GET /api/accounts` + `GET /api/accounts/usage`) as `AccountRow`s, in the
 * order the server lists them, with the priority rank the router uses.
 */
import type { AccountInfo, AccountUsageEntry, OAuthProfileData } from "../api-settings";
import type { ClaudeLimitResetGrant, LimitBucket } from "../../../types/chat";
import { capOf } from "../../../shared/account-usage-caps";
import { priorityOf } from "../../../shared/account-priority";
import { ALL_CAPABILITIES, secondsToIso, toPct, type AccountRow, type FreeReset, type UsageWindow } from "./account-row-model";
import { accountState, fullWindowResetsAt, settleWindow, usageIsUnknown } from "./account-state";
import { priorityRanks } from "./account-rank";

/** A sign-in ending within this long warns, as the card always has. */
const SIGN_IN_WARN_MS = 5 * 86_400_000;

const RESET_KIND: Record<ClaudeLimitResetGrant["kind"], string> = {
  full: "Full reset", weekly: "Weekly reset", fable: "Fable reset", session: "5-hour reset",
};

/** "Max 20x", "Max 5x", "Max", "Pro", "Team", "API key" — whatever the profile says, or nothing. */
export function claudePlan(info: AccountInfo, isOAuth?: boolean): string | undefined {
  if (isOAuth === false || (isOAuth === undefined && !info.expiresAt)) return "API key";
  const p: OAuthProfileData | null = info.profileData;
  const tier = p?.organization?.rate_limit_tier ?? "";
  const x = /max_(\d+x)/i.exec(tier)?.[1];
  if (x) return `Max ${x}`;
  if (p?.account?.has_claude_max) return "Max";
  if (p?.account?.has_claude_pro) return "Pro";
  const type = p?.organization?.organization_type;
  if (type && /team/i.test(type)) return "Team";
  if (type && /enterprise/i.test(type)) return "Enterprise";
  return undefined;
}

/** The sign-in is refused: revoked by the provider, or expired with nothing to renew it. */
export function claudeNeedsSignIn(info: AccountInfo, now = Date.now()): boolean {
  if (info.reauthRequired) return true;
  return !info.hasRefreshToken && !!info.expiresAt && info.expiresAt * 1000 < now;
}

function bucketWindow(key: UsageWindow["key"], label: string, b: LimitBucket | undefined, cap?: number): UsageWindow | null {
  if (!b) return null;
  const resetsAt = b.resetsAt && Number.isFinite(Date.parse(b.resetsAt)) ? b.resetsAt : null;
  return { key, label, usedPct: toPct(b.utilization), resetsAt, ...(cap != null && cap < 100 ? { capPct: cap } : {}) };
}

/** The windows in the order the table reads them: 5-hour, Weekly, Fable, then per-model weeklies. */
export function claudeWindows(info: AccountInfo, entry?: AccountUsageEntry): UsageWindow[] {
  const u = entry?.usage ?? {};
  const caps = info.usageCaps;
  const fable = u.weeklyScoped?.find((b) => b.label.trim().toLowerCase() === "fable");
  const others = (u.weeklyScoped ?? []).filter((b) => b !== fable);
  const list = [
    bucketWindow("5h", "5-hour", u.session, capOf(caps, "session")),
    bucketWindow("week", "Weekly", u.weekly, capOf(caps, "weekly")),
    bucketWindow("fable", "Fable weekly", fable, capOf(caps, "fable")),
    bucketWindow("opus", "Weekly (Opus)", u.weeklyOpus),
    bucketWindow("sonnet", "Weekly (Sonnet)", u.weeklySonnet),
    ...others.map((b) => bucketWindow(`group:${b.label}`, `Weekly (${b.label})`, b)),
  ];
  return list.filter((w): w is UsageWindow => w !== null);
}

export function claudeFreeResets(entry?: AccountUsageEntry): FreeReset[] {
  return (entry?.usage.limitResets?.grants ?? [])
    .filter((g) => g.resetsLeft > 0)
    .map((g) => ({ kind: RESET_KIND[g.kind] ?? g.label, left: g.resetsLeft, endsAt: g.endsAt, usableNow: g.usableNow, grantId: g.id }))
    .sort((a, b) => (a.endsAt ?? "~").localeCompare(b.endsAt ?? "~"));
}

export function claudeRows(
  accounts: AccountInfo[],
  usages: AccountUsageEntry[],
  nextAccountId: string | null,
  now = Date.now(),
): AccountRow[] {
  const byId = new Map(usages.map((u) => [u.accountId, u]));
  const ranks = priorityRanks(accounts.map((a) => ({ id: a.id, priority: priorityOf(a) })));
  return accounts.map((info) => {
    const entry = byId.get(info.id);
    const windows = claudeWindows(info, entry).map((w) => settleWindow(w, now));
    // Only these stop every turn; Fable, Opus, Sonnet and scoped weeklies stop their own model only.
    const blocking = windows.filter((w) => w.key === "5h" || w.key === "week");
    const relogin = claudeNeedsSignIn(info, now);
    const blocked = info.capState?.blocked ?? null;
    // Parked after hitting a limit (cooldown parking): chats skip it until then.
    const parkedUntil = info.status === "cooldown" && (info.cooldownUntil ?? 0) * 1000 > now ? secondsToIso(info.cooldownUntil) : undefined;
    const holdUntil = secondsToIso(info.limitUntil) ?? blocked?.resetsAt ?? parkedUntil ?? fullWindowResetsAt(blocking, now);
    // An API key has no usage to read (the server keeps its card neutral on purpose), so it never needs the user for that.
    // The usage entry says which it is; only without one does a missing expiry stand for an API key.
    const apiKey = entry ? entry.isOAuth === false : !info.expiresAt;
    const usageUnknown = !apiKey && usageIsUnknown(entry?.usage.lastFetchedAt, !!entry?.usageError, now);
    const signInEnds = secondsToIso(info.grantExpiresAt);
    const on = info.status !== "disabled";
    return {
      provider: "claude",
      id: info.id,
      name: info.label || info.email || info.profileData?.account?.email || info.id,
      email: info.email ?? info.profileData?.account?.email ?? undefined,
      org: info.profileData?.organization?.name ?? undefined,
      plan: claudePlan(info, entry?.isOAuth),
      rank: ranks.get(info.id),
      priority: priorityOf(info),
      on,
      state: accountState({ on, relogin, holdUntil, capBlocked: !!blocked, usageUnknown, blocking, watched: blocking }, now),
      isNext: info.id === nextAccountId,
      windows,
      holdUntil,
      holdReason: info.limitReason ?? blocked?.message ?? undefined,
      heldBy: blocked && !info.limitUntil ? "cap" : undefined,
      freeResets: claudeFreeResets(entry),
      dailyGuardEnabled: !!info.dailyGuardEnabled,
      signInEndsAt: signInEnds,
      signInWarn: !!signInEnds && Date.parse(signInEnds) - now < SIGN_IN_WARN_MS,
      usageReadAt: entry?.usage.lastFetchedAt,
      usageError: entry?.usageError ? `Last usage read failed: ${entry.usageError.message}` : undefined,
      sameAs: info.sameAccountAs?.map((s) => s.label || s.id),
      // A dead token can neither be exported nor tested usefully, and an API key has no sign-in to
      // export or usage to refresh; the old card refused the same.
      capabilities: { ...ALL_CAPABILITIES, export: !relogin && !apiKey && info.hasRefreshToken, tokenTest: !relogin, refreshOne: !apiKey, profile: !!info.profileData },
      switchLocked: info.status === "cooldown" ? "Parked after reaching a limit; it comes back by itself" : undefined,
    };
  });
}
