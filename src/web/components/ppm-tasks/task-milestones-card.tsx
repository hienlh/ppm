/**
 * Milestones: named times along the way to a task's due time ("Draft to Jim · Fri 12 Dec 19:00
 * London"). Each future one has a schedule that wakes the task's working chat (else the manager
 * chat) at that time, and the row says whether it does. "+ Add" takes a name, a time and a zone
 * (this device's by default); a write sends the whole list, so a milestone left unchanged keeps
 * its schedule. Labels came from a person or an AI and render as text.
 */
import { useMemo, useState } from "react";
import { Bell, BellOff, Plus, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE, TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { deviceZone, zoneOptionLabel, zoneOptions } from "@/lib/ppm-tasks/time-zones";
import {
  MILESTONE_LIMITS, milestoneInputError, milestoneWakeText, taskTimeLabel, withMilestoneAdded, withMilestoneRemoved,
  type TaskMilestone, type TaskMilestoneInput,
} from "../../../shared/ppm-tasks-timed";
import { CardTextButton, TaskCard } from "./task-card";

const FIELD = cn("min-w-0 rounded-md border border-border-soft bg-surface px-2 text-xs text-text outline-none focus:border-ring", TEXT_CONTROL_HEIGHT);

export function TaskMilestonesCard({ milestones, onSave, className }: {
  milestones: readonly TaskMilestone[] | undefined;
  /** Sends the whole list; `null` back means it did not land. */
  onSave(milestones: TaskMilestoneInput[]): unknown;
  className?: string;
}) {
  const list = milestones ?? [];
  const [adding, setAdding] = useState(false);
  const [label, setLabel] = useState("");
  const [at, setAt] = useState("");
  const [zone, setZone] = useState(deviceZone);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const zones = useMemo(() => zoneOptions(zone), [zone]);
  const here = deviceZone();
  const now = Date.now();

  const save = async (next: TaskMilestoneInput[]): Promise<boolean> => {
    setBusy(true);
    try {
      return (await Promise.resolve(onSave(next))) !== null;
    } finally {
      setBusy(false);
    }
  };

  const submit = async () => {
    const input = { label, at, timezone: zone };
    const problem = milestoneInputError(input, list.length);
    setError(problem);
    if (problem) return;
    if (await save(withMilestoneAdded(list, input))) {
      setLabel("");
      setAt("");
      setAdding(false);
    }
  };

  return (
    <TaskCard title="Milestones" count={list.length} data-task-card="milestones" className={className}
      aside={!adding && list.length < MILESTONE_LIMITS.count && <CardTextButton onClick={() => setAdding(true)}><Plus className="size-3" />Add</CardTextButton>}>
      {list.length === 0 && !adding && (
        <p className="text-[13px] text-text-3">No milestones. Add a time along the way and the chat working on the task is woken at it.</p>
      )}
      <ul className="space-y-1.5">
        {list.map((m) => {
          const wakes = m.scheduleId !== null && m.atMs > now;
          return (
            <li key={m.id} data-task-milestone={m.id} className="group flex min-w-0 items-start gap-2">
              {wakes
                ? <Bell aria-hidden className="mt-0.5 size-4 shrink-0 text-primary" />
                : <BellOff aria-hidden className="mt-0.5 size-4 shrink-0 text-text-3" />}
              <div className="min-w-0 flex-1">
                <p className="break-words text-[13px] font-medium text-text [overflow-wrap:anywhere]">{m.label}</p>
                <p className="text-xs text-text-3">
                  {taskTimeLabel(m, here)} · <span data-task-milestone-wake="">{milestoneWakeText(m, now)}</span>
                </p>
              </div>
              <button type="button" aria-label={`Remove ${m.label}`} title="Remove milestone" disabled={busy}
                onClick={() => void save(withMilestoneRemoved(list, m.id))}
                className={cn("grid shrink-0 place-items-center rounded-md text-text-3 opacity-0 hover:bg-surface-hover hover:text-text focus:opacity-100 group-hover:opacity-100 disabled:opacity-40 max-md:opacity-100 [&_svg]:size-3.5", ICON_CONTROL_SIZE)}>
                <X />
              </button>
            </li>
          );
        })}
      </ul>
      {adding && (
        <form className="mt-2 flex flex-wrap gap-1.5" data-task-milestone-form="" onSubmit={(e) => { e.preventDefault(); void submit(); }}>
          <input autoFocus aria-label="Milestone name" placeholder="Name (e.g. Draft to Jim)" maxLength={MILESTONE_LIMITS.label} value={label}
            onChange={(e) => setLabel(e.target.value)} className={cn(FIELD, "basis-full")} />
          <input type="datetime-local" aria-label="Milestone time" value={at} onChange={(e) => setAt(e.target.value)} className={cn(FIELD, "flex-1 basis-40")} />
          <select aria-label="Milestone time zone" value={zone} onChange={(e) => setZone(e.target.value)} className={cn(FIELD, "flex-1 basis-40")}>
            {zones.map((z) => <option key={z} value={z}>{zoneOptionLabel(z)}</option>)}
          </select>
          {error && <p role="alert" className="basis-full text-xs text-error-ink">{error}</p>}
          <div className="flex basis-full justify-end gap-1.5">
            <Button type="button" variant="ghost" className={TEXT_BUTTON} onClick={() => { setAdding(false); setError(null); }}>Cancel</Button>
            <Button type="submit" className={TEXT_BUTTON} disabled={busy || !label.trim() || !at}>Add</Button>
          </div>
        </form>
      )}
    </TaskCard>
  );
}
