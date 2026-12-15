/** Provider facts are independent of included allowance and of PPM's local caps. */
export interface CodexLimitSnapshot {
  limitId?: string | null;
  limitName?: string | null;
  primary?: { usedPercent: number; windowDurationMins?: number | null; resetsAt?: number | null } | null;
  secondary?: CodexLimitSnapshot["primary"];
  credits?: { hasCredits: boolean; unlimited: boolean; balance: string | null } | null;
  rateLimitReachedType?: string | null;
  spendControlReached?: boolean | null;
  individualLimit?: { unit?: string; used: string; limit: string; remainingPercent: number; resetsAt: number } | null;
}
export interface CodexRateLimits {
  rateLimits?: CodexLimitSnapshot | null;
  rateLimitsByLimitId?: Record<string, CodexLimitSnapshot> | null;
  ordinaryUsageAllowed?: boolean | null;
  accountId?: string | null;
}
export interface CodexCreditHold { incidentId: string; reason: string; until: number | null; at: number; clearedAt?: number }
const whole = (v: string): string => Number.isFinite(Number(v)) ? Math.round(Number(v)).toLocaleString() : v;
export function codexCreditLines(limits?: CodexRateLimits): string[] {
  if (!limits) return [];
  const lines: string[] = [];
  if (limits.ordinaryUsageAllowed != null) lines.push(`Included usage: ${limits.ordinaryUsageAllowed ? "available" : "blocked"}`);
  const buckets = { ...(limits.rateLimitsByLimitId ?? {}) };
  if (limits.rateLimits) buckets[limits.rateLimits.limitId ?? "codex"] = limits.rateLimits;
  for (const [id,b] of Object.entries(buckets)) {
    const c=b.credits;
    if(c) lines.push(`${id} credits: ${c.unlimited ? "unlimited" : c.balance != null ? whole(c.balance) : c.hasCredits ? "available" : "none reported"}`);
    if(b.rateLimitReachedType) lines.push(`${id}: ${b.rateLimitReachedType.includes("credits_depleted") ? "credits depleted" : "usage limit reached"}`);
    if(b.individualLimit) {
      const l=b.individualLimit;
      lines.push(`${id} spend: ${whole(l.used)} / ${whole(l.limit)} ${l.unit ?? "credits"}${b.spendControlReached ? " · limit reached" : ""}`);
    } else if(b.spendControlReached === true) lines.push(`${id}: spend limit reached`);
    if(id !== (limits.rateLimits?.limitId ?? "codex")) {
      for(const w of [b.primary,b.secondary]) if(w) lines.push(`${id} ${Math.round((w.windowDurationMins ?? 0)/60)}h: ${Math.round(w.usedPercent)}%${w.resetsAt ? ` · resets ${new Date(w.resetsAt*1000).toLocaleString(undefined,{month:"short",day:"numeric",hour:"2-digit",minute:"2-digit"})}` : ""}`);
    }
  }
  return lines;
}
