/**
 * One quota window of one account: a thin bar, the share used, and the exact moment it refills
 * ("Sat 26 Dec 00:15"; the countdown is the tooltip). Used by the table cell, the opened row and the
 * phone row, so every place reads a window the same way.
 */
import { barColor, pctColor } from "./account-usage-format";
import type { AccountRow, UsageWindow } from "@/lib/accounts-view/account-row-model";
import { formatResetDateTime, formatTimeLeft } from "@/lib/accounts-view/reset-date-time";
import { isWindowFull } from "@/lib/accounts-view/account-state";

export function UsageMeter({ pct, cap, dim }: { pct: number | null; cap?: number; dim?: boolean }) {
  if (pct == null) return <div className="h-1 flex-1 rounded-full border border-dashed border-border" aria-label="No reading" />;
  return (
    <div className="relative h-1 flex-1 overflow-hidden rounded-full bg-border" role="meter" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100}>
      {pct > 0 && <div className={`h-full rounded-full ${dim ? "bg-text-subtle" : barColor(pct)}`} style={{ width: `${Math.max(3, Math.min(100, pct))}%` }} />}
      {cap != null && cap < 100 && <span className="absolute top-[-2px] h-2 w-px bg-text-primary/70" style={{ left: `${cap}%` }} aria-label={`cap ${cap}%`} data-testid="usage-cap-tick" />}
    </div>
  );
}

export function UsagePct({ pct, dim }: { pct: number | null; dim?: boolean }) {
  const cls = pct == null || pct === 0 || dim ? "text-text-subtle" : pctColor(pct);
  return <span className={`w-[34px] shrink-0 text-right text-xs tabular-nums ${cls}`}>{pct == null ? "—" : `${pct}%`}</span>;
}

/** The second line under a bar: when it refills, why it is held, or why there is no number. */
export function windowNote(w: UsageWindow, row: AccountRow, now = Date.now()): { text: string; tone: "plain" | "error" } {
  if (!row.on) return { text: "Not in rotation", tone: "plain" };
  if (w.usedPct == null) return { text: "No reading", tone: "plain" };
  const at = formatResetDateTime(w.resetsAt);
  if (isWindowFull(w, now)) {
    // A full 5-hour or weekly window holds the whole account; a full per-model window only stops that model.
    const whole = row.state === "held" && row.holdUntil && (w.key === "5h" || w.key === "week");
    return whole ? { text: `Held until ${formatResetDateTime(row.holdUntil) ?? "—"}`, tone: "error" } : { text: `Full until ${at ?? "—"}`, tone: "error" };
  }
  if (w.usedPct === 0 && !at) return { text: "Starts on first turn", tone: "plain" };
  if (w.resetsAt && Date.parse(w.resetsAt) <= now) return { text: "Refilled; waiting to re-read", tone: "plain" };
  return { text: at ?? "—", tone: "plain" };
}

export function AccountWindowCell({ window: w, row, testId }: { window: UsageWindow | undefined; row: AccountRow; testId?: string }) {
  if (!w) return <span className="text-xs text-text-subtle" data-testid={testId}>—</span>;
  const note = windowNote(w, row);
  const dim = !row.on;
  const left = w.resetsAt ? formatTimeLeft(w.resetsAt) : null;
  return (
    <div className="flex min-w-0 flex-col gap-[5px]" data-testid={testId}>
      <div className="flex items-center gap-2">
        {w.usedPct === 0 && !w.resetsAt && row.on ? <span className="flex-1 text-[11px] text-text-subtle">Not used yet</span> : <UsageMeter pct={w.usedPct} cap={w.capPct} dim={dim} />}
        <UsagePct pct={w.usedPct} dim={dim} />
      </div>
      <span className={`truncate text-[11px] tabular-nums ${note.tone === "error" ? "text-error" : "text-text-subtle"}`} title={left && note.tone === "plain" ? `Resets ${left}` : undefined}>
        {note.text}
      </span>
    </div>
  );
}
