/**
 * How the inbox orders its list. "Priority" is the groups (Reminders, the cards back from a snooze, the
 * latest back first; then Urgent, Needs your answer, To read and the manager's results, each ordered by the
 * card's task and then age: `waiting-card-priority-order.ts`). "Newest first" and "Oldest first" are
 * one flat list by how long each request has waited, with no groups (each row keeps its kind tile).
 * The choice is remembered per device, never sent anywhere.
 */
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { groupWaitingRows, orderedWaitingRows, type WaitingGroup } from "./waiting-inbox-model";

export const WAITING_SORTS = [
  { id: "priority", label: "Priority" },
  { id: "newest", label: "Newest first" },
  { id: "oldest", label: "Oldest first" },
] as const;
export type WaitingSort = (typeof WAITING_SORTS)[number]["id"];

const KEY = "ppm-waiting-sort-v1";
export const isWaitingSort = (value: unknown): value is WaitingSort => WAITING_SORTS.some(s => s.id === value);

export function readWaitingSort(): WaitingSort {
  try {
    const value = globalThis.localStorage?.getItem(KEY);
    return isWaitingSort(value) ? value : "priority";
  } catch { return "priority"; }
}

export function writeWaitingSort(sort: WaitingSort): void {
  try { globalThis.localStorage?.setItem(KEY, sort); } catch { /* storage may be unavailable: the choice then lasts until reload */ }
}

const byWaited = (a: AssistantCard, b: AssistantCard) => a.createdAt - b.createdAt || a.id.localeCompare(b.id);

/** `rows` in the order shown, which is the order ↑↓ j k and "2 of 7" walk. */
export function sortedWaitingRows(rows: readonly AssistantCard[], sort: WaitingSort): AssistantCard[] {
  if (sort === "priority") return orderedWaitingRows(rows);
  const oldestFirst = [...rows].sort(byWaited);
  return sort === "oldest" ? oldestFirst : oldestFirst.reverse();
}

/** The sections to draw for rows already in `sortedWaitingRows` order: the groups, or one flat run. */
export function waitingSections(rows: readonly AssistantCard[], sort: WaitingSort): WaitingGroup[] {
  return sort === "priority" ? groupWaitingRows(rows) : rows.length ? [{ id: "all", label: "Waiting", rows: [...rows] }] : [];
}
