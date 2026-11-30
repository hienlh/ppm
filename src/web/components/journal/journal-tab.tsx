/**
 * The journal tab: a project's journal (or All projects'), its days on the left and the chosen
 * day's page on the right. On a phone the list fills the screen and a day opens full screen with a
 * way back. A caller that opens the tab on a day (the sidebar, the morning digest) leaves that day
 * in `useJournalViewStore`, which the tab takes, whether it was just opened or already open.
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { useJournalDays, useJournalToday } from "@/hooks/use-journal";
import { useJournalViewStore } from "@/stores/journal-view-store";
import { JournalDayList } from "./journal-day-list";
import { JournalDayView } from "./journal-day-view";

export function JournalTab({ metadata }: { metadata?: Record<string, unknown>; tabId?: string }) {
  const journal = typeof metadata?.journalProject === "string" ? metadata.journalProject : null;
  const isMobile = useIsMobile();
  const today = useJournalToday();
  const { days, hasOlder, loadOlder, error } = useJournalDays(journal, today);
  const requested = useJournalViewStore((s) => (journal ? s.requested[journal] ?? null : null));
  const [selected, setSelected] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);

  // A day asked for from outside wins, then today (a desktop opens on a page; a phone on the list).
  useEffect(() => {
    if (!journal || !requested) return;
    setSelected(useJournalViewStore.getState().take(journal));
  }, [journal, requested]);
  useEffect(() => {
    if (!isMobile && !selected && today) setSelected(today);
  }, [isMobile, selected, today]);

  const pick = useCallback((day: string) => {
    if (editing) {
      toast("Save or cancel your edit first");
      return;
    }
    setSelected(day);
  }, [editing]);

  if (!journal) return <p className="p-4 text-sm text-text-3">This tab does not name a journal.</p>;

  const list = (
    <JournalDayList days={days} today={today} selected={selected} onSelect={pick} hasOlder={hasOlder} onOlder={() => void loadOlder()} />
  );

  if (isMobile) {
    return (
      <div className="h-full min-h-0 bg-panel" data-journal-tab={journal}>
        {selected
          ? <JournalDayView journal={journal} day={selected} today={today} onDay={pick} onBack={() => (editing ? pick(selected) : setSelected(null))} onEditing={setEditing} />
          : (
            <>
              {error && <p className="px-3 py-2 text-xs text-error">{error}</p>}
              {list}
            </>
          )}
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 bg-panel" data-journal-tab={journal}>
      <aside className="w-56 shrink-0 border-r border-border">
        {error && <p className="px-3 py-2 text-xs text-error">{error}</p>}
        {list}
      </aside>
      <main className="min-w-0 flex-1">
        {selected && <JournalDayView journal={journal} day={selected} today={today} onDay={pick} onEditing={setEditing} />}
      </main>
    </div>
  );
}
