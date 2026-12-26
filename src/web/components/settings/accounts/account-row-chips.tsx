/**
 * The small labels on an account row: its state pill ("Near limit", "On hold", "Sign in again"…),
 * "Next turn" on the account the next chat runs on, and the free-resets chip that replaces the Free
 * resets column when the table is narrow.
 */
import { CheckCircle2, CircleHelp, Clock, LogIn, PowerOff, Ticket, TriangleAlert } from "@/lib/icons";
import type { AccountRow, AccountState } from "@/lib/accounts-view/account-row-model";
import { daysLeft, formatDay, formatResetDayTime } from "@/lib/accounts-view/reset-date-time";

const PILL = "inline-flex h-[18px] shrink-0 items-center gap-1 rounded-full px-1.5 text-[10.5px] font-medium";
const TONE = {
  ok: "bg-success/10 text-success",
  warn: "bg-warning/10 text-warning",
  error: "bg-error/10 text-error",
  off: "bg-muted text-text-subtle",
  accent: "bg-primary/10 text-primary",
} as const;

const STATE: Record<AccountState, { tone: keyof typeof TONE; icon: typeof Clock; label: string }> = {
  ready: { tone: "ok", icon: CheckCircle2, label: "Ready" },
  near: { tone: "warn", icon: TriangleAlert, label: "Near limit" },
  held: { tone: "error", icon: Clock, label: "On hold" },
  off: { tone: "off", icon: PowerOff, label: "Off" },
  relogin: { tone: "error", icon: LogIn, label: "Sign in again" },
  unknown: { tone: "warn", icon: CircleHelp, label: "Usage unknown" },
};

/** The state pill; a ready account shows "Next turn" instead when it is the next one used, else nothing. */
export function AccountStatePill({ row, short }: { row: AccountRow; short?: boolean }) {
  if (row.state === "ready") {
    return row.isNext ? <span className={`${PILL} ${TONE.accent}`} data-testid="account-next-turn">Next turn</span> : null;
  }
  const s = STATE[row.state];
  const Icon = s.icon;
  const label = short && row.state === "held" && row.holdUntil ? `Until ${formatResetDayTime(row.holdUntil)?.split(" ").pop()}` : s.label;
  return (
    <span className={`${PILL} ${TONE[s.tone]}`} data-testid="account-state" data-state={row.state}>
      <Icon className="size-[11px]" />{label}
    </span>
  );
}

/** Free resets as a chip: "1 · Thu 31 Dec" (yellow within a week), "2 · use now" while the account is held. */
export function FreeResetsChip({ row }: { row: AccountRow }) {
  const first = row.freeResets[0];
  if (!first) return null;
  const total = row.freeResets.reduce((n, f) => n + f.left, 0);
  const now = row.state === "held" && row.freeResets.some((f) => f.usableNow);
  const soon = (daysLeft(first.endsAt) ?? 99) <= 7;
  const tone = now ? TONE.accent : soon ? TONE.warn : TONE.off;
  return (
    <span className={`${PILL} ${tone}`} data-testid="account-resets-chip" title={`${total} free reset${total > 1 ? "s" : ""}`}>
      <Ticket className="size-[11px]" />{total} · {now ? "use now" : formatDay(first.endsAt)?.slice(4) ?? "no end"}
    </span>
  );
}

/** The Free resets column: kind ×n, and until when (or that one can be used now). */
export function FreeResetsCell({ row }: { row: AccountRow }) {
  const first = row.freeResets[0];
  if (!first) return <span className="text-xs text-text-subtle">None</span>;
  const total = row.freeResets.reduce((n, f) => n + f.left, 0);
  const now = row.state === "held" && row.freeResets.some((f) => f.usableNow);
  const soon = (daysLeft(first.endsAt) ?? 99) <= 7;
  return (
    <div className="flex min-w-0 flex-col gap-[5px]" data-testid="account-resets-cell">
      <span className="truncate text-xs font-medium">{first.kind.replace(/ reset$/i, "")} <span className="tabular-nums text-text-subtle">×{total}</span></span>
      <span className={`truncate text-[11px] ${now ? "text-primary" : soon ? "text-warning" : "text-text-subtle"}`}>
        {now ? "Can use now" : first.endsAt ? `until ${formatDay(first.endsAt)}` : "no end date"}
      </span>
    </div>
  );
}
