/**
 * Everything about one account that the row has no room for: every limit with its exact refill
 * time, the hold, free resets, caps, Daily guard, priority, the account facts and its rare actions
 * (rename, export, test token, profile, remove), all as buttons with words.
 *
 * Layout-agnostic: it fills whatever holds it (the opened table row on a desktop, the bottom sheet
 * on a phone) and lays itself out by its own width, three columns when wide, two with the account
 * band underneath when narrower, one on a phone.
 */
import { ArrowDown, ArrowUp, Clock, Download, Eye, FlaskConical, Gauge, Pencil, RefreshCw, Trash2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";
import { daysLeft, formatDay, formatResetDateTime, formatTimeLeft } from "@/lib/accounts-view/reset-date-time";
import { formatLastUpdated } from "./account-usage-format";
import { UsageMeter, UsagePct } from "./account-window-cell";
import type { AccountRowActions } from "./account-row-actions";

const LABEL = "text-[10.5px] font-medium uppercase tracking-wide text-text-subtle";
const PROVIDER_NAME = { claude: "Claude", codex: "Codex", antigravity: "Antigravity" } as const;

function Limits({ row }: { row: AccountRow }) {
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="account-detail-limits">
      <h5 className={LABEL}>Limits</h5>
      {row.windows.map((w) => (
        <div key={w.key} className="grid grid-cols-[96px_minmax(0,1fr)_40px] items-center gap-x-2 gap-y-0.5 text-xs" data-testid="account-limit" data-window={w.key}>
          <span className="truncate text-text-secondary">{w.label}</span>
          <UsageMeter pct={w.usedPct} cap={w.capPct} dim={!row.on} />
          <UsagePct pct={w.usedPct} dim={!row.on} />
          <span className="col-start-2 col-end-4 text-[11px] text-text-subtle">
            {w.resetsAt && Date.parse(w.resetsAt) <= Date.now()
              ? "Refilled; waiting to re-read"
              : w.resetsAt ? <>Resets <b className="font-medium text-text-secondary">{formatResetDateTime(w.resetsAt)}</b> · {formatTimeLeft(w.resetsAt)}</> : w.usedPct == null ? "No reading" : "Starts on first turn"}
            {w.capPct != null && ` · cap ${w.capPct}%`}
          </span>
        </div>
      ))}
      {row.windows.length === 0 && row.state === "unknown" && <p className="text-xs text-text-subtle">Usage unknown - fallback under lowest-usage rotation</p>}
      {row.usageError && <p className="text-[11px] leading-snug text-warning" data-testid="usage-read-error">{row.usageError}</p>}
      {row.state === "held" && row.holdUntil && (
        <div className="flex items-start gap-2 rounded-md border border-error/30 bg-error/5 p-2 text-xs" data-testid="account-hold">
          <Clock className="mt-0.5 size-3.5 shrink-0 text-error" />
          <span>On hold until <b className="font-medium">{formatResetDateTime(row.holdUntil)}</b>{row.holdReason ? `: ${row.holdReason}` : ""}. Chats skip this account until then.</span>
        </div>
      )}
    </section>
  );
}

function capsText(row: AccountRow): string {
  const set = row.windows.filter((w) => w.capPct != null).map((w) => `${w.label} ${w.capPct}%`);
  return set.length ? set.join(" · ") : "No caps";
}

function ResetsAndCaps({ row, actions }: { row: AccountRow; actions: AccountRowActions }) {
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="account-detail-resets">
      <h5 className={LABEL}>Free resets &amp; caps</h5>
      {actions.renderResets?.(row)}
      {row.capabilities.caps && actions.renderCaps?.(row)}
      {row.capabilities.caps && !actions.renderCaps && actions.editCaps && (
        <div className="flex items-center gap-2 text-xs">
          <Gauge className="size-3.5 shrink-0 text-text-subtle" />
          <span className="min-w-0 flex-1 truncate">Caps: {capsText(row)}</span>
          <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.editCaps?.(row)}>Edit caps</Button>
        </div>
      )}
      {actions.renderDailyGuard?.(row)}
      {row.capabilities.priority && actions.move && (
        <div className="flex items-center gap-2 text-xs" data-testid="account-priority">
          <span className="min-w-0 flex-1">Priority #{row.rank ?? "—"} <span className="text-text-subtle">· chats try #1 first</span></span>
          <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.move?.(row, "up")} data-testid="account-move-up"><ArrowUp className="size-3.5" />Move up</Button>
          <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.move?.(row, "down")} data-testid="account-move-down"><ArrowDown className="size-3.5" />Move down</Button>
          {actions.setPriority && <Button size="sm" variant="ghost" className={TEXT_BUTTON} onClick={() => actions.setPriority?.(row)}>Set number…</Button>}
        </div>
      )}
      {actions.renderExtra?.(row)}
    </section>
  );
}

function Facts({ row }: { row: AccountRow }) {
  const days = daysLeft(row.signInEndsAt);
  const ends = formatDay(row.signInEndsAt);
  const facts: [string, string][] = [
    ["Email", row.email ?? "—"],
    [row.org ? "Org · plan" : "Plan", [row.org, row.plan].filter(Boolean).join(" · ") || "—"],
    ["Sign-in", days == null ? "—" : days < 0 ? `ended ${ends}` : `${days} day${days === 1 ? "" : "s"} left · ends ${ends}`],
    ["Usage read", row.usageReadAt ? formatLastUpdated(Date.parse(row.usageReadAt)) ?? "—" : "never"],
  ];
  return (
    <dl className="grid grid-cols-2 gap-x-3 gap-y-1.5 text-xs @[560px]:grid-cols-4 @[860px]:grid-cols-2">
      {facts.map(([k, v]) => (
        <div key={k} className="flex min-w-0 flex-col gap-0.5">
          <dt className="text-[11px] text-text-subtle">{k}</dt>
          <dd className={`truncate ${k === "Sign-in" && row.signInWarn ? "text-warning" : ""}`}>{v}</dd>
        </div>
      ))}
      {row.sameAs?.map((other) => <p key={other} className="col-span-full text-[11px] text-text-subtle">Same {PROVIDER_NAME[row.provider]} account as {other}</p>)}
    </dl>
  );
}

function AccountActionsRow({ row, actions }: { row: AccountRow; actions: AccountRowActions }) {
  const c = row.capabilities;
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {c.rename && actions.rename && <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.rename?.(row)}><Pencil className="size-3.5" />Rename</Button>}
      {c.export && actions.export && <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.export?.(row)}><Download className="size-3.5" />Export</Button>}
      {c.tokenTest && actions.testToken && <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.testToken?.(row)}><FlaskConical className="size-3.5" />Test token</Button>}
      {c.profile && actions.profile && <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => actions.profile?.(row)}><Eye className="size-3.5" />Profile</Button>}
      {c.refreshOne && actions.refreshUsage && (
        <Button size="sm" variant="outline" className={TEXT_BUTTON} disabled={actions.refreshingId === row.id} onClick={() => actions.refreshUsage?.(row)}
          title="Read this account now. Scope-limited tokens use a one-token Haiku request." data-testid="account-refresh-usage">
          <RefreshCw className={`size-3.5 ${actions.refreshingId === row.id ? "animate-spin" : ""}`} />{actions.refreshingId === row.id ? "Reading usage..." : "Refresh usage"}
        </Button>
      )}
      <span className="flex-1" />
      {c.remove && <Button size="sm" variant="ghost" className={`${TEXT_BUTTON} text-error hover:text-error`} onClick={() => actions.remove(row)} data-testid="account-remove"><Trash2 className="size-3.5" />Remove</Button>}
    </div>
  );
}

export function AccountDetailBody({ row, actions }: { row: AccountRow; actions: AccountRowActions }) {
  return (
    <div className="@container" data-testid="account-detail" data-account-id={row.id}>
      <div className="grid grid-cols-1 gap-3 @[560px]:grid-cols-2 @[860px]:grid-cols-[1.25fr_1fr_1fr]">
        <Limits row={row} />
        <ResetsAndCaps row={row} actions={actions} />
        <section className="flex min-w-0 flex-col gap-2 border-t border-border/40 pt-2.5 @[560px]:col-span-2 @[860px]:col-span-1 @[860px]:border-t-0 @[860px]:pt-0" data-testid="account-detail-facts">
          <h5 className={LABEL}>Account</h5>
          <Facts row={row} />
          <AccountActionsRow row={row} actions={actions} />
        </section>
      </div>
    </div>
  );
}
