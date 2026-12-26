/**
 * A provider's accounts as one table: a header row, one row per account (one open at a time, its
 * details right under it), and a footer saying how to read it. Columns follow the table's own width
 * (`accounts-table-layout.ts`); below phone width the phone list takes over.
 */
import { useEffect, useRef } from "react";
import { AccountPhoneList } from "./account-phone-list";
import { Info } from "@/lib/icons";
import { useElementWidth } from "@/hooks/use-element-width";
import { useIsMobile } from "@/hooks/use-is-mobile";
import type { AccountProvider, AccountRow } from "@/lib/accounts-view/account-row-model";
import { zoneLabel } from "@/lib/accounts-view/reset-date-time";
import { AccountTableRow } from "./account-table-row";
import { AccountDetailBody } from "./account-detail-body";
import { tableLayout, windowHeader, type ColumnKey, type TableLayout } from "./accounts-table-layout";
import type { AccountRowActions } from "./account-row-actions";
import type { RunningChat } from "./use-running-chats";

const HEADER: Partial<Record<ColumnKey, string>> = { rank: "#", account: "Account", resets: "Free resets", chats: "Chats", on: "On" };

function HeaderRow({ layout, provider }: { layout: TableLayout; provider: AccountProvider }) {
  return (
    <div className="grid min-h-[30px] items-center gap-x-2.5 bg-muted/30 pl-3 pr-2.5" style={{ gridTemplateColumns: layout.template }} aria-hidden>
      {layout.columns.map((c) => (
        <span key={c} className={`text-[10.5px] font-medium uppercase tracking-wide text-text-subtle ${c === "rank" ? "text-center" : ""}`}>
          {c === "5h" || c === "week" || c === "fable" ? windowHeader(provider, c) : HEADER[c] ?? ""}
        </span>
      ))}
    </div>
  );
}

export function AccountsTable({ provider, rows, openId, onOpenChange, actions, chatsOf, flashIds, widthOverride }: {
  provider: AccountProvider;
  rows: AccountRow[];
  openId: string | null;
  onOpenChange: (id: string | null) => void;
  actions: AccountRowActions;
  chatsOf: (provider: AccountProvider, accountId: string) => RunningChat[];
  flashIds?: Set<string>;
  /** Tests only: the width to lay out for, instead of measuring. */
  widthOverride?: number;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const measured = useElementWidth(ref);
  const mobile = useIsMobile();
  // Before the first measurement assume a desktop table, so the first paint does not flash the phone list.
  const width = widthOverride ?? (measured || 1000);
  // The phone list and its bottom sheet are for phones only: a narrow Settings window on a desktop keeps the
  // narrow table, whose rows open in place (a full-screen sheet over a desktop would cover everything).
  const layout = tableLayout(mobile || widthOverride !== undefined ? width : Math.max(width, 560), provider, rows);

  // Esc closes the open row and gives focus back to its button, unless the Esc was for a dialog or
  // menu on top (that one closes alone).
  useEffect(() => {
    if (!openId) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      // The account's own phone sheet is a dialog too, and Esc is meant to close it.
      if (document.querySelector('[role="dialog"]:not([data-testid="account-sheet"]),[role="alertdialog"],[role="menu"]')) return;
      const button = ref.current?.querySelector<HTMLElement>(`[data-account-id="${CSS.escape(openId)}"] [data-testid="account-open"]`);
      onOpenChange(null);
      button?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [openId, onOpenChange]);

  const hasRank = layout.columns.includes("rank");
  return (
    <div ref={ref} className="w-full" data-testid="accounts-table" data-tier={layout.tier} data-provider={provider}>
      {layout.tier === "phone" ? (
        <AccountPhoneList provider={provider} rows={rows} openId={openId} onOpenChange={onOpenChange} actions={actions} chatsOf={chatsOf} />
      ) : (
        <div className="overflow-hidden rounded-xl border border-border bg-surface">
          <HeaderRow layout={layout} provider={provider} />
          {rows.map((row) => (
            <div key={row.id}>
              <AccountTableRow
                row={row}
                layout={layout}
                open={row.id === openId}
                onToggleOpen={() => onOpenChange(row.id === openId ? null : row.id)}
                actions={actions}
                chats={chatsOf(provider, row.id)}
                flash={flashIds?.has(row.id)}
              />
              {row.id === openId && (
                <div className={`border-t border-primary/20 bg-muted/20 py-3 pr-3 ${hasRank ? "pl-11" : "pl-3"}`}>
                  <AccountDetailBody row={row} actions={actions} />
                </div>
              )}
            </div>
          ))}
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border-t border-border/40 px-3 py-2 text-[11.5px] text-text-subtle">
            {hasRank && <span>Chats try #1 first; the rotation decides among equal numbers.</span>}
            <span className="flex-1" />
            <Info className="size-3" />
            <span>Bars show % used. Dates are local time ({zoneLabel()}).{layout.columns.includes("fable") || provider !== "claude" ? "" : " Fable is in the opened row."}</span>
          </div>
        </div>
      )}
    </div>
  );
}
