/**
 * One day of a journal. A project's journal shows its page; All projects shows the cross-project
 * summary, then each project's page of that day with a way into that project's journal. The page
 * of the journal being looked at can be edited as Markdown: the save names the revision it read,
 * so a chat line or the daily summary landing meanwhile is never overwritten unseen — the edit is
 * kept and the user chooses. History lists every change with Undo.
 */
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { ChevronLeft, ChevronRight, ExternalLink, History, Loader2, Pencil, Save, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON, ICON_CONTROL_SIZE } from "@/lib/control-size";
import { useJournalDay } from "@/hooks/use-journal";
import { journalClient, StaleJournalError } from "@/lib/journal/journal-client";
import { changeTime, dayTitle } from "@/lib/journal/journal-format";
import { openJournal } from "@/lib/journal/open-journal";
import { JOURNAL_ALL_PROJECTS, type JournalPageDto } from "../../../shared/journal";
import { JournalPageBody } from "./journal-page-body";
import { JournalHistory } from "./journal-history";

export interface JournalDayViewProps {
  journal: string;
  day: string;
  today: string | null;
  onDay(day: string): void;
  /** Phone: back to the list of days. */
  onBack?(): void;
  /** Reports an unsaved edit, so the list can refuse to switch days under it. */
  onEditing?(editing: boolean): void;
}

const iconBtn = cn("grid place-items-center rounded-md text-text-3 hover:bg-surface-hover hover:text-text disabled:opacity-40", ICON_CONTROL_SIZE);

function shift(day: string, by: number): string {
  const d = new Date(`${day}T12:00:00Z`);
  d.setUTCDate(d.getUTCDate() + by);
  return d.toISOString().slice(0, 10);
}

function updatedLine(page: JournalPageDto | undefined): string | null {
  if (!page?.updatedAt || !page.updatedBy) return null;
  return `Updated ${changeTime(page.updatedAt)} by ${page.updatedBy.label || "someone"}`;
}

export function JournalDayView({ journal, day, today, onDay, onBack, onEditing }: JournalDayViewProps) {
  const { data, loading, error } = useJournalDay(journal, day);
  const all = journal === JOURNAL_ALL_PROJECTS;
  const page = all ? data?.summary : data?.page;
  const [draft, setDraft] = useState<string | null>(null);
  // The revision the draft was started from. The page itself re-reads on every `journal:changed`
  // while the user types, so saving at `page.revision` would silently write over a chat's line.
  const [base, setBase] = useState(0);
  const [stale, setStale] = useState<number | null>(null);
  const [saving, setSaving] = useState(false);
  const [showHistory, setShowHistory] = useState(false);

  // A new day starts out of edit mode.
  useEffect(() => { setDraft(null); setStale(null); }, [journal, day]);
  useEffect(() => { onEditing?.(draft !== null); }, [draft, onEditing]);

  const startEditing = () => { setShowHistory(false); setBase(page?.revision ?? 0); setDraft(page?.body ?? ""); };
  const loadNewer = async () => {
    try {
      const fresh = await journalClient.day(journal, day);
      const p = all ? fresh.summary : fresh.page;
      setBase(p?.revision ?? 0);
      setDraft(p?.body ?? "");
      setStale(null);
    } catch (e) {
      toast.error((e as Error).message);
    }
  };

  const save = async (revision: number) => {
    if (draft === null) return;
    setSaving(true);
    try {
      await journalClient.save(journal, day, draft, revision);
      setDraft(null);
      setStale(null);
    } catch (e) {
      if (e instanceof StaleJournalError) setStale(e.revision ?? (page?.revision ?? 0));
      else toast.error((e as Error).message);
    } finally {
      setSaving(false);
    }
  };

  const canGoNext = !today || day < today;
  const empty = !page?.body.trim() && !(all && data?.pages?.length);

  return (
    <div className="relative flex h-full min-h-0 flex-col" data-journal-day-view={day}>
      <header className="flex shrink-0 items-center gap-1 border-b border-border px-3 py-2 max-md:px-2">
        {onBack && (
          <button type="button" className={iconBtn} aria-label="Back to days" onClick={onBack}><ChevronLeft className="size-4" /></button>
        )}
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-[14px] font-semibold">{dayTitle(day)}</h2>
          <p className="truncate text-[11.5px] text-text-3">
            {all ? "All projects" : journal}
            {updatedLine(page) && ` · ${updatedLine(page)}`}
          </p>
        </div>
        {!onBack && (
          <>
            <button type="button" className={iconBtn} aria-label="Previous day" title="Previous day" disabled={draft !== null} onClick={() => onDay(shift(day, -1))}>
              <ChevronLeft className="size-4" />
            </button>
            <button type="button" className={iconBtn} aria-label="Next day" title="Next day" disabled={draft !== null || !canGoNext} onClick={() => onDay(shift(day, 1))}>
              <ChevronRight className="size-4" />
            </button>
          </>
        )}
        {draft === null ? (
          <>
            <Button variant="ghost" className={TEXT_BUTTON} aria-pressed={showHistory} onClick={() => setShowHistory((v) => !v)} disabled={!page?.revision}>
              <History className="size-3.5" />History
            </Button>
            <Button variant="outline" className={TEXT_BUTTON} onClick={startEditing} disabled={!data}>
              <Pencil className="size-3.5" />{page?.body.trim() ? "Edit" : "Write"}
            </Button>
          </>
        ) : (
          <>
            <Button variant="ghost" className={TEXT_BUTTON} onClick={() => { setDraft(null); setStale(null); }} disabled={saving}>
              <X className="size-3.5" />Cancel
            </Button>
            <Button className={TEXT_BUTTON} onClick={() => void save(base)} disabled={saving || stale !== null}>
              {saving ? <Loader2 className="size-3.5 animate-spin" /> : <Save className="size-3.5" />}Save
            </Button>
          </>
        )}
      </header>

      <div className="flex min-h-0 flex-1">
        <div className="min-h-0 min-w-0 flex-1 overflow-y-auto px-4 py-3 max-md:px-3">
          {error && <p className="text-xs text-error">{error}</p>}
          {!data && loading && <div className="flex justify-center p-6"><Loader2 className="size-5 animate-spin text-text-3" /></div>}
          {draft !== null ? (
            <div className="flex h-full min-h-[240px] flex-col gap-2">
              {stale !== null && (
                <div className="rounded-md border border-warning/40 bg-warning/10 px-3 py-2 text-[12.5px]" role="alert" data-journal-stale="">
                  <p>This page changed while you were editing (a chat or the daily summary wrote to it). Your text is still here.</p>
                  <div className="mt-1.5 flex flex-wrap gap-1.5">
                    <Button variant="outline" className={TEXT_BUTTON} onClick={() => void loadNewer()}>
                      Load the newer page
                    </Button>
                    <Button variant="ghost" className={TEXT_BUTTON} onClick={() => void save(stale)}>
                      Save mine over it
                    </Button>
                  </div>
                </div>
              )}
              <textarea
                aria-label="Page text (Markdown)"
                className="min-h-0 w-full flex-1 resize-none rounded-md border border-border bg-panel p-3 font-mono text-[13px] leading-relaxed outline-none focus-visible:ring-2 focus-visible:ring-primary/40"
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "s") { e.preventDefault(); if (stale === null) void save(base); }
                  if (e.key === "Escape") { e.preventDefault(); setDraft(null); setStale(null); }
                }}
                autoFocus
              />
              <p className="text-[11px] text-text-3">Markdown. The Summary and Log sections are rewritten by PPM; anything else is yours.</p>
            </div>
          ) : data && (
            <>
              {empty && <p className="py-6 text-center text-[13px] text-text-3">Nothing written for this day yet.</p>}
              {!!page?.body.trim() && <JournalPageBody body={page.body} project={all ? undefined : journal} />}
              {all && data.pages?.map((p) => (
                <section key={p.project} className="mt-4 border-t border-border pt-3" data-journal-project-page={p.project}>
                  <div className="mb-1 flex items-center gap-2">
                    <h3 className="min-w-0 flex-1 truncate text-[13.5px] font-semibold">{p.project}</h3>
                    <Button variant="ghost" className={TEXT_BUTTON} onClick={() => openJournal({ project: p.project, day })}>
                      <ExternalLink className="size-3.5" />Open
                    </Button>
                  </div>
                  <JournalPageBody body={p.body} project={p.project} />
                </section>
              ))}
            </>
          )}
        </div>
        {showHistory && draft === null && page && page.revision > 0 && (
          <aside className="w-72 shrink-0 overflow-y-auto border-l border-border max-md:absolute max-md:inset-x-0 max-md:bottom-0 max-md:top-[52px] max-md:w-auto max-md:border-l-0 max-md:bg-panel">
            <div className="flex items-center justify-between border-b border-border px-3 py-1.5">
              <span className="text-[11px] font-semibold uppercase tracking-wide text-text-2">History</span>
              <button type="button" className={iconBtn} aria-label="Close history" onClick={() => setShowHistory(false)}><X className="size-3.5" /></button>
            </div>
            <JournalHistory project={journal} day={day} revision={page.revision} />
          </aside>
        )}
      </div>
    </div>
  );
}
