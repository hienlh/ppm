/**
 * A journal's days, newest first, grouped by month, with a month jump above them and older days
 * loaded on request. Today is listed even before it has a page.
 */
import { useRef } from "react";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { dayLabel, groupByMonth, monthTitle } from "@/lib/journal/journal-format";
import type { JournalDayEntry } from "../../../shared/journal";

export interface JournalDayListProps {
  days: JournalDayEntry[];
  today: string | null;
  selected: string | null;
  onSelect(day: string): void;
  hasOlder: boolean;
  onOlder(): void;
}

export function JournalDayList({ days, today, selected, onSelect, hasOlder, onOlder }: JournalDayListProps) {
  const months = groupByMonth(days);
  const listRef = useRef<HTMLDivElement>(null);

  const jump = (month: string) => {
    listRef.current?.querySelector(`[data-journal-month="${month}"]`)?.scrollIntoView({ block: "start" });
  };

  return (
    <div className="flex h-full min-h-0 flex-col" data-journal-days="">
      {months.length > 1 && (
        <div className="shrink-0 border-b border-border px-3 py-1.5">
          <label className="flex items-center gap-2 text-[11.5px] text-text-3">
            Jump to
            <select
              aria-label="Jump to month"
              className="h-7 min-w-0 flex-1 rounded-md border border-border bg-panel px-1.5 text-[12px] text-text max-md:h-[26px]"
              value=""
              onChange={(e) => { if (e.target.value) jump(e.target.value); }}
            >
              <option value="">Month…</option>
              {months.map((m) => <option key={m.month} value={m.month}>{monthTitle(m.month)}</option>)}
            </select>
          </label>
        </div>
      )}
      <div ref={listRef} className="min-h-0 flex-1 overflow-y-auto pb-2">
        {months.map((m) => (
          <section key={m.month} data-journal-month={m.month}>
            <h3 className="sticky top-0 bg-panel px-3 pb-0.5 pt-2 text-[10.5px] font-semibold uppercase tracking-wide text-text-3">{monthTitle(m.month)}</h3>
            <ul>
              {m.days.map((d) => (
                <li key={d.day}>
                  <button
                    type="button"
                    onClick={() => onSelect(d.day)}
                    aria-current={d.day === selected ? "date" : undefined}
                    data-journal-day={d.day}
                    className={cn(
                      "flex w-full min-w-0 items-center gap-2 px-3 py-1.5 text-left text-[13px] hover:bg-surface-hover max-md:py-3",
                      d.day === selected && "bg-surface-hover font-medium",
                    )}
                  >
                    <span className={cn("shrink-0", d.day === today && "text-primary")}>{dayLabel(d.day, today)}</span>
                    <span className="min-w-0 flex-1 truncate text-right text-[11.5px] text-text-3">
                      {d.projects?.length ? d.projects.join(", ") : d.day}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          </section>
        ))}
        {hasOlder && (
          <div className="px-3 pt-2">
            <Button variant="ghost" className={TEXT_BUTTON} onClick={onOlder}>Older days</Button>
          </div>
        )}
      </div>
    </div>
  );
}
