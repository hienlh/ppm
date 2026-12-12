/**
 * Beside an account's free resets: how much of Fable's own weekly limit is used, when it resets, and what a Fable
 * reset would give back of the weekly limit. Renders nothing for an account with neither a Fable limit nor a Fable
 * reset. The numbers come from `fableUsage` (`claude-fable-usage.ts`).
 */
import type { ClaudeLimitResets, ScopedLimitBucket } from "../../../../types/chat";
import { pctColor, formatResetAt } from "./account-usage-format";
import { fableResetLine, fableUsage } from "./claude-fable-usage";

export function ClaudeFableUsageLine({ usage }: { usage: { weeklyScoped?: ScopedLimitBucket[]; limitResets?: ClaudeLimitResets } }) {
  const f = fableUsage(usage);
  if (!f) return null;
  const resets = formatResetAt(f.resetsAt);
  const line = fableResetLine(f);
  return (
    <div className="w-full space-y-0.5 text-[11px]" data-testid="fable-usage">
      <div className="flex items-baseline justify-between gap-2">
        <span className="text-[10px] font-semibold uppercase tracking-wide text-text-subtle">Fable</span>
        {f.percentUsed !== undefined ? (
          <span className="tabular-nums text-text-secondary">
            <span className={`font-medium ${pctColor(f.percentUsed)}`}>{f.percentUsed}%</span> used
            {resets && <span className="text-text-subtle"> · resets {resets}</span>}
          </span>
        ) : (
          <span className="text-text-subtle">No Fable limit reported</span>
        )}
      </div>
      {line && <p className="text-text-subtle" data-testid="fable-reset-gives-back">{line}</p>}
    </div>
  );
}
