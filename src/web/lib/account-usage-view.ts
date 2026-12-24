/**
 * What the "Account and usage" popover shows (ppm/180, Claude Code's own popover): who the account
 * is, its plan, and one row per limit with its share used, when it resets and how far away that is.
 *
 * Pure: the popover only draws what these return, so the wording and the colours are tested here.
 */
import type { OAuthProfileData } from "./api-settings";
import type { LimitBucket, ScopedLimitBucket } from "../../types/chat";
import { percent } from "./chat-account-switch";
import { bucketResetsAt, formatResetCountdown } from "@/components/settings/accounts/account-usage-format";

export interface LimitRow {
  key: string;
  /** "5-hour limit", "Weekly limit", "Fable limit". */
  title: string;
  pct: number;
  resetsAt: string | null;
}

/** The buckets one account has, from whichever source holds that account's figures. */
export interface AccountBuckets {
  session?: LimitBucket | null;
  weekly?: LimitBucket | null;
  weeklyScoped?: ScopedLimitBucket[] | null;
  /** Plain 0-1 figures, for a source that carries no bucket (Codex's older answer). */
  fiveHour?: number | null;
  sevenDay?: number | null;
}

/** One row per window the provider reported, in Claude Code's order; a window it said nothing about is left out. */
export function limitRows(b: AccountBuckets, now = Date.now()): LimitRow[] {
  const rows: LimitRow[] = [];
  const add = (key: string, title: string, bucket: LimitBucket | null | undefined, plain?: number | null) => {
    const pct = percent(bucket?.utilization ?? plain);
    if (pct == null) return;
    rows.push({ key, title, pct, resetsAt: bucketResetsAt(bucket, now) });
  };
  add("five_hour", "5-hour limit", b.session, b.fiveHour);
  add("week", "Weekly limit", b.weekly, b.sevenDay);
  for (const s of b.weeklyScoped ?? []) add(`scoped:${s.label}`, `${s.label} limit`, s);
  return rows;
}

/**
 * "Resets at 5:59 AM · in 1h 53m" the same day, "Resets Wed, Dec 16 at 11:59 AM · in 7h 53m" on another,
 * in the viewer's zone. Null when the provider gave no reset time.
 */
export function resetLine(resetsAt: string | null, now = Date.now()): string | null {
  if (!resetsAt) return null;
  const at = new Date(resetsAt);
  if (!Number.isFinite(at.getTime())) return null;
  const countdown = formatResetCountdown(resetsAt, now);
  if (countdown === "now") return "Resets now";
  const time = at.toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });
  const sameDay = at.toDateString() === new Date(now).toDateString();
  const when = sameDay
    ? `at ${time}`
    : `${at.toLocaleDateString("en-US", { weekday: "short", month: "short", day: "numeric" })} at ${time}`;
  return `Resets ${when}${countdown ? ` · ${countdown}` : ""}`;
}

/** Keys ("five_hour@<reset time>") of the rows whose reset time has passed: the figure beside them is from before the reset. */
export function passedResets(rows: LimitRow[], now = Date.now()): string[] {
  return rows.filter((r) => r.resetsAt && Date.parse(r.resetsAt) <= now).map((r) => r.key + "@" + r.resetsAt);
}

/** Milliseconds until the first reset still ahead, or null when none is. */
export function msUntilNextReset(rows: LimitRow[], now = Date.now()): number | null {
  const ahead = rows.map((r) => (r.resetsAt ? Date.parse(r.resetsAt) - now : NaN)).filter((ms) => ms > 0);
  return ahead.length ? Math.min(...ahead) : null;
}

const CLAUDE_ORG_PLANS: Record<string, string> = {
  claude_team: "Claude Team",
  claude_enterprise: "Claude Enterprise",
  claude_max: "Claude Max",
  claude_pro: "Claude Pro",
};

/**
 * "Claude Team · Nxsys": the plan, and the organization's name where the plan is an organization's
 * (a personal plan's organization is named after its owner, which says nothing new).
 */
export function claudePlanLine(profile: OAuthProfileData | null | undefined): string | null {
  const type = profile?.organization?.organization_type ?? "";
  const plan = CLAUDE_ORG_PLANS[type]
    ?? (profile?.account?.has_claude_max ? "Claude Max" : profile?.account?.has_claude_pro ? "Claude Pro" : null);
  const org = profile?.organization?.name?.trim();
  const isOrgPlan = type === "claude_team" || type === "claude_enterprise";
  if (plan && isOrgPlan && org) return `${plan} · ${org}`;
  return plan;
}

/** Where each provider lets the person see and manage their usage. */
export function manageUsageLink(providerId: string | undefined): { href: string; label: string } | null {
  if (!providerId || providerId === "claude") return { href: "https://claude.ai/settings/usage", label: "Manage usage on claude.ai" };
  if (providerId === "codex") return { href: "https://chatgpt.com/codex/settings/usage", label: "Manage usage on chatgpt.com" };
  return null;
}
