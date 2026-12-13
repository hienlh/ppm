/**
 * A task's due time: a date and time on the clock of a zone (this device's by default), saved as
 * `dueAt` when the time field is left or the zone changes, and cleared with the ✕. A future due
 * time wakes the task's working chat (else the manager chat) at that time; the server also sets
 * the due date to its local date. Under the field, when the viewer's zone reads another clock, what
 * it reads here.
 */
import { useEffect, useMemo, useState } from "react";
import { X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import { deviceZone, zoneOptionLabel, zoneOptions } from "@/lib/ppm-tasks/time-zones";
import { parseLocalMoment } from "../../../shared/task-reminder";
import { taskTimeLabel, type TaskDueAt, type TaskTimeInput } from "../../../shared/ppm-tasks-timed";
import { useSavedDraft } from "./use-saved-draft";

export function TaskDueTimeField({ dueAt, onSave, className }: {
  dueAt: TaskDueAt | null | undefined;
  /** May answer the write: `null` when it did not land (the field then saves again when left). */
  onSave(dueAt: TaskTimeInput | null): unknown;
  className?: string;
}) {
  const [zone, setZone] = useState(() => dueAt?.timezone ?? deviceZone());
  useEffect(() => { if (dueAt?.timezone) setZone(dueAt.timezone); }, [dueAt?.timezone]);
  const zones = useMemo(() => zoneOptions(zone), [zone]);
  const { draft, setDraft, commit } = useSavedDraft({
    shown: dueAt?.at ?? "",
    accept: (v) => v === "" || !!parseLocalMoment(v),
    onSave: (v) => onSave(v ? { at: v, timezone: zone } : null),
  });

  const changeZone = (next: string) => {
    setZone(next);
    // A zone with no time yet saves nothing; with one, the same wall clock moves to the new zone.
    const at = parseLocalMoment(draft) ? draft : dueAt?.at;
    if (at && next !== dueAt?.timezone) onSave({ at, timezone: next });
  };

  return (
    <div className={cn("space-y-0.5", className)} data-task-due-time="">
      <div className="flex items-center gap-1">
        <input type="datetime-local" aria-label="Due time" value={draft} onChange={(e) => setDraft(e.target.value)} onBlur={commit}
          onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
          className="h-7 min-w-0 flex-1 rounded-md border border-transparent bg-transparent px-1 text-[13px] text-text outline-none hover:border-border-soft focus:border-ring focus:bg-surface" />
        {dueAt && (
          <button type="button" aria-label="Clear due time" title="Clear due time" data-task-due-time-clear="" onClick={() => void onSave(null)}
            className={cn("grid shrink-0 place-items-center rounded-md text-text-3 hover:bg-surface-hover hover:text-text [&_svg]:size-3.5", ICON_CONTROL_SIZE)}>
            <X />
          </button>
        )}
      </div>
      <select aria-label="Due time zone" value={zone} onChange={(e) => changeZone(e.target.value)}
        className="h-7 w-full min-w-0 rounded-md border border-transparent bg-transparent px-1 text-[12px] text-text-2 outline-none hover:border-border-soft focus:border-ring focus:bg-surface">
        {zones.map((z) => <option key={z} value={z}>{zoneOptionLabel(z)}</option>)}
      </select>
      {dueAt && dueAt.timezone !== deviceZone() && (
        <p className="px-1 text-xs text-text-3" data-task-due-time-here="">{taskTimeLabel(dueAt, deviceZone())}</p>
      )}
    </div>
  );
}
