/** Fetch the schedules for the settings section; re-read only when the server says they changed. */
import { useState, useEffect, useCallback } from "react";
import { api } from "@/lib/api-client";
import type { ScheduleRun, ScheduleView } from "../../types/scheduler";

/**
 * The window event `use-global-events` re-dispatches for every `schedules:changed` on `/ws/global`: any write to
 * `/api/schedules` (this device, another one, the Assistant's tools) and every schedule that comes due, runs, ends
 * or changes the state of its process.
 */
export const SCHEDULES_CHANGED_EVENT = "schedules:changed";

/** Dispatched by `use-global-events` on every (re)connect: the socket was down, so events may have been missed. */
export const SCHEDULES_RESYNC_EVENT = "schedules:resync";

/** Events that arrive together (a run starting and ending, a write and its broadcast) become one read, this long after the first. */
export const COALESCE_MS = 1_000;

/** A reconnect needs no read when one just finished. */
const FRESH_MS = 5_000;

/**
 * Reads once now, then again whenever the schedules change on the server — never on a timer. This is the one place that
 * decides when a view of the schedules asks `/api/schedules`:
 * - a burst of events is one read, `COALESCE_MS` after the first;
 * - a hidden page reads nothing; it remembers it is behind and reads once when shown again;
 * - a reconnect of the event socket reads again (events were missed), unless a read just finished.
 * Returns the function that stops watching.
 */
export function watchSchedules(refetch: () => unknown): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let behind = false;
  let lastRead = 0;
  const visible = () => document.visibilityState === "visible";
  const read = () => {
    behind = false;
    lastRead = Date.now();
    void refetch();
  };
  const onChanged = () => {
    if (!visible()) { behind = true; return; }
    if (timer != null) return;
    timer = setTimeout(() => {
      timer = null;
      if (visible()) read();
      else behind = true;
    }, COALESCE_MS);
  };
  const onResync = () => { if (Date.now() - lastRead > FRESH_MS) onChanged(); };
  const onVisible = () => { if (visible() && behind) read(); };
  read();
  window.addEventListener(SCHEDULES_CHANGED_EVENT, onChanged);
  window.addEventListener(SCHEDULES_RESYNC_EVENT, onResync);
  document.addEventListener("visibilitychange", onVisible);
  return () => {
    if (timer != null) clearTimeout(timer);
    window.removeEventListener(SCHEDULES_CHANGED_EVENT, onChanged);
    window.removeEventListener(SCHEDULES_RESYNC_EVENT, onResync);
    document.removeEventListener("visibilitychange", onVisible);
  };
}

export function useSchedules() {
  const [schedules, setSchedules] = useState<ScheduleView[]>([]);
  const [loading, setLoading] = useState(true);

  const refetch = useCallback(async () => {
    try {
      setSchedules(await api.get<ScheduleView[]>("/api/schedules"));
    } catch {
      // Keep stale list on transient errors; the next change event retries
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => watchSchedules(refetch), [refetch]);

  return { schedules, loading, refetch };
}

export function useScheduleRuns(scheduleId: number | null) {
  const [runs, setRuns] = useState<ScheduleRun[]>([]);
  const [loading, setLoading] = useState(false);

  const refetch = useCallback(async () => {
    if (scheduleId == null) return;
    setLoading(true);
    try {
      setRuns(await api.get<ScheduleRun[]>(`/api/schedules/${scheduleId}/runs?limit=20`));
    } catch {
      setRuns([]);
    } finally {
      setLoading(false);
    }
  }, [scheduleId]);

  // A run started from elsewhere ("run now" from the Assistant) shows up while the list is open.
  useEffect(() => watchSchedules(refetch), [refetch]);

  return { runs, loading, refetch };
}
