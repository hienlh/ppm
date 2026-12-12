/**
 * Right under an account's "Weekly (Fable)" bar: what a Fable reset would give back of the weekly limit, or that the
 * usage read gives no number for it. The bar above already says how much of Fable's limit is used and when it resets,
 * so this says only what the bar cannot. Renders nothing for an account with no Fable reset. The numbers come from
 * `fableUsage` (`claude-fable-usage.ts`).
 */
import type { ClaudeLimitResets, ScopedLimitBucket } from "../../../../types/chat";
import { fableResetLine, fableUsage } from "./claude-fable-usage";

export function ClaudeFableUsageLine({ usage }: { usage: { weeklyScoped?: ScopedLimitBucket[]; limitResets?: ClaudeLimitResets } }) {
  const f = fableUsage(usage);
  const line = f && fableResetLine(f);
  if (!line) return null;
  return <p className="text-[11px] text-text-subtle break-words" data-testid="fable-reset-gives-back">{line}</p>;
}
