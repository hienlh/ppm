/**
 * Every request and dialog state behind the Claude accounts table: switching, renaming, caps,
 * Daily guard, priority (typed or moved one rank), export, token test, profile, removal, signing in
 * again and reading usage. The table only calls these; nothing here draws anything.
 */
import { useState } from "react";
import { deleteAccount, patchAccount, refreshAccountUsage, type AccountInfo, type AccountUsageEntry, type OAuthProfileData } from "@/lib/api-settings";
import type { AccountRow } from "@/lib/accounts-view/account-row-model";
import { priorityForMove } from "@/lib/accounts-view/account-rank";
import { MAX_PRIORITY, MIN_PRIORITY, priorityOf } from "../../../../shared/account-priority";
import { claudeCapWindows, type CapWindow, type UsageCaps } from "../../../../shared/account-usage-caps";

export type ClaudeDialog = "add" | "export" | "import" | "rotation" | "token-test" | null;

export function useClaudeAccountActions(accounts: AccountInfo[], usages: AccountUsageEntry[], reload: (o?: { refresh?: boolean }) => Promise<void>) {
  const [message, setMessage] = useState<string | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [refreshingId, setRefreshingId] = useState<string | null>(null);
  const [guardTogglingId, setGuardTogglingId] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<{ id: string; display: string } | null>(null);
  const [renameTarget, setRenameTarget] = useState<{ id: string; current: string } | null>(null);
  const [priorityTarget, setPriorityTarget] = useState<{ id: string; name: string; current: number } | null>(null);
  const [capsTarget, setCapsTarget] = useState<{ id: string; name: string; caps?: UsageCaps; windows: CapWindow[] } | null>(null);
  const [profileView, setProfileView] = useState<{ profile: OAuthProfileData; accountId: string } | null>(null);
  const [exportPreselect, setExportPreselect] = useState<string | null>(null);
  const [dialog, setDialog] = useState<ClaudeDialog>(null);
  const [signInAgainFor, setSignInAgainFor] = useState<{ id: string; label: string } | undefined>(undefined);

  const info = (id: string) => accounts.find((a) => a.id === id);
  const entry = (id: string) => usages.find((u) => u.accountId === id);

  /** A PATCH whose failure the user should read; the list reloads either way. */
  async function patchAndSay(id: string, body: Parameters<typeof patchAccount>[1], done?: string) {
    try {
      await patchAccount(id, body);
      if (done) setMessage(done);
    } catch (e) {
      setMessage((e as Error).message);
    }
    void reload();
  }

  const toggle = async (row: AccountRow) => {
    // Enabling a parked account makes the server prove its token first (it can take most of a
    // minute and come back with a reason worth reading), hence the pending flag and the message.
    setTogglingId(row.id);
    await patchAndSay(row.id, { status: row.on ? "disabled" : "active" });
    setTogglingId(null);
  };

  const move = (row: AccountRow, direction: "up" | "down") => {
    const all = accounts.map((a) => ({ id: a.id, priority: priorityOf(a) }));
    const next = priorityForMove(all, row.id, direction, { min: MIN_PRIORITY, max: MAX_PRIORITY });
    if (next === null) {
      setMessage(`${row.name} is already ${direction === "up" ? "first" : "last"}.`);
      return;
    }
    void patchAndSay(row.id, { priority: next }, `${row.name} moved ${direction} (priority ${next}).`);
  };

  const refreshUsage = async (row: AccountRow) => {
    setRefreshingId(row.id);
    try { await refreshAccountUsage(row.id); } catch (e) { setMessage((e as Error).message); }
    finally { await reload(); setRefreshingId(null); }
  };

  async function confirmDelete() {
    if (!deleteTarget) return;
    try {
      await deleteAccount(deleteTarget.id);
      setMessage(`Account "${deleteTarget.display}" removed.`);
    } catch (e) {
      setMessage(`Failed to remove: ${(e as Error).message}`);
    }
    setDeleteTarget(null);
    void reload();
  }

  async function saveRename(label: string) {
    if (!renameTarget) return;
    await patchAccount(renameTarget.id, { label }); // throws the server's reason, which the dialog shows
    setRenameTarget(null);
    setMessage(`Account renamed to "${label}".`);
    void reload();
  }

  const handlers = {
    toggle, togglingId, move, refreshUsage, refreshingId,
    rename: (row: AccountRow) => setRenameTarget({ id: row.id, current: row.name }),
    setPriority: (row: AccountRow) => setPriorityTarget({ id: row.id, name: row.name, current: row.priority ?? 0 }),
    editCaps: (row: AccountRow) => setCapsTarget({
      id: row.id, name: row.name, caps: info(row.id)?.usageCaps,
      windows: claudeCapWindows(entry(row.id)?.usage ?? {}, info(row.id)?.usageCaps),
    }),
    toggleDailyGuard: (row: AccountRow) => {
      setGuardTogglingId(row.id);
      void patchAndSay(row.id, { dailyGuardEnabled: !row.dailyGuardEnabled }).finally(() => setGuardTogglingId(null));
    },
    export: (row: AccountRow) => { setExportPreselect(row.id); setDialog("export"); },
    testToken: () => setDialog("token-test"),
    profile: (row: AccountRow) => {
      const p = info(row.id)?.profileData;
      if (p) setProfileView({ profile: p, accountId: row.id });
      else setMessage(`No profile has been read for ${row.name} yet.`);
    },
    remove: (row: AccountRow) => setDeleteTarget({ id: row.id, display: row.name }),
    signIn: (row: AccountRow) => { setSignInAgainFor({ id: row.id, label: row.name }); setDialog("add"); },
  };

  return {
    handlers, guardTogglingId, message, setMessage, dialog, setDialog, signInAgainFor, setSignInAgainFor, exportPreselect, setExportPreselect,
    deleteTarget, setDeleteTarget, confirmDelete, renameTarget, setRenameTarget, saveRename,
    priorityTarget, setPriorityTarget, capsTarget, setCapsTarget, profileView, setProfileView, patchAndSay,
  };
}

export type ClaudeAccountActionsState = ReturnType<typeof useClaudeAccountActions>;
