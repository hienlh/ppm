/**
 * The Journal's data in the browser: the days that have pages (paged back by `before`), one day's
 * page or pages, and today's date on the server's clock. Each re-reads when `journal:changed`
 * names something it shows, whoever wrote it (this device, another one, a chat, the daily job).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { journalClient } from "@/lib/journal/journal-client";
import {
  JOURNAL_ALL_PROJECTS, type JournalDayEntry, type JournalDayResponse, type JournalGlobalEvent,
} from "../../shared/journal";

type ChangedEvent = Extract<JournalGlobalEvent, { type: "journal:changed" }>;

/** Whether a change of `project`'s page touches a view of `scope` (a project name or `all`). */
export function changeConcerns(scope: string, changedProject: string): boolean {
  return scope === JOURNAL_ALL_PROJECTS || scope === changedProject;
}

function onJournalChanged(handler: (e: ChangedEvent) => void): () => void {
  const listener = (ev: Event) => {
    const detail = (ev as CustomEvent<ChangedEvent>).detail;
    if (detail && typeof detail.project === "string" && typeof detail.day === "string") handler(detail);
  };
  window.addEventListener("journal:changed", listener);
  return () => window.removeEventListener("journal:changed", listener);
}

let todayCache: { day: string; at: number } | null = null;

/** Today on the server's calendar (re-asked after an hour, so a tab left open past midnight moves on). */
export function useJournalToday(): string | null {
  const [day, setDay] = useState<string | null>(todayCache && Date.now() - todayCache.at < 3_600_000 ? todayCache.day : null);
  useEffect(() => {
    if (day) return;
    let live = true;
    journalClient.today().then((r) => {
      todayCache = { day: r.day, at: Date.now() };
      if (live) setDay(r.day);
    }).catch(() => { /* the list still shows the days that have pages */ });
    return () => { live = false; };
  }, [day]);
  return day;
}

/** The days with pages for `scope`, newest first, with today on top even before it has a page. */
export function useJournalDays(scope: string | null, today: string | null, pageSize = 120) {
  const [days, setDays] = useState<JournalDayEntry[]>([]);
  const [nextBefore, setNextBefore] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const loadedPages = useRef(1);

  const load = useCallback(async () => {
    if (!scope) return;
    setLoading(true);
    try {
      // A refresh re-reads as many days as were on screen, so "Older days" is not lost.
      const r = await journalClient.days(scope, null, pageSize * loadedPages.current);
      setDays(r.days);
      setNextBefore(r.nextBefore);
      setError(null);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, [scope, pageSize]);

  useEffect(() => { loadedPages.current = 1; void load(); }, [load]);
  useEffect(() => (scope ? onJournalChanged((e) => { if (changeConcerns(scope, e.project)) void load(); }) : undefined), [scope, load]);

  const loadOlder = useCallback(async () => {
    if (!scope || !nextBefore) return;
    const r = await journalClient.days(scope, nextBefore, pageSize);
    loadedPages.current++;
    setDays((prev) => [...prev, ...r.days.filter((d) => !prev.some((p) => p.day === d.day))]);
    setNextBefore(r.nextBefore);
  }, [scope, nextBefore, pageSize]);

  const withToday = today && !days.some((d) => d.day === today) ? [{ day: today }, ...days] : days;
  return { days: withToday, hasOlder: !!nextBefore, loadOlder, loading, error, reload: load };
}

/** One day of `scope`: a project's page, or the All-projects summary with every project's page. */
export function useJournalDay(scope: string | null, day: string | null) {
  const [data, setData] = useState<JournalDayResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const seq = useRef(0);

  const load = useCallback(async () => {
    if (!scope || !day) return;
    const mine = ++seq.current;
    setLoading(true);
    try {
      const r = await journalClient.day(scope, day);
      if (mine !== seq.current) return;
      setData(r);
      setError(null);
    } catch (e) {
      if (mine === seq.current) setError((e as Error).message);
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }, [scope, day]);

  useEffect(() => { setData(null); void load(); }, [load]);
  useEffect(() => (scope && day
    ? onJournalChanged((e) => { if (e.day === day && changeConcerns(scope, e.project)) void load(); })
    : undefined), [scope, day, load]);

  return { data: data && data.day === day ? data : null, loading, error, reload: load };
}
