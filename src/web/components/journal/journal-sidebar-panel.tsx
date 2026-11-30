/**
 * The Journal section of the sidebar, on a desktop and in the phone drawer: this project's journal
 * or every project's, its most recent days (today first, even before it has a page), and a click
 * on a day opening the journal tab on that day.
 */
import { useShallow } from "zustand/react/shallow";
import { BookOpen, ExternalLink } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useProjectStore } from "@/stores/project-store";
import { useJournalViewStore } from "@/stores/journal-view-store";
import { useJournalDays, useJournalToday } from "@/hooks/use-journal";
import { openJournal } from "@/lib/journal/open-journal";
import { dayLabel, monthTitle, monthOf } from "@/lib/journal/journal-format";
import { JOURNAL_ALL_PROJECTS } from "../../../shared/journal";

const RECENT_DAYS = 30;
const iconBtn = "grid size-7 max-md:size-11 place-items-center rounded-md text-text-3 hover:bg-surface-hover hover:text-text";

export function JournalSidebarPanel({ onNavigate }: { onNavigate?: () => void }) {
  const activeProject = useProjectStore(useShallow((s) => s.activeProject?.name ?? null));
  const { scope, setScope } = useJournalViewStore(useShallow((s) => ({ scope: s.scope, setScope: s.setScope })));
  const journal = scope === "all" || !activeProject ? JOURNAL_ALL_PROJECTS : activeProject;
  const today = useJournalToday();
  const { days, loading, error } = useJournalDays(journal, today, RECENT_DAYS);

  const open = (day?: string) => {
    openJournal({ project: journal, ...(day ? { day } : {}) });
    onNavigate?.();
  };

  return (
    <div className="flex h-full flex-col" data-journal-sidebar="">
      <div className="sticky top-0 z-10 bg-panel">
        <div className="flex h-9 items-center gap-0.5 pl-3 pr-1.5 max-md:h-12 max-md:pl-4 max-md:pr-1">
          <span className="flex min-w-0 flex-1 items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wide text-text-2 max-md:text-base max-md:normal-case max-md:tracking-normal max-md:text-text">
            <BookOpen aria-hidden className="size-3.5" />Journal
          </span>
          <button type="button" className={iconBtn} title="Open journal" aria-label="Open journal" onClick={() => open()}>
            <ExternalLink className="size-3.5" />
          </button>
        </div>
        <div role="tablist" aria-label="Journal scope" className="mx-3 mb-2 flex rounded-full bg-surface-elevated p-0.5 text-[11.5px] max-md:mx-4">
          {([["project", activeProject ?? "This project"], ["all", "All projects"]] as const).map(([value, label]) => (
            <button
              key={value}
              type="button"
              role="tab"
              aria-selected={(value === "all") === (journal === JOURNAL_ALL_PROJECTS)}
              disabled={value === "project" && !activeProject}
              onClick={() => setScope(value)}
              className={cn(
                "h-7 min-w-0 flex-1 truncate rounded-full px-2.5 max-md:h-[26px] disabled:opacity-40",
                (value === "all") === (journal === JOURNAL_ALL_PROJECTS) ? "bg-panel font-medium text-text shadow-sm" : "text-text-2 hover:text-text",
              )}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      {error && <p className="px-3 py-2 text-xs text-error">{error}</p>}
      {!error && !loading && days.length === 0 && (
        <p className="px-3 py-2 text-xs text-text-3">No pages yet. Chats add lines as they work, and a summary is written each evening.</p>
      )}
      <ul className="min-h-0 flex-1 overflow-y-auto pb-2" aria-label="Recent days">
        {days.map((d, i) => {
          const newMonth = i === 0 || monthOf(days[i - 1]!.day) !== monthOf(d.day);
          return (
            <li key={d.day}>
              {newMonth && i > 0 && (
                <p className="px-3 pb-0.5 pt-2 text-[10.5px] font-semibold uppercase tracking-wide text-text-3 max-md:px-4">{monthTitle(monthOf(d.day))}</p>
              )}
              <button
                type="button"
                onClick={() => open(d.day)}
                data-journal-day={d.day}
                className="flex w-full min-w-0 items-center gap-2 px-3 py-1.5 text-left text-[13px] hover:bg-surface-hover max-md:px-4 max-md:py-2.5"
              >
                <span className={cn("shrink-0", d.day === today && "font-medium text-primary")}>{dayLabel(d.day, today)}</span>
                <span className="min-w-0 flex-1 truncate text-right text-[11.5px] text-text-3">
                  {d.projects ? d.projects.join(", ") : d.day}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
