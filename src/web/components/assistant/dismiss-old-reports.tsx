/**
 * "Dismiss reports older than N days" for "Waiting on you": an icon button that opens a dialog (a
 * bottom sheet below `md`) asking how old, which project (the one filtered to, or all) and which
 * reports, says how many that is — counted by the server with a dry run — and only then dismisses
 * them. Done and failed reports only: the server never touches a card that waits for an answer.
 * The toast after it brings the whole batch back.
 */
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Archive, Loader2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { ICON_CONTROL_SIZE, TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { dismissOldReports, restoreDismissedReports } from "@/lib/assistant-cards-api";
import { resyncOpenCards } from "@/stores/assistant-open-cards-store";
import { dismissCountText } from "@/lib/dismiss-old-reports-text";

export const DISMISS_OLD_LABEL = "Dismiss old reports";
const DEFAULT_DAYS = 3;
type Kind = "done" | "failed";

function Choice({ on, onClick, children }: { on: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button
      type="button"
      aria-pressed={on}
      onClick={onClick}
      className={cn(TEXT_BUTTON, "inline-flex items-center border", on ? "border-primary bg-accent-wash font-medium text-primary" : "border-border text-text-secondary")}
    >
      {children}
    </button>
  );
}

function DismissOldReportsBody({ project, onDone }: { project: string | null; onDone: () => void }) {
  const [daysText, setDaysText] = useState(String(DEFAULT_DAYS));
  const [scope, setScope] = useState<string | null>(project);
  const [kinds, setKinds] = useState<Kind[]>(["done", "failed"]);
  const [count, setCount] = useState<number | null>(null);
  const [left, setLeft] = useState(0);
  const [busy, setBusy] = useState(false);
  const days = Number(daysText);
  const valid = daysText.trim() !== "" && Number.isInteger(days) && days >= 0 && days <= 3650 && kinds.length > 0;

  // Counted by the server, the way it will dismiss them, every time a choice changes.
  useEffect(() => {
    if (!valid) { setCount(null); return; }
    let live = true;
    setCount(null);
    const t = setTimeout(() => {
      dismissOldReports({ olderThan: days, ...(scope ? { project: scope } : {}), kinds, dryRun: true })
        .then((r) => { if (live) { setCount(r.count); setLeft(r.left); } })
        .catch(() => { if (live) setCount(0); });
    }, 200);
    return () => { live = false; clearTimeout(t); };
  }, [valid, days, scope, kinds]);

  const toggle = (k: Kind) => setKinds((ks) => (ks.includes(k) ? ks.filter((x) => x !== k) : [...ks, k]));

  const run = async () => {
    if (!valid || !count) return;
    setBusy(true);
    try {
      const r = await dismissOldReports({ olderThan: days, ...(scope ? { project: scope } : {}), kinds });
      const batch = r.batch;
      toast.success(`Dismissed ${r.count} report${r.count === 1 ? "" : "s"}`, {
        ...(r.left > 0 ? { description: `${r.left} more match: run it again for the rest.` } : {}),
        ...(batch ? {
          action: {
            label: "Undo",
            onClick: () => {
              void restoreDismissedReports(batch)
                .then((b) => { toast.success(`Brought back ${b.count} report${b.count === 1 ? "" : "s"}`); resyncOpenCards(); })
                .catch((e: Error) => toast.error("Could not bring them back", { description: e.message }));
            },
          },
        } : {}),
      });
      resyncOpenCards();
      onDone();
    } catch (e) {
      toast.error("Could not dismiss", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex flex-col gap-3 text-sm" data-dismiss-old-reports="">
      <label className="flex items-center gap-2">
        <span className="text-text-secondary">Older than</span>
        <Input
          type="number"
          inputMode="numeric"
          min={0}
          max={3650}
          aria-label="Older than (days)"
          value={daysText}
          onChange={(e) => setDaysText(e.target.value)}
          className={cn(TEXT_CONTROL_HEIGHT, "w-16 px-2 text-xs tabular-nums")}
          data-dismiss-days=""
        />
        <span className="text-text-secondary">days</span>
      </label>
      <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label="Which projects">
        {project && <Choice on={scope === project} onClick={() => setScope(project)}>{project}</Choice>}
        <Choice on={scope === null} onClick={() => setScope(null)}>All projects</Choice>
      </div>
      <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label="Which reports">
        <Choice on={kinds.includes("done")} onClick={() => toggle("done")}>Done</Choice>
        <Choice on={kinds.includes("failed")} onClick={() => toggle("failed")}>Failed</Choice>
      </div>
      <p className="text-xs text-text-secondary">
        Decisions, approvals and questions always stay. You can bring dismissed reports back with Undo or with Restore on each card.
      </p>
      <p className="font-medium text-text" role="status" data-dismiss-count={count ?? ""}>
        {valid ? dismissCountText(count, days, scope) : "Choose a number of days and at least one kind of report."}
        {left > 0 && <span className="block text-xs font-normal text-text-secondary">At most 500 at a time; {left} more will be left for another run.</span>}
      </p>
      <div className="flex justify-end gap-2 pt-1">
        <Button type="button" variant="ghost" className={TEXT_BUTTON} onClick={onDone}>Cancel</Button>
        <Button type="button" variant="destructive" className={TEXT_BUTTON} disabled={!valid || !count || busy} onClick={() => void run()} data-dismiss-confirm="">
          {busy && <Loader2 className="size-3.5 animate-spin" />}
          {count ? `Dismiss ${count} report${count === 1 ? "" : "s"}` : "Dismiss"}
        </Button>
      </div>
    </div>
  );
}

/** The button and its dialog. `project` is the project the list is filtered to, if any. */
export function DismissOldReportsButton({ project, className }: { project: string | null; className?: string }) {
  const [open, setOpen] = useState(false);
  const isMobile = useIsMobile();
  const close = () => setOpen(false);
  const title = DISMISS_OLD_LABEL;
  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        aria-label={`${DISMISS_OLD_LABEL}…`}
        title={`${DISMISS_OLD_LABEL}…`}
        className={cn(ICON_CONTROL_SIZE, "inline-flex shrink-0 items-center justify-center rounded-full [&_svg]:size-3.5", className)}
        data-dismiss-old-open=""
      >
        <Archive />
      </button>
      {isMobile ? (
        <BottomSheet open={open} onClose={close} className="max-h-[85vh] p-4">
          <h2 className="mb-3 text-base font-semibold text-text">{title}</h2>
          {open && <DismissOldReportsBody project={project} onDone={close} />}
        </BottomSheet>
      ) : (
        <Dialog open={open} onOpenChange={(next) => { if (!next) close(); }}>
          <DialogContent className="sm:max-w-md">
            <DialogHeader>
              <DialogTitle>{title}</DialogTitle>
              <DialogDescription>Done and failed reports you have read and no longer need.</DialogDescription>
            </DialogHeader>
            {open && <DismissOldReportsBody project={project} onDone={close} />}
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
