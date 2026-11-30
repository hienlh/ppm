/**
 * "Spec history" of a project's manager chat: whether it manages the project's specs for the user
 * (allowed once, on a card in the manager chat; revoked here), and every Spec mode action it took
 * with its reason, newest first. An approval it gave can be taken back while nothing after it was
 * approved: the document then waits for the user again. Re-reads on
 * `assistant:manager_spec_actions_changed`.
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { Loader2, Undo2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { getManagerSpecActions, revokeManagerSpecs, undoManagerSpecAction } from "@/lib/assistant-settings-client";
import { MANAGER_SPEC_ACTIONS_CHANGED_EVENT, type ManagerActionRecord } from "../../../../shared/manager-approvals";
import { AssistantSettingsDialog, DIALOG_BUTTON, DialogActions } from "./assistant-settings-dialog";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

const when = (at: number) => new Date(at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });

/** Whether the user can take this row back from here. */
export const canUndoManagerAction = (a: ManagerActionRecord): boolean =>
  a.action === "approve" && a.undoneAt === null && !!a.phase && a.phase !== "drawing";

export function ManagerSpecHistoryDialog({ projectName, onClose }: { projectName: string; onClose: () => void }) {
  const [data, setData] = useState<{ approves: boolean; actions: ManagerActionRecord[] } | null>(null);
  const [busy, setBusy] = useState<number | "revoke" | null>(null);

  const load = useCallback(() => {
    getManagerSpecActions(projectName)
      .then(setData)
      .catch((e) => toast.error("Could not load the spec history", { description: errorText(e) }));
  }, [projectName]);

  useEffect(() => {
    load();
    const onChanged = (e: Event) => {
      const detail = (e as CustomEvent<{ projectName?: string }>).detail;
      if (!detail?.projectName || detail.projectName === projectName) load();
    };
    window.addEventListener(MANAGER_SPEC_ACTIONS_CHANGED_EVENT, onChanged);
    return () => window.removeEventListener(MANAGER_SPEC_ACTIONS_CHANGED_EVENT, onChanged);
  }, [load, projectName]);

  const undo = async (a: ManagerActionRecord) => {
    setBusy(a.id);
    try {
      const r = await undoManagerSpecAction(projectName, a.id);
      toast.success("Approval taken back", { description: r.message });
      load();
    } catch (e) {
      toast.error("Could not take it back", { description: errorText(e) });
    } finally {
      setBusy(null);
    }
  };

  const revoke = async () => {
    setBusy("revoke");
    try {
      await revokeManagerSpecs(projectName);
      toast.success("Revoked", { description: "The manager chat asks you again before its next spec action." });
      load();
    } catch (e) {
      toast.error("Could not revoke", { description: errorText(e) });
    } finally {
      setBusy(null);
    }
  };

  return (
    <AssistantSettingsDialog open wide title={`Spec history — ${projectName}`}
      description="What the manager chat did in Spec mode for you, with its reasons." onClose={onClose}>
      <div className="space-y-3" data-testid="manager-spec-history">
        {data === null ? (
          <p className="flex items-center gap-2 text-sm text-text-subtle"><Loader2 className="size-3.5 animate-spin" />Loading…</p>
        ) : (
          <>
            <p className="text-sm text-text-secondary" data-manager-approves={data.approves ? "on" : "off"}>
              {data.approves
                ? "The manager chat manages this project's specs for you: it approves, runs and resets like the Spec pane's buttons."
                : "The manager chat does not manage specs now. The first time it tries, it asks you on a card in its chat."}
            </p>
            {data.actions.length === 0 ? (
              <p className="text-sm text-text-subtle">Nothing yet.</p>
            ) : (
              <ul className="max-h-[50vh] divide-y divide-border overflow-y-auto rounded-md border border-border">
                {data.actions.map((a) => (
                  <li key={a.id} className="flex items-start gap-3 px-3 py-2" data-manager-action={a.action}>
                    <div className="min-w-0 flex-1">
                      <p className={`text-sm ${a.undoneAt ? "text-text-subtle line-through" : ""}`}>{a.summary}</p>
                      <p className="text-xs text-text-subtle">
                        {when(a.at)}{a.specSlug ? ` · specs/${a.specSlug}` : ""}{a.undoneAt ? " · taken back" : ""}
                      </p>
                      {a.reason && <p className="mt-0.5 text-xs text-text-secondary">“{a.reason}”</p>}
                    </div>
                    {canUndoManagerAction(a) && (
                      <Button variant="outline" size="sm" className="min-h-11 shrink-0 gap-1 md:min-h-7" disabled={busy !== null}
                        onClick={() => void undo(a)} aria-label={`Take back: ${a.summary}`}>
                        {busy === a.id ? <Loader2 className="size-3.5 animate-spin" /> : <Undo2 className="size-3.5" />}Undo
                      </Button>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </>
        )}
        <DialogActions>
          {data?.approves && (
            <Button type="button" variant="outline" disabled={busy !== null} onClick={() => void revoke()} className={`${DIALOG_BUTTON} text-destructive md:mr-auto`}>
              {busy === "revoke" ? <Loader2 className="size-3.5 animate-spin" /> : "Revoke"}
            </Button>
          )}
          <Button type="button" onClick={onClose} className={DIALOG_BUTTON}>Close</Button>
        </DialogActions>
      </div>
    </AssistantSettingsDialog>
  );
}
