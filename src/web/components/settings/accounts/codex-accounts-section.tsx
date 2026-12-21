/**
 * Codex accounts pane.
 *
 * Same shape as the Claude pane — shared header, shared message strip, shared account card,
 * shared usage bar, and every action behind a dialog — because the two sit next to each other
 * as sub-tabs and used to look like two different products.
 */

import { useState } from "react";
import {
  Download,
  KeyRound,
  Loader2,
  Plus,
  Settings,
  Upload,
} from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { AccountCardRow, AccountsPaneHeader, AccountsPaneMessage } from "./accounts-pane-header";
import { AccountCard } from "./account-card";
import type { AccountUsageEntry } from "../../../lib/api-settings";
import { CodexAddAccountDialog } from "./codex-add-account-dialog";
import { CodexBackupDialog } from "./codex-backup-dialog";
import { CodexRotationDialog } from "./codex-rotation-dialog";
import { CodexUsageRows } from "./codex-usage-rows";
import { CODEX_SIGNED_OUT_HINT, useCodexAccounts, type CodexAccount } from "./use-codex-accounts";
import { CodexSignInAgainDialog } from "./codex-sign-in-again-dialog";
import { CodexResetCreditButton } from "./codex-reset-credit-button";
import { codexPlanLabel } from "../../../../shared/codex-plan-label.ts";
import { AccountUsageCapsDialog } from "./account-usage-caps-dialog";
import { DAILY_WINDOWS, type CapWindow } from "../../../../shared/account-usage-caps";

/** A Codex account's cap windows: a plan with only a weekly quota has no 5-hour cap to set. */
function codexCapWindows(u: { session?: unknown; weekly?: unknown }): CapWindow[] {
  return u.session == null && u.weekly != null ? ["weekly", ...DAILY_WINDOWS] : ["session", "weekly", ...DAILY_WINDOWS];
}

/** Codex multi-account management, separate from Claude accounts because codex auth is owned
 *  by the app-server per CODEX_HOME. Added by API key, browser login, or ChatGPT device code. */
export function CodexAccountsSection() {
  const [dialog, setDialog] = useState<"add" | "export" | "import" | "rotation" | null>(null);
  const c = useCodexAccounts(() => setDialog(null));
  /** The signed-out account whose "Sign in again" chip was pressed. */
  const [signInAgain, setSignInAgain] = useState<CodexAccount | null>(null);
  /** The account whose caps are being edited, with the windows it has. */
  const [capsFor, setCapsFor] = useState<{ account: CodexAccount; windows: CapWindow[] } | null>(null);

  return (
    <div className="space-y-4">
      <AccountsPaneHeader
        description={<>Each Codex account keeps its own login (<code>CODEX_HOME</code>). One is picked per chat by the rotation setting.</>}
        onRefresh={() => void c.load()}
        refreshing={c.loading}
        actions={<>
          <Button size="sm" className="cursor-pointer gap-1.5" onClick={() => setDialog("add")}>
            <Plus className="size-4" /> Add account
          </Button>
          <Button size="sm" variant="outline" className="cursor-pointer gap-1.5" onClick={() => setDialog("export")}>
            <Download className="size-4" /> Export
          </Button>
          <Button size="sm" variant="outline" className="cursor-pointer gap-1.5" onClick={() => setDialog("import")}>
            <Upload className="size-4" /> Import
          </Button>
          <Button size="sm" variant="outline" className="cursor-pointer gap-1.5" onClick={() => setDialog("rotation")}>
            <Settings className="size-4" /> Rotation
          </Button>
        </>}
      />

      {/* Errors show here too, so a failure that happened behind a dialog is not lost when
          the dialog closes. */}
      <AccountsPaneMessage message={c.msg ?? c.err} onDismiss={() => { c.setMsg(null); c.setErr(null); }} />

      <section className="space-y-2">
        <div className="flex items-center justify-between">
          <h3 className="text-sm font-medium">Codex Accounts</h3>
          <span className="text-[10px] text-muted-foreground capitalize">{c.strategy.replace("-", " ")}</span>
        </div>

        {c.loading && c.accounts.length === 0 ? (
          <div className="flex items-center gap-2 py-6 text-xs text-muted-foreground">
            <Loader2 className="size-4 animate-spin" /> Loading accounts...
          </div>
        ) : c.accounts.length === 0 ? (
          <div className="flex flex-col items-center gap-2 py-8 text-center">
            <KeyRound className="size-5 text-muted-foreground" />
            <p className="text-sm text-muted-foreground">No Codex accounts yet.</p>
            <p className="text-xs text-muted-foreground">
              Chats use your default <code>~/.codex</code> login until you add one.
            </p>
          </div>
        ) : (
          <AccountCardRow>
            {c.accounts.map((a) => {
              const u = c.usages[a.id] ?? {};
              const entry: AccountUsageEntry = {
                accountId: a.id,
                accountLabel: a.label,
                accountStatus: a.status ?? "active",
                isOAuth: a.type !== "apiKey",
                usage: u as AccountUsageEntry["usage"],
              };
              return (
                <AccountCard
                  key={a.id}
                  entry={entry}
                  isActive={false}
                  layout="wrap"
                  usageSourceName="Codex"
                  planLabel={codexPlanLabel(a.planType)}
                  onToggle={(id, status) => void c.toggle(id, status)}
                  toggling={c.toggling.has(a.id)}
                  onDelete={(id) => void c.remove(id)}
                  reauthHint={a.signedOut ? CODEX_SIGNED_OUT_HINT : undefined}
                  onReauth={a.type === "chatgpt" ? () => setSignInAgain(a) : undefined}
                  bucketRows={<CodexUsageRows usage={u} caps={a.usageCaps} />}
                  usageCaps={a.usageCaps}
                  capState={a.capState}
                  capWindows={codexCapWindows(u)}
                  onEditCaps={() => setCapsFor({ account: a, windows: codexCapWindows(u) })}
                  dailyGuard={u.dailyGuard}
                  onDailyGuardToggle={u.dailyGuard ? () => void c.toggleDailyGuard(a.id, u.dailyGuard!.enabled) : undefined}
                  dailyGuardToggling={c.toggling.has(a.id)}
                  resetCreditAction={<CodexResetCreditButton account={a} usage={u} onDone={(m) => { c.setMsg(m); void c.load(); }} />}
                />
              );
            })}
          </AccountCardRow>
        )}
      </section>

      <CodexAddAccountDialog
        open={dialog === "add"}
        onOpenChange={(v) => { if (!v) c.cancelLogin(); setDialog(v ? "add" : null); }}
        label={c.label}
        onLabelChange={c.setLabel}
        apiKey={c.apiKey}
        onApiKeyChange={c.setApiKey}
        adding={c.adding}
        onAddApiKey={() => void c.addApiKey()}
        deviceWaiting={c.deviceWaiting}
        onStartDevice={() => void c.startDevice()}
        device={c.device}
        browser={c.browser}
        onStartBrowser={() => void c.startBrowser()}
        loginStarting={c.loginStarting}
        callbackUrl={c.callbackUrl}
        onCallbackUrlChange={c.setCallbackUrl}
        submittingCallback={c.submittingCallback}
        onSubmitCallback={() => void c.submitCallback()}
        error={c.err}
      />
      <CodexBackupDialog
        mode={dialog === "export" ? "export" : dialog === "import" ? "import" : null}
        onOpenChange={(v) => { if (!v) setDialog(null); }}
        password={c.backupPassword}
        onPasswordChange={c.setBackupPassword}
        ppmPassword={c.ppmPassword}
        onPpmPasswordChange={(v) => { c.setPpmPassword(v); c.setErr(null); }}
        busy={c.exporting || c.importing}
        onExport={() => void c.doExport()}
        onImport={(f) => void c.doImport(f)}
        error={c.err}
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
      {signInAgain && (
        <CodexSignInAgainDialog account={signInAgain} onClose={() => setSignInAgain(null)} onDone={() => void c.load()} />
      )}
      <CodexRotationDialog
        open={dialog === "rotation"}
        onOpenChange={(v) => setDialog(v ? "rotation" : null)}
        strategy={c.strategy}
        onChange={(v) => void c.changeStrategy(v)}
      />
    </div>
  );
}
