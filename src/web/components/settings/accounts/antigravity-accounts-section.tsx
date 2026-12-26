/**
 * Antigravity accounts: the same table as the other providers, fed by the Antigravity adapter.
 * Each account keeps its own Google OAuth login beside the local IDE sign-in (`~/.gemini`, the
 * `default` account, which can be switched off but not removed or signed in again here). Quota and
 * caps come per model group (Gemini; Claude and GPT); the Gemini group's windows lead the row and
 * every group's caps are in the opened row.
 */
import { useEffect, useMemo, useState } from "react";
import { KeyRound, Loader2, LogIn, RefreshCw } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { antigravityRows } from "@/lib/accounts-view/antigravity-account-rows";
import { summarizeAccounts } from "@/lib/accounts-view/accounts-summary";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";
import { AccountsPaneMessage } from "./accounts-pane-header";
import { AccountsSummaryStrip } from "./accounts-summary-strip";
import { AccountsToolbar } from "./accounts-toolbar";
import { AccountsTable } from "./accounts-table";
import { AccountUsageCapsRow } from "./account-usage-caps";
import { AccountUsageCapsDialog } from "./account-usage-caps-dialog";
import { DailyGuardRow } from "./daily-guard-row";
import { useRunningChats } from "./use-running-chats";
import { useAntigravityAccounts, type AntigravityAccount } from "./use-antigravity-accounts";
import { useAntigravityLogin } from "./use-antigravity-login";
import { AntigravityRotationDialog, AntigravitySignInDialog } from "./antigravity-dialogs";
import type { AccountRowActions } from "./account-row-actions";
import { AGY_GROUPS, AGY_GROUP_LABEL, DAILY_WINDOWS, type AgyGroup, type CapWindow } from "../../../../shared/account-usage-caps";

export type { AntigravityAccount, AntigravityStrategy } from "./use-antigravity-accounts";

/** An Antigravity group's cap windows: no Fable figure exists there. */
const AGY_CAP_WINDOWS: CapWindow[] = ["session", "weekly", ...DAILY_WINDOWS];

export function AntigravityAccountsSection({ focusAccountId, onCount }: {
  focusAccountId?: string | null;
  onCount?: (c: { n: number; of: number }) => void;
}) {
  const g = useAntigravityAccounts();
  const login = useAntigravityLogin(async () => { g.setMsg("Antigravity Google account connected."); await g.load(); });
  const { chatsOf } = useRunningChats();
  const [rotationOpen, setRotationOpen] = useState(false);
  const [capsFor, setCapsFor] = useState<{ account: AntigravityAccount; group: AgyGroup } | null>(null);
  const [openId, setOpenId] = useState<string | null>(focusAccountId ?? null);
  useEffect(() => { if (focusAccountId) setOpenId(focusAccountId); }, [focusAccountId]);

  const rows = useMemo(() => antigravityRows(g.accounts, g.usages, null), [g.accounts, g.usages]);
  const summary = useMemo(() => summarizeAccounts(rows), [rows]);
  useEffect(() => { if (!g.loading) onCount?.({ n: summary.usable.n, of: summary.usable.of }); }, [g.loading, summary.usable.n, summary.usable.of, onCount]);

  const account = (row: AccountRow) => g.accounts.find((a) => a.id === row.id);
  const actions: AccountRowActions = {
    toggle: (row) => { const a = account(row); if (a) void g.toggleStatus(a.id, a.status); },
    togglingId: g.accounts.find((a) => g.toggling.has(a.id))?.id ?? null,
    remove: (row) => (row.id === "default"
      ? g.setMsg("The local ~/.gemini sign-in is Antigravity's own; switch it off here, or sign out in Antigravity.")
      : void g.removeAccount(row.id)),
    signIn: (row) => { const a = account(row); if (a && a.id !== "default") login.openRelogin(a); },
    renderDailyGuard: (row) => {
      const guard = g.usages[row.id]?.dailyGuard;
      return guard ? <DailyGuardRow guard={guard} onToggle={() => void g.toggleDailyGuard(row.id, guard.enabled)} toggling={g.toggling.has(row.id)} /> : null;
    },
    renderExtra: (row) => {
      const a = account(row);
      if (!a) return null;
      return (
        <div className="space-y-2" data-testid="agy-usage-caps">
          {AGY_GROUPS.map((grp) => (
            <div key={grp} className="space-y-1" data-testid={`agy-caps-${grp}`}>
              <div className="text-[11px] font-medium text-text-secondary">{AGY_GROUP_LABEL[grp]}</div>
              <AccountUsageCapsRow caps={a.usageCaps?.groups?.[grp]} state={a.capState?.groups?.[grp]} windows={AGY_CAP_WINDOWS} onEdit={() => setCapsFor({ account: a, group: grp })} />
            </div>
          ))}
          {a.id !== "default" && (
            <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={() => login.openRelogin(a)}><LogIn className="size-3.5" />Sign in again</Button>
          )}
        </div>
      );
    },
  };
  const more = [{ key: "read-all", label: "Read all usage now", icon: RefreshCw, onSelect: () => void g.load() }];

  return (
    <div className="flex flex-col gap-3" data-testid="antigravity-accounts">
      {rows.length > 0 && <AccountsSummaryStrip summary={summary} onNeedsYou={setOpenId} />}
      <AccountsToolbar strategy={g.strategy} onRotation={() => setRotationOpen(true)} onAdd={login.openAdd} more={more} onRefresh={() => void g.load()} refreshing={g.loading} />
      <AccountsPaneMessage message={g.msg ?? g.err} onDismiss={() => { g.setMsg(null); g.setErr(null); }} />
      {g.loading && rows.length === 0 ? (
        <div className="flex items-center gap-2 py-6 text-xs text-muted-foreground"><Loader2 className="size-4 animate-spin" /> Loading accounts...</div>
      ) : rows.length === 0 ? (
        <div className="flex flex-col items-center gap-2 py-8 text-center" data-testid="accounts-empty">
          <KeyRound className="size-5 text-muted-foreground" />
          <p className="text-sm">No Antigravity accounts yet</p>
          <p className="max-w-sm text-xs text-muted-foreground">Add one to sign in with Google, or start Antigravity Desktop to pick up your local account.</p>
        </div>
      ) : (
        <AccountsTable provider="antigravity" rows={rows} openId={openId} onOpenChange={setOpenId} actions={actions} chatsOf={chatsOf} />
      )}

      {capsFor && (
        <AccountUsageCapsDialog
          accountName={`${capsFor.account.label} · ${AGY_GROUP_LABEL[capsFor.group]}`}
          caps={capsFor.account.usageCaps?.groups?.[capsFor.group]}
          windows={AGY_CAP_WINDOWS}
          onSave={async (caps) => {
            await g.saveCaps(capsFor.account.id, capsFor.group, caps);
            setCapsFor(null);
            g.setMsg(`Usage caps saved for ${capsFor.account.label}.`);
          }}
          onCancel={() => setCapsFor(null)}
        />
      )}
      <AntigravitySignInDialog login={login} />
      <AntigravityRotationDialog open={rotationOpen} onOpenChange={setRotationOpen} strategy={g.strategy} onChange={(s) => void g.changeStrategy(s)} />
    </div>
  );
}
