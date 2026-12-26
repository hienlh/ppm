/**
 * One account as one table row: rank, name with its state, each quota window with its exact refill
 * time, free resets, running chats, the on/off switch and the button that opens the row. An account
 * that cannot be read (signed out, usage unreadable) says so across the window columns, with the
 * button that fixes it.
 */
import { ChevronUp, CircleHelp, LogIn, MoreHorizontal, RefreshCw, TriangleAlert } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { TEXT_BUTTON, ICON_CONTROL_SIZE } from "@/lib/control-size";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";
import { AccountWindowCell } from "./account-window-cell";
import { AccountStatePill, FreeResetsCell, FreeResetsChip } from "./account-row-chips";
import { AccountChatsChip } from "./account-chats-chip";
import type { AccountRowActions } from "./account-row-actions";
import type { TableLayout } from "./accounts-table-layout";
import type { RunningChat } from "./use-running-chats";

const stop = (e: React.SyntheticEvent) => e.stopPropagation();

function ProblemCell({ row, actions, span }: { row: AccountRow; actions: AccountRowActions; span: number }) {
  const relogin = row.state === "relogin";
  const Icon = relogin ? LogIn : CircleHelp;
  const title = relogin ? "Sign-in refused" : "Usage unreadable";
  const detail = relogin ? "Chats skip this account until you sign in again" : row.usageError ?? "No reading yet";
  return (
    <div className="flex min-w-0 items-center gap-2 text-xs text-text-secondary" style={{ gridColumn: `span ${span}` }} data-testid="account-problem">
      <Icon className={`size-3.5 shrink-0 ${relogin ? "text-error" : "text-warning"}`} />
      <span className="flex min-w-0 flex-col"><span className="truncate">{title}</span><span className="truncate text-[11px] text-text-subtle">{detail}</span></span>
      <span className="flex-1" />
      {relogin && actions.signIn && row.capabilities.signIn && (
        <Button size="sm" variant="destructive" className={TEXT_BUTTON} onClick={(e) => { stop(e); actions.signIn?.(row); }}><LogIn className="size-3.5" />Sign in again</Button>
      )}
      {!relogin && actions.refreshUsage && row.capabilities.refreshOne && (
        <Button size="sm" variant="outline" className={TEXT_BUTTON} disabled={actions.refreshingId === row.id} onClick={(e) => { stop(e); actions.refreshUsage?.(row); }}>
          <RefreshCw className={`size-3.5 ${actions.refreshingId === row.id ? "animate-spin" : ""}`} />Read again
        </Button>
      )}
    </div>
  );
}

export function AccountTableRow({ row, layout, open, onToggleOpen, actions, chats, flash }: {
  row: AccountRow;
  layout: TableLayout;
  open: boolean;
  onToggleOpen: () => void;
  actions: AccountRowActions;
  chats: RunningChat[];
  flash?: boolean;
}) {
  const win = (key: string) => row.windows.find((w) => w.key === key);
  const problem = row.state === "relogin" || (row.state === "unknown" && row.windows.every((w) => w.usedPct == null));
  const windowCols = layout.columns.filter((c) => c === "5h" || c === "week" || c === "fable");
  const dim = !row.on;
  return (
    <div
      className={[
        "grid min-h-[50px] cursor-pointer items-center gap-x-2.5 border-t border-border/40 pl-3 pr-2.5 transition-colors duration-500",
        open ? "bg-primary/5 shadow-[inset_2px_0_0_var(--color-primary)]" : "can-hover:hover:bg-muted/40",
        flash ? "bg-primary/10" : "",
      ].join(" ")}
      style={{ gridTemplateColumns: layout.template }}
      onClick={onToggleOpen}
      data-testid="account-row"
      data-account-id={row.id}
      data-state={row.state}
    >
      {layout.columns.includes("rank") && <span className="text-center font-mono text-xs text-text-subtle" data-testid="account-rank">{row.rank ?? ""}</span>}
      {/* The name keeps its line (with its state); every other chip goes on the second line, before plan · email,
          so a narrow window never squeezes the name away or pushes a chip over the next column. */}
      <div className="min-w-0 overflow-hidden py-1.5">
        <div className={`flex min-w-0 items-center gap-1.5 text-[13px] font-medium ${dim ? "text-text-subtle" : ""}`}>
          <span className="min-w-[3rem] truncate" data-testid="account-name">{row.name}</span>
          <AccountStatePill row={row} />
        </div>
        <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[11px] text-text-subtle">
          {actions.renderRowChips?.(row)}
          {row.usageError && !problem && (
            <span title={row.usageError} aria-label={row.usageError} data-testid="account-read-failed"><TriangleAlert className="size-3.5 shrink-0 text-warning" /></span>
          )}
          {layout.chatsAsChip && <span onClick={stop} className="shrink-0"><AccountChatsChip row={row} chats={chats} asPill /></span>}
          {layout.resetsAsChip && <FreeResetsChip row={row} />}
          <span className="min-w-0 truncate">{[row.plan, row.email].filter(Boolean).join(" · ") || "\u00a0"}</span>
        </div>
      </div>
      {problem
        ? <ProblemCell row={row} actions={actions} span={windowCols.length} />
        : windowCols.map((k) => <AccountWindowCell key={k} window={win(k)} row={row} testId={`account-window-${k}`} />)}
      {layout.columns.includes("resets") && <FreeResetsCell row={row} />}
      {layout.columns.includes("chats") && <span onClick={stop}><AccountChatsChip row={row} chats={chats} /></span>}
      <span onClick={stop} className="flex items-center" title={row.switchLocked}>
        <Switch
          checked={row.on}
          disabled={actions.togglingId === row.id || !!row.switchLocked}
          onCheckedChange={() => actions.toggle(row)}
          aria-label={row.on ? `Switch ${row.name} off` : `Switch ${row.name} on`}
          className="cursor-pointer"
          data-testid="account-switch"
        />
      </span>
      <button
        type="button"
        className={`${ICON_CONTROL_SIZE} inline-flex cursor-pointer items-center justify-center rounded-md text-text-subtle hover:bg-muted hover:text-text-primary`}
        aria-expanded={open}
        aria-label={open ? `Close ${row.name}` : `Open ${row.name}`}
        onClick={(e) => { stop(e); onToggleOpen(); }}
        data-testid="account-open"
      >
        {open ? <ChevronUp className="size-3.5" /> : <MoreHorizontal className="size-3.5" />}
      </button>
    </div>
  );
}
