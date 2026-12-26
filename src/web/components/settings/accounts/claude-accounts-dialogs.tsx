/**
 * The dialogs of the Claude accounts pane, driven by `useClaudeAccountActions`: profile, remove,
 * caps, priority, rename, add / sign in again, export, import, rotation and token test.
 */
import type { AccountInfo } from "@/lib/api-settings";
import { patchAccount } from "@/lib/api-settings";
import { AccountProfilePanel } from "./account-profile-panel";
import { AccountDeleteConfirm } from "./account-delete-confirm";
import { AccountRenameDialog } from "./account-rename-dialog";
import { AccountPriorityDialog } from "./account-priority-dialog";
import { AccountUsageCapsDialog } from "./account-usage-caps-dialog";
import { AddAccountDialog } from "./account-add-dialog";
import { ExportAccountsDialog } from "./account-export-dialog";
import { ImportAccountsDialog } from "./account-import-dialog";
import { AccountRotationSettings } from "./account-rotation-settings";
import { AccountTokenTestDialog } from "./account-token-test-dialog";
import type { ClaudeAccountActionsState } from "./use-claude-account-actions";

export function ClaudeAccountsDialogs({ ui, accounts, reload, onRotationClosed }: {
  ui: ClaudeAccountActionsState;
  accounts: AccountInfo[];
  reload: () => void;
  /** The rotation dialog closed: the toolbar re-reads the strategy it names. */
  onRotationClosed: () => void;
}) {
  const done = (msg?: string) => { reload(); if (msg) ui.setMessage(msg); };
  return (
    <>
      {ui.profileView && <AccountProfilePanel profile={ui.profileView.profile} accountId={ui.profileView.accountId} onClose={() => ui.setProfileView(null)} />}
      {ui.deleteTarget && <AccountDeleteConfirm display={ui.deleteTarget.display} onConfirm={() => void ui.confirmDelete()} onCancel={() => ui.setDeleteTarget(null)} />}
      {ui.capsTarget && (
        <AccountUsageCapsDialog
          accountName={ui.capsTarget.name}
          caps={ui.capsTarget.caps}
          windows={ui.capsTarget.windows}
          onSave={async (caps) => {
            const t = ui.capsTarget!;
            await patchAccount(t.id, { usageCaps: caps });
            ui.setCapsTarget(null);
            done(`Usage caps saved for ${t.name}.`);
          }}
          onCancel={() => ui.setCapsTarget(null)}
        />
      )}
      {ui.priorityTarget && (
        <AccountPriorityDialog
          accountName={ui.priorityTarget.name}
          current={ui.priorityTarget.current}
          onSave={async (priority) => {
            const t = ui.priorityTarget!;
            await patchAccount(t.id, { priority });
            ui.setPriorityTarget(null);
            done(`Priority ${priority} saved for ${t.name}.`);
          }}
          onCancel={() => ui.setPriorityTarget(null)}
        />
      )}
      {ui.renameTarget && <AccountRenameDialog current={ui.renameTarget.current} onSave={ui.saveRename} onCancel={() => ui.setRenameTarget(null)} />}
      <AddAccountDialog
        open={ui.dialog === "add"}
        onOpenChange={(v) => { ui.setDialog(v ? "add" : null); if (!v) ui.setSignInAgainFor(undefined); }}
        onSuccess={done}
        signInAgainFor={ui.signInAgainFor}
      />
      <ExportAccountsDialog
        open={ui.dialog === "export"}
        onOpenChange={(v) => { ui.setDialog(v ? "export" : null); if (!v) ui.setExportPreselect(null); }}
        accounts={accounts}
        preselectId={ui.exportPreselect}
        onMessage={ui.setMessage}
      />
      <ImportAccountsDialog open={ui.dialog === "import"} onOpenChange={(v) => ui.setDialog(v ? "import" : null)} onSuccess={done} />
      <AccountRotationSettings open={ui.dialog === "rotation"} onOpenChange={(v) => { ui.setDialog(v ? "rotation" : null); if (!v) onRotationClosed(); }} />
      <AccountTokenTestDialog open={ui.dialog === "token-test"} onOpenChange={(v) => ui.setDialog(v ? "token-test" : null)} accounts={accounts} />
    </>
  );
}
