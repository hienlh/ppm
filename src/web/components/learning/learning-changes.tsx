/**
 * Learning → Changes (ppm/154 phase D5): every change to what PPM learned, newest first, with what
 * stood before and after and an Undo on each lesson's newest change. Also the lessons nobody used
 * for 30 days, offered for archive (shown on the Learned tab). No tokens.
 */
import { useCallback, useEffect, useState } from "react";
import { History } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { toast } from "sonner";
import { archiveLesson, fetchLedger, fetchUnused, undoChange } from "@/lib/learn-api";
import { ledgerDiff, ledgerHeadline, type LedgerEntry } from "../../../shared/learn-ledger";
import { lessonTargetLabel, type LearnItem } from "../../../shared/learn-items";

const LEARN_CHANGED_EVENT = "learn:changed";
const BUTTON = "rounded border border-border px-2 py-0.5 text-xs text-text-secondary hover:bg-panel-2 disabled:opacity-50 max-md:min-h-9 max-md:px-3";

function when(ms: number): string {
  const d = new Date(ms);
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function useReload(load: () => void) {
  useEffect(() => { load(); }, [load]);
  useEffect(() => {
    window.addEventListener(LEARN_CHANGED_EVENT, load);
    window.addEventListener("focus", load);
    return () => {
      window.removeEventListener(LEARN_CHANGED_EVENT, load);
      window.removeEventListener("focus", load);
    };
  }, [load]);
}

export function ChangesList({ project, showProject, phone, onChanged }: { project: string | null; showProject: boolean; phone: boolean; onChanged: () => void }) {
  const [entries, setEntries] = useState<LedgerEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<number | null>(null);
  const load = useCallback(() => {
    fetchLedger(project).then((r) => { setEntries(r.entries); setError(null); })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : "Could not load the changes."));
  }, [project]);
  useReload(load);
  const undo = (id: number) => {
    setBusy(id);
    undoChange(id)
      .then(() => { toast.success("Undone."); load(); onChanged(); })
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : "Could not undo that."))
      .finally(() => setBusy(null));
  };
  if (error) return <p className="p-6 text-center text-xs text-error-ink">{error}</p>;
  if (!entries) return <p className="p-6 text-center text-xs text-text-3">Loading…</p>;
  if (!entries.length) {
    return (
      <div className="flex flex-col items-center gap-2 p-10 text-center text-xs text-text-3">
        <History className="size-8 opacity-50" />
        No changes yet. Each lesson PPM keeps or takes out shows here, with Undo.
      </div>
    );
  }
  return (
    <>
      <p className="border-b border-border-soft px-3 py-1.5 text-[11px] text-text-3">Every change to what PPM learned. Undo works on a lesson's newest change.</p>
      {entries.map((e) => {
        const { before, after } = ledgerDiff(e);
        return (
          <div key={e.id} data-testid="learning-change" data-action={e.action} data-by={e.by} className={cn("flex items-start gap-2 border-b border-border-soft px-3 py-2.5", e.undoneAt && "opacity-60", phone && "py-3")}>
            <span className="min-w-0 flex-1">
              <span className="block text-[13px] text-text-primary">{ledgerHeadline(e)}</span>
              {e.cue && <span className="block text-xs text-text-3">When: {e.cue}</span>}
              {before && <span className="block text-xs text-text-secondary" data-change-before=""><span className="text-error">− </span>{before}</span>}
              {after && <span className="block text-xs text-text-secondary" data-change-after=""><span className="text-success">+ </span>{after}</span>}
              <span className="block text-[11px] text-text-3">
                {when(e.at)}{showProject ? " · " + e.project : ""}{e.undoneAt ? " · undone" : ""}
              </span>
            </span>
            {e.canUndo && (
              <button type="button" className={BUTTON} disabled={busy === e.id} onClick={() => undo(e.id)} data-testid="learning-undo">Undo</button>
            )}
          </div>
        );
      })}
    </>
  );
}

/** Lessons nobody used for 30 days, each with Archive (Undo in Changes). Nothing shows when there are none. */
export function UnusedOffers({ project, showProject, onChanged }: { project: string | null; showProject: boolean; onChanged: () => void }) {
  const [items, setItems] = useState<LearnItem[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const load = useCallback(() => {
    fetchUnused(project).then((r) => setItems(r.items)).catch(() => setItems([]));
  }, [project]);
  useReload(load);
  if (!items.length) return null;
  const archive = (id: string) => {
    setBusy(id);
    archiveLesson(id)
      .then(() => { load(); onChanged(); })
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : "Could not archive it."))
      .finally(() => setBusy(null));
  };
  return (
    <div data-testid="learning-unused">
      <h3 className="px-3 pb-1 pt-3 text-[10.5px] font-semibold uppercase tracking-wider text-text-3">Unused for 30 days · {items.length}</h3>
      {items.map((it) => (
        <div key={it.id} className="flex items-start gap-2 border-b border-border-soft px-3 py-2.5">
          <span className="mt-0.5 shrink-0 rounded-full bg-panel-2 px-1.5 py-0.5 text-[10.5px] text-text-secondary">{lessonTargetLabel(it.target, it.skill)}</span>
          <span className="min-w-0 flex-1">
            <span className="block text-[13px] text-text-primary">{it.lesson}</span>
            <span className="block text-[11px] text-text-3">No run read it in 30 days.{showProject ? " " + it.project : ""}</span>
          </span>
          <button type="button" className={BUTTON} disabled={busy === it.id} onClick={() => archive(it.id)} data-testid="learning-archive">Archive</button>
        </div>
      ))}
    </div>
  );
}
