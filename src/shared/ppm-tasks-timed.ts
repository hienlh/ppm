/**
 * A task's times of day: its due time (`dueAt`) and its milestones. Each future one gets a one-off
 * session schedule bound to the task, which wakes the task's working chat (else the project's
 * manager chat) at that time; `wakeWarnings` on the task's detail names a time in the next 24 h
 * that nothing will wake a chat for. A time is kept as the wall clock of its own zone (`at`) plus
 * the instant it names (`atMs`), so it reads the same wherever it is shown.
 */
import { localMomentText, parseLocalMoment } from "./task-reminder.ts";

/** `at` is `YYYY-MM-DDTHH:MM` on the clock of `timezone` (an IANA zone, `Europe/London`). */
export interface TaskTimeInput {
  at: string;
  timezone: string;
}

/** A task's due time as the server answers it. */
export interface TaskDueAt extends TaskTimeInput {
  atMs: number;
}

export interface TaskMilestoneInput extends TaskTimeInput {
  label: string;
}

/** A milestone as the server answers it; `scheduleId` is the schedule that wakes a chat for it. */
export interface TaskMilestone extends TaskMilestoneInput {
  id: string;
  atMs: number;
  scheduleId: number | null;
}

/** A time in the next 24 h that no schedule wakes a chat for. */
export interface TaskWakeWarning extends TaskTimeInput {
  label: string;
  atMs: number;
  message: string;
}

/** What a write accepts: at most 10 milestones, each label 1..80 characters. */
export const MILESTONE_LIMITS = { count: 10, label: 80 } as const;

/** The list a write sends, from the milestones the task holds (unchanged ones keep their schedule). */
export function milestoneInputs(milestones: readonly TaskMilestone[] | undefined): TaskMilestoneInput[] {
  return (milestones ?? []).map(({ label, at, timezone }) => ({ label, at, timezone }));
}

/** Why a new milestone cannot be added, or null when it can. */
export function milestoneInputError(input: TaskMilestoneInput, existing: number): string | null {
  const label = input.label.trim();
  if (!label) return "Give the milestone a name";
  if (Array.from(label).length > MILESTONE_LIMITS.label) return `A name is at most ${MILESTONE_LIMITS.label} characters`;
  if (!parseLocalMoment(input.at)) return "Pick a date and time";
  if (!input.timezone) return "Pick a time zone";
  if (existing >= MILESTONE_LIMITS.count) return `A task holds at most ${MILESTONE_LIMITS.count} milestones`;
  return null;
}

/** The whole list with one milestone added (the write replaces the list). */
export function withMilestoneAdded(milestones: readonly TaskMilestone[] | undefined, input: TaskMilestoneInput): TaskMilestoneInput[] {
  return [...milestoneInputs(milestones), { label: input.label.trim(), at: input.at, timezone: input.timezone }];
}

/** The whole list without the milestone `id`. */
export function withMilestoneRemoved(milestones: readonly TaskMilestone[] | undefined, id: string): TaskMilestoneInput[] {
  return milestoneInputs((milestones ?? []).filter((m) => m.id !== id));
}

/** The schedules that wake a chat for the task's milestones (the Milestones card shows them, so the reminders do not). */
export function milestoneScheduleIds(milestones: readonly TaskMilestone[] | undefined): number[] {
  return (milestones ?? []).flatMap((m) => (m.scheduleId !== null ? [m.scheduleId] : []));
}

/** What a milestone's row says about waking a chat. */
export function milestoneWakeText(m: Pick<TaskMilestone, "atMs" | "scheduleId">, now: number): string {
  if (m.atMs <= now) return "passed";
  return m.scheduleId !== null ? "wakes the chat at that time" : "no wake-up";
}

const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** `Europe/London` → `London`, `America/Argentina/Buenos_Aires` → `Buenos Aires`. */
export function zoneCity(timezone: string): string {
  return (timezone.split("/").pop() ?? timezone).replace(/_/g, " ");
}

/** `2026-12-12T19:00` → `Sat 12 Dec 19:00`; the text itself when it is not a local moment. */
export function wallClockLabel(at: string): string {
  const m = parseLocalMoment(at);
  if (!m) return at;
  const weekday = WEEKDAYS[new Date(Date.UTC(m.year, m.month - 1, m.day)).getUTCDay()];
  return `${weekday} ${m.day} ${MONTHS[m.month - 1]} ${at.slice(11, 16)}`;
}

/**
 * A time as a task shows it: `Sat 12 Dec 19:00 London`, and when the viewer's zone reads another
 * clock, what it reads there too (`Sat 12 Dec 19:00 London · Sun 13 Dec 02:00 your time`).
 */
export function taskTimeLabel(t: TaskTimeInput & { atMs?: number }, viewerZone: string): string {
  const own = `${wallClockLabel(t.at)} ${zoneCity(t.timezone)}`;
  if (!viewerZone || viewerZone === t.timezone || typeof t.atMs !== "number" || !Number.isFinite(t.atMs)) return own;
  let here: string;
  try { here = localMomentText(new Date(t.atMs), viewerZone); } catch { return own; }
  return here === t.at ? own : `${own} · ${wallClockLabel(here)} your time`;
}
