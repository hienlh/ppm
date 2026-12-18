/**
 * Codex accounts pane.
 *
 * Same shape as the Claude pane — shared header, shared message strip, shared account card,
 * shared usage bar, and every action behind a dialog — because the two sit next to each other
 * as sub-tabs and used to look like two different products.
 */

import { useState } from "react";
import {
  CircleHelp,
  Download,
  KeyRound,
  Loader2,
  Plus,
  Settings,
  Trash2,
  Upload,
} from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { AccountCardRow, AccountCardShell, AccountsPaneHeader, AccountsPaneMessage } from "./accounts-pane-header";
import { CodexAddAccountDialog } from "./codex-add-account-dialog";
import { CodexBackupDialog } from "./codex-backup-dialog";
import { CodexRotationDialog } from "./codex-rotation-dialog";
import { CodexUsageRows } from "./codex-usage-rows";
import { CODEX_SIGNED_OUT_HINT, useCodexAccounts, type CodexAccount } from "./use-codex-accounts";
import { CodexSignInAgainDialog } from "./codex-sign-in-again-dialog";
import { CodexResetCreditButton } from "./codex-reset-credit-button";
import { AccountHint } from "./account-hint";
import { codexPlanLabel } from "../../../../shared/codex-plan-label.ts";
import { dailyGuardState } from "../../../../shared/codex-daily-guard.ts";
import { AccountUsageCapsRow, CapReachedChip } from "./account-usage-caps";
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
              return (
                <AccountCardShell
                  key={a.id}
                  dense
                  // Matches the Claude card that also carries a control beside the name.
                  className={`flex flex-col min-w-0${a.signedOut ? " opacity-60" : ""}`}
                  data-testid="account-card"
                  data-account-id={a.id}
                >
                  <div className="flex items-center gap-2">
                    <span className="text-sm font-medium truncate flex-1 min-w-0">{a.label}</span>
                    {a.signedOut && (
                      <AccountHint
                        className="text-[10px] text-error shrink-0 font-medium"
                        hint={CODEX_SIGNED_OUT_HINT}
                        onClick={a.type === "chatgpt" ? () => setSignInAgain(a) : undefined}
                      >
                        Sign in again
                      </AccountHint>
                    )}
                    <span className="text-[10px] uppercase tracking-wide text-text-subtle border border-border rounded px-1 shrink-0">
                      {a.type}
                    </span>
                    <CapReachedChip state={a.capState} />
                    {codexPlanLabel(a.planType) && <span className="text-[10px] text-text-subtle shrink-0">{codexPlanLabel(a.planType)}</span>}
                    {/* Same control the Claude card uses, in the same place, so the two
                        sub-tabs read as one screen rather than two designs. */}
                    <Switch
                      checked={a.status !== "disabled"}
                      onCheckedChange={() => void c.toggle(a.id, a.status ?? "active")}
                      disabled={c.toggling.has(a.id)}
                      aria-label={a.status === "disabled" ? "Enable account" : "Disable account"}
                      className="cursor-pointer shrink-0"
                    />
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <button
                          type="button"
                          onClick={() => void c.remove(a.id)}
                          aria-label="Remove account"
                          className="p-2 rounded cursor-pointer text-text-subtle hover:text-error hover:bg-surface-elevated transition-colors shrink-0"
                        >
                          <Trash2 className="size-4" />
                        </button>
                      </TooltipTrigger>
                      <TooltipContent side="top">Remove account</TooltipContent>
                    </Tooltip>
                  </div>
                  <CodexUsageRows usage={u} caps={a.usageCaps} />
                  {a.creditHold && !a.creditHold.clearedAt && (a.creditHold.until == null || a.creditHold.until * 1000 > Date.now()) && (
                    <p className="text-xs text-error" data-testid="codex-credit-hold">
                      On hold: {a.creditHold.reason.toLowerCase().includes("workspace") ? "workspace credits used up" : "usage limit reached"}{a.creditHold.until ? ` · until ${new Date(a.creditHold.until * 1000).toLocaleString(undefined,{month:"short",day:"numeric",hour:"numeric",minute:"2-digit"})}` : ""}
                    </p>
                  )}
                  <AccountUsageCapsRow
                    caps={a.usageCaps}
                    state={a.capState}
                    windows={codexCapWindows(u)}
                    onEdit={() => setCapsFor({ account: a, windows: codexCapWindows(u) })}
                  />
                  {u.session == null && (() => {
                    const guard = dailyGuardState(u.weekly);
                    return guard ? (
                      <div className={`flex min-h-12 items-center justify-between gap-3 rounded-md border px-2.5 py-1.5 ${
                        a.dailyGuardEnabled && guard.blocked ? "border-error/40 bg-error/5" : "border-border/50 bg-surface/40"
                      }`}>
                        <div className="min-w-0 space-y-0.5">
                          <div className={`flex items-center gap-1.5 text-xs font-medium ${a.dailyGuardEnabled && guard.blocked ? "text-error" : "text-text-secondary"}`}>
                            <span>Daily guard</span>
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <button type="button" aria-label="About Daily guard" className="text-text-subtle hover:text-text-primary cursor-help">
                                  <CircleHelp className="size-3.5" />
                                </button>
                              </TooltipTrigger>
                              <TooltipContent side="top" className="max-w-64 text-xs leading-relaxed">
                                Spreads the weekly quota across five weekdays, adding 20% per weekday. Weekend slots keep the previous cap; unused allowance carries forward. Daily slots start at the reset time and use UTC weekdays. Turn it off any time to use the remaining quota freely.
                              </TooltipContent>
                            </Tooltip>
                          </div>
                          <p className={`text-[10px] tabular-nums ${a.dailyGuardEnabled && guard.blocked ? "text-error" : "text-text-subtle"}`}>
                            {a.dailyGuardEnabled && guard.blocked
                              ? `${Math.round(guard.used * 100)}% used / ${Math.round(guard.cap * 100)}% daily cap. New turns paused.`
                              : `Weekday ${guard.day}/5, ${Math.round(guard.cap * 100)}% daily cap`}
                          </p>
                        </div>
                        <span className="hidden" title={`Weekday ${guard.day}/5: hold weekly usage at or below ${Math.round(guard.cap * 100)}% to last until reset.`}>
                          Daily guard {a.dailyGuardEnabled ? `· Weekday ${guard.day}/5 cap ${Math.round(guard.cap * 100)}%` : ""}
                        </span>
                        <Switch
                          checked={!!a.dailyGuardEnabled}
                          onCheckedChange={() => void c.toggleDailyGuard(a.id, !!a.dailyGuardEnabled)}
                          disabled={c.toggling.has(a.id)}
                          aria-label={a.dailyGuardEnabled ? "Disable Daily guard" : "Enable Daily guard"}
                          className="cursor-pointer shrink-0"
                        />
                      </div>
                    ) : null;
                  })()}
                  {u.session != null && dailyGuardState(u.weekly) && (
                    <div className="flex min-h-12 items-center justify-between gap-3 rounded-md border border-border/50 bg-surface/40 px-2.5 py-1.5">
                      <div className="min-w-0 space-y-0.5">
                        <div className="text-xs font-medium text-text-secondary">Pace the week</div>
                        <p className="text-[10px] text-text-subtle">
                          {a.paceWithSession
                            ? "The Daily guard also holds the week beside this account's 5-hour window."
                            : "This account has a 5-hour window, so the Daily guard does nothing for it. Turn this on to pace the week as well."}
                        </p>
                      </div>
                      <Switch
                        checked={!!a.paceWithSession}
                        onCheckedChange={() => void c.togglePaceWithSession(a.id, !!a.paceWithSession)}
                        disabled={c.toggling.has(a.id)}
                        aria-label={a.paceWithSession ? "Stop pacing the week" : "Pace the week beside the 5-hour window"}
                        className="cursor-pointer shrink-0"
                      />
                    </div>
                  )}
                  {/* Last and pushed down, so the sections of cards side by side line up. */}
                  <div className="mt-auto">
                    <CodexResetCreditButton account={a} usage={u} onDone={(m) => { c.setMsg(m); void c.load(); }} />
                  </div>
                </AccountCardShell>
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
