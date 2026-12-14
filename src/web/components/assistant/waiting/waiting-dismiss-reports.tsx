import { useState } from "react";
import { toast } from "sonner";
import { dismissOldReports, restoreDismissedReports } from "@/lib/assistant-cards-api";
import { resyncOpenCards } from "@/stores/assistant-open-cards-store";
import { resyncAssistantWaiting } from "@/stores/assistant-waiting-store";
import { TEXT_BUTTON } from "@/lib/control-size";

export function WaitingDismissReports({ project, disabled }: { project: string | null; disabled: boolean }) {
  const [busy, setBusy] = useState(false);
  async function dismiss() {
    setBusy(true);
    const batches: string[] = [];
    let count = 0;
    try {
      // The existing route caps each atomic batch at 500; retain every batch for Undo.
      for (;;) {
        const result = await dismissOldReports({ olderThan: 0, ...(project ? { project } : {}) });
        count += result.count;
        if (result.batch) batches.push(result.batch);
        if (!result.left || !result.count) break;
      }
    } catch (error) { toast.error("Could not dismiss all reports", { description: String(error) }); }
    finally {
      resyncOpenCards(); resyncAssistantWaiting(); setBusy(false);
      if (batches.length) toast.success(`Dismissed ${count} reports`, { action: { label: "Undo", onClick: () => {
        void Promise.all(batches.map(restoreDismissedReports)).then(() => { resyncOpenCards(); resyncAssistantWaiting(); }).catch(error => toast.error("Could not restore reports", { description: String(error) }));
      } } });
    }
  }
  return <button className={`${TEXT_BUTTON} text-text-secondary can-hover:hover:text-text`} disabled={disabled || busy} onClick={() => void dismiss()}>{busy ? "Dismissing…" : "Dismiss all reports"}</button>;
}
