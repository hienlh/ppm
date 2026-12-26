/**
 * The four-cell answer line at the top of a provider's accounts: how many can take a chat now, the
 * next refill (exact date and time), the free resets held, and what needs the user. "Needs you"
 * opens the first such account's row.
 */
import { useRef } from "react";
import { CheckCircle2, Clock, Ticket, TriangleAlert } from "@/lib/icons";
import { useElementWidth } from "@/hooks/use-element-width";
import type { AccountsSummary } from "@/lib/accounts-view/accounts-summary";
import { formatDay, formatResetDateTime } from "@/lib/accounts-view/reset-date-time";

interface Cell { key: string; icon: typeof Clock; label: string; value: string; sub?: string; tone?: "ok" | "error"; onClick?: () => void }

export function summaryCells(s: AccountsSummary): Cell[] {
  const need = s.needsYou;
  return [
    {
      key: "usable", icon: CheckCircle2, label: "Usable now", value: `${s.usable.n} of ${s.usable.of}`,
      sub: s.usable.near ? `${s.usable.near} near limit` : undefined, tone: s.usable.n > 0 ? "ok" : "error",
    },
    {
      key: "next", icon: Clock, label: "Next reset",
      value: s.nextReset ? formatResetDateTime(s.nextReset.at) ?? "—" : "—",
      sub: s.nextReset ? `${s.nextReset.account} ${s.nextReset.window}` : "nothing used yet",
    },
    {
      key: "resets", icon: Ticket, label: "Free resets",
      value: s.freeResets ? `${s.freeResets.count} on ${s.freeResets.accounts} account${s.freeResets.accounts > 1 ? "s" : ""}` : "None",
      sub: s.freeResets?.firstEndsAt ? `first ends ${formatDay(s.freeResets.firstEndsAt)}` : undefined,
    },
    {
      key: "needs", icon: TriangleAlert, label: "Needs you", value: String(need.length),
      sub: need.length ? need.map((n) => `${n.name} ${n.reason}`).join(" · ") : "nothing", tone: need.length ? "error" : undefined,
    },
  ];
}

export function AccountsSummaryStrip({ summary, onNeedsYou, compact: compactProp }: {
  summary: AccountsSummary;
  /** Open the first account that needs the user. */
  onNeedsYou?: (accountId: string) => void;
  /** 2 × 2 (narrow windows and phones). Left out, it follows the strip's own width: under 720 px. */
  compact?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const width = useElementWidth(ref);
  const compact = compactProp ?? (width > 0 && width < 720);
  const cells = summaryCells(summary);
  const first = summary.needsYou[0]?.accountId;
  return (
    <div ref={ref} className={`grid overflow-hidden rounded-xl border border-border bg-surface ${compact ? "grid-cols-2" : "grid-cols-4"}`} data-testid="accounts-summary" data-compact={compact ? "1" : undefined}>
      {cells.map((c, i) => {
        const Icon = c.icon;
        const clickable = c.key === "needs" && first && onNeedsYou;
        const border = [i % (compact ? 2 : 4) ? "border-l border-border/40" : "", compact && i >= 2 ? "border-t border-border/40" : ""].join(" ");
        const body = (
          <>
            <div className={`flex items-center gap-1 text-[10.5px] font-medium uppercase tracking-wide ${c.tone === "ok" ? "text-success" : c.tone === "error" ? "text-error" : "text-text-subtle"}`}>
              <Icon className="size-3" />{c.label}
            </div>
            <div className="mt-1 min-w-0 truncate text-sm font-medium tabular-nums" data-testid={`accounts-summary-${c.key}`}>
              {c.value}
              {c.sub && <small className={`ml-1.5 text-[11px] font-normal text-text-subtle ${compact ? "block ml-0 mt-0.5 truncate" : ""}`}>{c.sub}</small>}
            </div>
          </>
        );
        return clickable
          ? <button key={c.key} type="button" className={`min-w-0 cursor-pointer px-3 py-2 text-left hover:bg-muted/40 ${border}`} onClick={() => onNeedsYou?.(first)}>{body}</button>
          : <div key={c.key} className={`min-w-0 px-3 py-2 ${border}`}>{body}</div>;
      })}
    </div>
  );
}
