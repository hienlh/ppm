/**
 * Fable's own weekly limit on a Claude account, and how much a Fable reset would give back — the numbers that say
 * whether spending one is worth it. Pure, so it is tested without the card.
 *
 * - Fable's limit is the `weeklyScoped` bucket labelled "Fable" (Anthropic's `limits[]`, kind `weekly_scoped`).
 * - A Fable reset gives back what Fable used of the weekly limit, which the usage read reports as the grant's
 *   `percentUsed.seven_day_overage_included`. With no such number, nothing says how much: `givesBack` is null and the
 *   card says so rather than guess.
 */
import type { ClaudeLimitResets, ScopedLimitBucket } from "../../../../types/chat";

export interface FableUsage {
  /** 0–100, Fable's own weekly limit used; absent when the account reports no Fable limit. */
  percentUsed?: number;
  resetsAt?: string;
  /** Fable resets the account still holds. */
  resetsLeft: number;
  /** 0–100 of the weekly limit one Fable reset would give back; null when the usage read gives no number. */
  givesBack: number | null;
}

const GIVES_BACK_KEY = "seven_day_overage_included";

export function fableUsage(u: { weeklyScoped?: ScopedLimitBucket[]; limitResets?: ClaudeLimitResets }): FableUsage | null {
  const bucket = u.weeklyScoped?.find((b) => b.label.trim().toLowerCase() === "fable");
  const grants = (u.limitResets?.grants ?? []).filter((g) => g.kind === "fable" && g.resetsLeft > 0);
  if (!bucket && grants.length === 0) return null;
  const backs = grants.map((g) => g.percentUsed?.[GIVES_BACK_KEY]).filter((n): n is number => typeof n === "number" && Number.isFinite(n));
  return {
    ...(bucket ? { percentUsed: Math.round(bucket.utilization * 100), resetsAt: bucket.resetsAt || undefined } : {}),
    resetsLeft: grants.reduce((n, g) => n + g.resetsLeft, 0),
    givesBack: backs.length ? Math.round(Math.max(...backs)) : null,
  };
}

/** The line under the usage: what a Fable reset would give back, or that it cannot be told. Null with no resets. */
export function fableResetLine(f: FableUsage): string | null {
  if (f.resetsLeft === 0) return null;
  return f.givesBack === null
    ? "Can't tell how much a Fable reset gives back: the usage read has no number for it."
    : `A Fable reset gives back ~${f.givesBack}% of your weekly limit.`;
}
