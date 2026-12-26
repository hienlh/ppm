/**
 * Codex accounts: the same table as Claude's (summary, toolbar with ⋯, one row per account opening
 * in place), fed by the Codex adapter. Codex keeps its own login per account (`CODEX_HOME`), its own
 * backup file, its own rotation dialog and its reset credits; it has no rename and no priority, so
 * those buttons and the # column do not appear.
 */
import { useEffect, useMemo, useState } from "react";
import { Download, KeyRound, Loader2, RefreshCw, Upload } from "@/lib/icons";
import { codexRows, type CodexUsage } from "@/lib/accounts-view/codex-account-rows";
import { summarizeAccounts } from "@/lib/accounts-view/accounts-summary";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";
import { AccountsPaneMessage } from "./accounts-pane-header";
import { AccountsSummaryStrip } from "./accounts-summary-strip";
import { AccountsToolbar } from "./accounts-toolbar";
import { AccountsTable } from "./accounts-table";
import { CodexAddAccountDialog } from "./codex-add-account-dialog";
import { CodexBackupDialog } from "./codex-backup-dialog";
import { CodexRotationDialog } from "./codex-rotation-dialog";
import { useCodexAccounts, type CodexAccount } from "./use-codex-accounts";
import { CodexSignInAgainDialog } from "./codex-sign-in-again-dialog";
import { CodexResetCreditButton } from "./codex-reset-credit-button";
import { DailyGuardRow } from "./daily-guard-row";
import { AccountUsageCapsDialog } from "./account-usage-caps-dialog";
import { AccountUsageCapsRow, CapReachedChip } from "./account-usage-caps";
import { CodexAccountExtras } from "./account-provider-extras";
import { useRunningChats } from "./use-running-chats";
import type { AccountRowActions } from "./account-row-actions";
import { DAILY_WINDOWS, type CapWindow } from "../../../../shared/account-usage-caps";

/** A Codex account's cap windows: a plan with only a weekly quota has no 5-hour cap to set. */
function codexCapWindows(u: { session?: unknown; weekly?: unknown }): CapWindow[] {
  return u.session == null && u.weekly != null ? ["weekly", ...DAILY_WINDOWS] : ["session", "weekly", ...DAILY_WINDOWS];
}

export function CodexAccountsSection({ focusAccountId, onCount }: {
  focusAccountId?: string | null;
  onCount?: (c: { n: number; of: number }) => void;
}) {
  const [dialog, setDialog] = useState<"add" | "export" | "import" | "rotation" | null>(null);
  const c = useCodexAccounts(() => setDialog(null));
  const { chatsOf } = useRunningChats();
  const [signInAgain, setSignInAgain] = useState<CodexAccount | null>(null);
  const [capsFor, setCapsFor] = useState<{ account: CodexAccount; windows: CapWindow[] } | null>(null);
  const [openId, setOpenId] = useState<string | null>(focusAccountId ?? null);
  useEffect(() => { if (focusAccountId) setOpenId(focusAccountId); }, [focusAccountId]);

  const usages = c.usages as Record<string, CodexUsage>;
  const rows = useMemo(() => codexRows(c.accounts, usages, null), [c.accounts, usages]);
  const summary = useMemo(() => summarizeAccounts(rows), [rows]);
  useEffect(() => { if (!c.loading) onCount?.({ n: summary.usable.n, of: summary.usable.of }); }, [c.loading, summary.usable.n, summary.usable.of, onCount]);

  const account = (row: AccountRow) => c.accounts.find((a) => a.id === row.id);
  const actions: AccountRowActions = {
    toggle: (row) => void c.toggle(row.id, row.on ? "active" : "disabled"),
    togglingId: c.accounts.find((a) => c.toggling.has(a.id))?.id ?? null,
    remove: (row) => void c.remove(row.id),
    editCaps: (row) => { const a = account(row); if (a) setCapsFor({ account: a, windows: codexCapWindows(c.usages[a.id] ?? {}) }); },
    signIn: (row) => { const a = account(row); if (a?.type === "chatgpt") setSignInAgain(a); },
    renderResets: (row) => {
      const a = account(row);
      return a ? <CodexResetCreditButton account={a} usage={c.usages[a.id] ?? {}} onDone={(m) => { c.setMsg(m); void c.load(); }} /> : null;
    },
    renderDailyGuard: (row) => {
      const guard = c.usages[row.id]?.dailyGuard;
      return guard ? <DailyGuardRow guard={guard} onToggle={() => void c.toggleDailyGuard(row.id, guard.enabled)} toggling={c.toggling.has(row.id)} /> : null;
    },
    renderCaps: (row) => {
      const a = account(row);
      if (!a) return null;
      const windows = codexCapWindows(c.usages[a.id] ?? {});
      return <AccountUsageCapsRow caps={a.usageCaps} state={a.capState} windows={windows} onEdit={() => setCapsFor({ account: a, windows })} />;
    },
    renderRowChips: (row) => <CapReachedChip state={account(row)?.capState} />,
    renderExtra: (row) => <CodexAccountExtras usage={c.usages[row.id]} creditHold={account(row)?.creditHold} />,
  };
  const more = [
    { key: "export", label: "Export backup…", icon: Download, onSelect: () => setDialog("export") },
    { key: "import", label: "Import backup…", icon: Upload, onSelect: () => setDialog("import") },
    { key: "read-all", label: "Read all usage now", icon: RefreshCw, onSelect: () => void c.load(), separated: true },
  ];

  return (
    <div className="flex flex-col gap-3" data-testid="codex-accounts">
      {rows.length > 0 && <AccountsSummaryStrip summary={summary} onNeedsYou={setOpenId} />}
      <AccountsToolbar
        strategy={c.strategy}
        onRotation={() => setDialog("rotation")}
        onAdd={() => setDialog("add")}
        addLabel={rows.length ? "Add account" : "Add Codex account"}
        more={more}
        onRefresh={() => void c.load()}
        refreshing={c.loading}
      />
      {/* Errors show here too, so a failure behind a dialog is not lost when the dialog closes. */}
      <AccountsPaneMessage message={c.msg ?? c.err} onDismiss={() => { c.setMsg(null); c.setErr(null); }} />
      {c.loading && rows.length === 0 ? (
        <div className="flex items-center gap-2 py-6 text-xs text-muted-foreground"><Loader2 className="size-4 animate-spin" /> Loading accounts...</div>
      ) : rows.length === 0 ? (
        <div className="flex flex-col items-center gap-2 py-8 text-center" data-testid="accounts-empty">
          <KeyRound className="size-5 text-muted-foreground" />
          <p className="text-sm">No Codex accounts yet</p>
          <p className="max-w-sm text-xs text-muted-foreground">Chats use your default <code>~/.codex</code> sign-in until you add one. Add two or more and PPM rotates between them.</p>
        </div>
      ) : (
        <AccountsTable provider="codex" rows={rows} openId={openId} onOpenChange={setOpenId} actions={actions} chatsOf={chatsOf} />
      )}

      <CodexAddAccountDialog
        open={dialog === "add"}
        onOpenChange={(v) => { if (!v) c.cancelLogin(); setDialog(v ? "add" : null); }}
        label={c.label} onLabelChange={c.setLabel} apiKey={c.apiKey} onApiKeyChange={c.setApiKey}
        adding={c.adding} onAddApiKey={() => void c.addApiKey()}
        deviceWaiting={c.deviceWaiting} onStartDevice={() => void c.startDevice()} device={c.device}
        browser={c.browser} onStartBrowser={() => void c.startBrowser()} loginStarting={c.loginStarting}
        callbackUrl={c.callbackUrl} onCallbackUrlChange={c.setCallbackUrl}
        submittingCallback={c.submittingCallback} onSubmitCallback={() => void c.submitCallback()} error={c.err}
      />
      <CodexBackupDialog
        mode={dialog === "export" ? "export" : dialog === "import" ? "import" : null}
        onOpenChange={(v) => { if (!v) setDialog(null); }}
        password={c.backupPassword} onPasswordChange={c.setBackupPassword}
        ppmPassword={c.ppmPassword} onPpmPasswordChange={(v) => { c.setPpmPassword(v); c.setErr(null); }}
        busy={c.exporting || c.importing} onExport={() => void c.doExport()} onImport={(f) => void c.doImport(f)} error={c.err}
      />
      {capsFor && (
        <AccountUsageCapsDialog
          accountName={capsFor.account.label}
          caps={capsFor.account.usageCaps}
          windows={capsFor.windows}
          onSave={async (caps) => {
            await c.saveCaps(capsFor.account.id, caps);
            setCapsFor(null);
            c.setMsg(`Usage caps saved for ${capsFor.account.label}.`);
          }}
          onCancel={() => setCapsFor(null)}
        />
      )}
      {signInAgain && <CodexSignInAgainDialog account={signInAgain} onClose={() => setSignInAgain(null)} onDone={() => void c.load()} />}
      <CodexRotationDialog open={dialog === "rotation"} onOpenChange={(v) => setDialog(v ? "rotation" : null)} strategy={c.strategy} onChange={(v) => void c.changeStrategy(v)} />
    </div>
  );
}
