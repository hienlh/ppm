/**
 * Claude accounts: one table row per account, a four-cell summary above it, rotation and Add account
 * in the toolbar, and the rare jobs (export, import, token test, read every account's usage) in ⋯.
 * A row opens in place for its details and rare actions. Requests and dialogs live in
 * `useClaudeAccountActions` / `ClaudeAccountsDialogs`; the drawing is shared with the other providers.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import { Download, FlaskConical, KeyRound, Loader2, RefreshCw, Upload } from "@/lib/icons";
import { getAccountSettings } from "@/lib/api-settings";
import { claudeRows } from "@/lib/accounts-view/claude-account-rows";
import { byPriority } from "@/lib/accounts-view/account-rank";
import { summarizeAccounts } from "@/lib/accounts-view/accounts-summary";
import { AccountsPaneMessage } from "./accounts-pane-header";
import { AccountsSummaryStrip } from "./accounts-summary-strip";
import { AccountsToolbar } from "./accounts-toolbar";
import { AccountsTable } from "./accounts-table";
import { ClaudeLimitResetsButton } from "./claude-limit-resets-button";
import { ClaudeAccountExtras } from "./account-provider-extras";
import { AccountUsageCapsRow, CapReachedChip } from "./account-usage-caps";
import { claudeCapWindows } from "../../../../shared/account-usage-caps";
import { DailyGuardRow } from "./daily-guard-row";
import { useAccountsData } from "./use-accounts-data";
import { useRunningChats } from "./use-running-chats";
import { useClaudeAccountActions } from "./use-claude-account-actions";
import { ClaudeAccountsDialogs } from "./claude-accounts-dialogs";
import type { AccountRowActions } from "./account-row-actions";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";

export function ClaudeAccountsSection({ focusAccountId, onCount }: {
  focusAccountId?: string | null;
  /** Tells the tab bar how many accounts can take a chat now, of how many. */
  onCount?: (c: { n: number; of: number }) => void;
}) {
  const { usages, accounts, activeAccountId, initialLoading, refreshing, flashIds, reload } = useAccountsData();
  const { chatsOf } = useRunningChats();
  const ui = useClaudeAccountActions(accounts, usages, reload);
  const [openId, setOpenId] = useState<string | null>(focusAccountId ?? null);
  const [strategy, setStrategy] = useState<string | null>(null);

  const loadStrategy = useCallback(() => { getAccountSettings().then((s) => setStrategy(s.strategy)).catch(() => {}); }, []);
  useEffect(loadStrategy, [loadStrategy]);
  useEffect(() => { if (focusAccountId) setOpenId(focusAccountId); }, [focusAccountId]);

  // In the order chats try them (#1 first); equal priority keeps the server's order.
  const rows = useMemo(() => byPriority(claudeRows(accounts, usages, activeAccountId)), [accounts, usages, activeAccountId]);
  const summary = useMemo(() => summarizeAccounts(rows), [rows]);
  useEffect(() => { if (!initialLoading) onCount?.({ n: summary.usable.n, of: summary.usable.of }); }, [initialLoading, summary.usable.n, summary.usable.of, onCount]);
  const entryOf = (row: AccountRow) => usages.find((u) => u.accountId === row.id);
  const infoOf = (row: AccountRow) => accounts.find((a) => a.id === row.id);

  const actions: AccountRowActions = {
    ...ui.handlers,
    renderResets: (row) => {
      const e = entryOf(row);
      // A reading from a message's headers (a 1-year token) cannot list free resets: say nothing rather than "0".
      if (!e || e.usage.source === "rateLimitHeaders") return null;
      return <ClaudeLimitResetsButton account={{ id: row.id, label: row.name }} resets={e.usage.limitResets} onDone={(m) => { ui.setMessage(m); void reload(); }} />;
    },
    renderDailyGuard: (row) => {
      const guard = entryOf(row)?.usage.dailyGuard;
      return guard ? <DailyGuardRow guard={guard} onToggle={() => ui.handlers.toggleDailyGuard(row)} toggling={ui.guardTogglingId === row.id} /> : null;
    },
    renderCaps: (row) => {
      const info = infoOf(row);
      return <AccountUsageCapsRow caps={info?.usageCaps} state={info?.capState} windows={claudeCapWindows(entryOf(row)?.usage ?? {}, info?.usageCaps)} onEdit={() => ui.handlers.editCaps(row)} />;
    },
    renderRowChips: (row) => <CapReachedChip state={infoOf(row)?.capState} />,
    renderExtra: (row) => <ClaudeAccountExtras entry={entryOf(row)} info={infoOf(row)} />,
  };

  const readAll = () => void reload({ refresh: true });
  const more = [
    { key: "export", label: "Export accounts…", icon: Download, onSelect: () => { ui.setExportPreselect(null); ui.setDialog("export"); } },
    { key: "import", label: "Import backup…", icon: Upload, onSelect: () => ui.setDialog("import") },
    { key: "token-test", label: "Token test…", icon: FlaskConical, hint: `${accounts.length} token${accounts.length === 1 ? "" : "s"}`, onSelect: () => ui.setDialog("token-test") },
    { key: "read-all", label: "Read all usage now", icon: RefreshCw, onSelect: readAll, separated: true },
  ];

  return (
    <div className="flex flex-col gap-3" data-testid="claude-accounts">
      <AccountsSummaryStrip summary={summary} onNeedsYou={setOpenId} />
      <AccountsToolbar
        strategy={strategy}
        onRotation={() => ui.setDialog("rotation")}
        onAdd={() => { ui.setSignInAgainFor(undefined); ui.setDialog("add"); }}
        more={more}
        readAt={rows.map((r) => r.usageReadAt).filter(Boolean).sort().pop()}
        onRefresh={readAll}
        refreshing={refreshing}
      />
      <AccountsPaneMessage message={ui.message} onDismiss={() => ui.setMessage(null)} />
      {initialLoading && rows.length === 0 ? (
        <div className="flex items-center gap-2 py-6 text-xs text-muted-foreground"><Loader2 className="size-4 animate-spin" /> Loading accounts...</div>
      ) : rows.length === 0 ? (
        <div className="flex flex-col items-center gap-2 py-8 text-center" data-testid="accounts-empty">
          <KeyRound className="size-5 text-muted-foreground" />
          <p className="text-sm">No Claude accounts yet</p>
          <p className="max-w-sm text-xs text-muted-foreground">Add one to start chatting. Add two or more and PPM rotates between them to avoid hitting a limit.</p>
        </div>
      ) : (
        <AccountsTable provider="claude" rows={rows} openId={openId} onOpenChange={setOpenId} actions={actions} chatsOf={chatsOf} flashIds={flashIds} />
      )}
      <ClaudeAccountsDialogs ui={ui} accounts={accounts} reload={() => void reload()} onRotationClosed={loadStrategy} />
    </div>
  );
}
