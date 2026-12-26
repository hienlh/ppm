/**
 * One line on the AI Provider page about the provider's accounts: "Claude accounts: 3 of 7 usable.
 * Next reset Sat 26 Dec 00:15 · 2 need you." with "Open Accounts", which opens that provider's tab.
 * Built from the same rows and summary as the Accounts page, so the two pages say the same thing.
 */
import { useMemo } from "react";
import { ArrowUpRight, KeyRound } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import type { AccountProvider, AccountRow } from "@/lib/accounts-view/account-row-model";
import { claudeRows } from "@/lib/accounts-view/claude-account-rows";
import { codexRows, type CodexUsage } from "@/lib/accounts-view/codex-account-rows";
import { antigravityRows } from "@/lib/accounts-view/antigravity-account-rows";
import { summarizeAccounts } from "@/lib/accounts-view/accounts-summary";
import { formatResetDateTime } from "@/lib/accounts-view/reset-date-time";
import { openSettings } from "../open-settings";
import { requestAccountFocus } from "./account-focus";
import { useAccountsData } from "./use-accounts-data";
import { useCodexAccounts } from "./use-codex-accounts";
import { useAntigravityAccounts } from "./use-antigravity-accounts";

const NAME: Record<AccountProvider, string> = { claude: "Claude", codex: "Codex", antigravity: "Antigravity" };

/** The sentence, from the rows. Exported for tests. */
export function accountsStatusText(provider: AccountProvider, rows: AccountRow[], now = Date.now()): { lead: string; rest: string } {
  if (rows.length === 0) return { lead: `No ${NAME[provider]} accounts.`, rest: provider === "codex" ? "Chats use the default ~/.codex sign-in." : "" };
  const s = summarizeAccounts(rows, now);
  const rest = [
    s.nextReset ? `Next reset ${formatResetDateTime(s.nextReset.at)}` : "",
    s.needsYou.length ? `${s.needsYou.length} need${s.needsYou.length === 1 ? "s" : ""} you` : "",
  ].filter(Boolean).join(" · ");
  return { lead: `${NAME[provider]} accounts: ${s.usable.n} of ${s.usable.of} usable.`, rest };
}

function Callout({ provider, rows, loading, error }: { provider: AccountProvider; rows: AccountRow[]; loading?: boolean; error?: string | null }) {
  // Until the accounts (and their usage) are in, any count would be wrong: "No accounts", or "0 of 3 usable".
  const t = error ? { lead: `Couldn't read ${NAME[provider]} accounts.`, rest: "" }
    : loading ? { lead: `Reading ${NAME[provider]} accounts…`, rest: "" }
    : accountsStatusText(provider, rows);
  const open = () => {
    openSettings("accounts");
    // An empty account id only picks the provider's tab.
    requestAccountFocus({ provider, accountId: "" });
  };
  return (
    <div className="flex items-center gap-2 rounded-md border border-primary/25 bg-primary/5 px-2.5 py-2 text-xs" data-testid="accounts-status-callout" data-provider={provider}>
      <KeyRound className="size-3.5 shrink-0 text-primary" />
      <span className="min-w-0 flex-1"><b className="font-medium">{t.lead}</b>{t.rest && <span className="text-text-secondary"> {t.rest}.</span>}</span>
      <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={open} data-testid="accounts-status-open">Open Accounts<ArrowUpRight className="size-3.5" /></Button>
    </div>
  );
}

function ClaudeCallout() {
  const { accounts, usages, activeAccountId, initialLoading } = useAccountsData();
  const rows = useMemo(() => claudeRows(accounts, usages, activeAccountId), [accounts, usages, activeAccountId]);
  return <Callout provider="claude" rows={rows} loading={initialLoading && accounts.length === 0} />;
}

function CodexCallout() {
  const c = useCodexAccounts(() => {});
  const rows = useMemo(() => codexRows(c.accounts, c.usages as Record<string, CodexUsage>, null), [c.accounts, c.usages]);
  return <Callout provider="codex" rows={rows} loading={c.loading} error={c.err} />;
}

function AntigravityCallout() {
  const g = useAntigravityAccounts();
  const rows = useMemo(() => antigravityRows(g.accounts, g.usages, null), [g.accounts, g.usages]);
  return <Callout provider="antigravity" rows={rows} loading={g.loading} error={g.err} />;
}

/** The callout for a provider tab of the AI Provider page; nothing for a provider without accounts. */
export function AccountsStatusCallout({ provider }: { provider: string }) {
  if (provider === "claude") return <ClaudeCallout />;
  if (provider === "codex") return <CodexCallout />;
  if (provider === "antigravity") return <AntigravityCallout />;
  return null;
}
