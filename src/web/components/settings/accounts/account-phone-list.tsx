/**
 * Accounts on a phone (the table narrower than 560 px): each account in two lines (rank, name, state
 * and chips; then the 5-hour and weekly bars with their refill day and time), and a tap opens the
 * same details as the desktop row in a bottom sheet.
 */
import { useRef } from "react";
import { ChevronRight, CircleHelp, LogIn } from "@/lib/icons";
import { Switch } from "@/components/ui/switch";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import type { AccountProvider, AccountRow, UsageWindow } from "@/lib/accounts-view/account-row-model";
import { formatResetDayTime } from "@/lib/accounts-view/reset-date-time";
import { AccountStatePill, FreeResetsChip } from "./account-row-chips";
import { AccountChatsChip } from "./account-chats-chip";
import { AccountDetailBody } from "./account-detail-body";
import { UsageMeter, UsagePct } from "./account-window-cell";
import type { AccountRowActions } from "./account-row-actions";
import type { RunningChat } from "./use-running-chats";

function MiniWindow({ w, dim }: { w: UsageWindow; dim: boolean }) {
  const short = w.key === "5h" ? "5h" : "Wk";
  if (w.usedPct === 0 && !w.resetsAt) {
    return <div className="grid grid-cols-[18px_minmax(0,1fr)] items-center gap-x-1.5 text-[11px] text-text-subtle"><span>{short}</span><span>Not used yet</span></div>;
  }
  return (
    <div className="grid grid-cols-[18px_minmax(0,1fr)_30px_56px] items-center gap-x-1.5 text-[11px] text-text-subtle">
      <span>{short}</span>
      <UsageMeter pct={w.usedPct} dim={dim} />
      <UsagePct pct={w.usedPct} dim={dim} />
      <span className="truncate text-right tabular-nums">{formatResetDayTime(w.resetsAt) ?? "—"}</span>
    </div>
  );
}

function PhoneRow({ row, chats, onOpen }: { row: AccountRow; chats: RunningChat[]; onOpen: () => void }) {
  const lead = row.windows.filter((w) => w.key === "5h" || w.key === "week");
  const problem = row.state === "relogin" || (row.state === "unknown" && row.windows.every((w) => w.usedPct == null));
  return (
    // A real button covers the row (the whole row is the tap target, and it is what Esc gives focus back to); the
    // chats chip is a button of its own, so it sits above that one instead of inside it.
    <div className="relative flex w-full flex-col gap-1.5 border-b border-border/40 px-0.5 py-2 text-left"
      data-testid="account-phone-row" data-account-id={row.id} data-state={row.state}>
      <button type="button" onClick={onOpen} aria-label={`Open ${row.name}`} data-testid="account-open"
        className="absolute inset-0 z-0 cursor-pointer rounded-sm focus-visible:outline-2 focus-visible:outline-primary" />
      <span className={`pointer-events-none relative flex min-w-0 items-center gap-1.5 text-[13.5px] font-medium ${row.on ? "" : "text-text-subtle"}`}>
        {row.rank !== undefined && <span className="w-[18px] shrink-0 text-center font-mono text-xs text-text-subtle">{row.rank}</span>}
        <span className="truncate">{row.name}</span>
        <AccountStatePill row={row} short />
        <span className="pointer-events-auto relative z-10"><AccountChatsChip row={row} chats={chats} asPill /></span>
        <span className="flex-1" />
        <FreeResetsChip row={row} />
        <ChevronRight className="size-3.5 shrink-0 text-text-subtle" />
      </span>
      {problem ? (
        <span className={`pointer-events-none relative flex items-center gap-1.5 text-xs text-text-secondary ${row.rank !== undefined ? "pl-6" : ""}`}>
          {row.state === "relogin" ? <LogIn className="size-3 text-error" /> : <CircleHelp className="size-3 text-warning" />}
          <span className="truncate">{row.state === "relogin" ? "Sign-in refused · tap to sign in" : row.usageError ?? "Usage unreadable"}</span>
        </span>
      ) : (
        <span className={`pointer-events-none relative grid grid-cols-2 gap-3.5 ${row.rank !== undefined ? "pl-6" : ""}`}>
          {lead.map((w) => <MiniWindow key={w.key} w={w} dim={!row.on} />)}
        </span>
      )}
    </div>
  );
}

export function AccountPhoneList({ provider, rows, openId, onOpenChange, actions, chatsOf }: {
  provider: AccountProvider;
  rows: AccountRow[];
  openId: string | null;
  onOpenChange: (id: string | null) => void;
  actions: AccountRowActions;
  chatsOf: (provider: AccountProvider, accountId: string) => RunningChat[];
}) {
  const open = rows.find((r) => r.id === openId) ?? null;
  const listRef = useRef<HTMLDivElement>(null);
  // Closing (backdrop, swipe) gives focus back to the row it came from.
  const close = () => {
    const id = openId;
    onOpenChange(null);
    if (id) requestAnimationFrame(() => listRef.current?.querySelector<HTMLElement>(`[data-account-id="${CSS.escape(id)}"] [data-testid="account-open"]`)?.focus());
  };
  return (
    <div data-testid="accounts-phone-list" ref={listRef}>
      <div className="flex flex-col border-t border-border/40">
        {rows.map((row) => <PhoneRow key={row.id} row={row} chats={chatsOf(provider, row.id)} onOpen={() => onOpenChange(row.id)} />)}
      </div>
      <BottomSheet open={!!open} onClose={close}>
        {open && (
          <div className="flex max-h-[80dvh] flex-col" data-testid="account-sheet" role="dialog" aria-modal="true" aria-label={open.name}>
            <div className="flex items-center gap-2 border-b border-border/40 px-4 pb-2.5">
              {open.rank !== undefined && <span className="font-mono text-xs text-text-subtle">{open.rank}</span>}
              <div className="min-w-0 flex-1">
                <div className="truncate text-[13px] font-semibold">{open.name}</div>
                <div className="truncate text-[11px] text-text-subtle">{[open.plan, open.email].filter(Boolean).join(" · ")}</div>
              </div>
              <AccountStatePill row={open} />
              <Switch checked={open.on} disabled={actions.togglingId === open.id || !!open.switchLocked} onCheckedChange={() => actions.toggle(open)}
                aria-label={open.on ? `Switch ${open.name} off` : `Switch ${open.name} on`} className="cursor-pointer" />
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3">
              <AccountDetailBody row={open} actions={actions} />
            </div>
          </div>
        )}
      </BottomSheet>
    </div>
  );
}
