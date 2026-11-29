/**
 * What the Rules screen reads: the merged view of its subject, and one layer's detail (history and
 * who receives it) while the editor or the History tab needs it. Both are read again when the
 * window comes back to the front, since another device or an AI may have changed a layer, and
 * after every write the screen makes itself (`reload`). The previous answer stays on screen while
 * a new one loads, so a refresh never blanks the page.
 */
import { useCallback, useEffect, useState } from "react";
import type { OrgRuleScope, OrgRulesLayerDetail, OrgRulesMergedView } from "../../../shared/org-rules";
import { fetchMergedRules, fetchRulesLayer, type OrgRulesSubjectQuery } from "./org-rules-api";

interface Loaded<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
  reload(): void;
}

/** A counter that moves when the page is shown again, which is when stale answers are re-read. */
function useRefreshOnShow(): [number, () => void] {
  const [tick, setTick] = useState(0);
  const bump = useCallback(() => setTick((n) => n + 1), []);
  useEffect(() => {
    const onShow = () => { if (document.visibilityState === "visible") bump(); };
    window.addEventListener("focus", onShow);
    document.addEventListener("visibilitychange", onShow);
    return () => {
      window.removeEventListener("focus", onShow);
      document.removeEventListener("visibilitychange", onShow);
    };
  }, [bump]);
  return [tick, bump];
}

function useLoaded<T>(load: ((signal: AbortSignal) => Promise<T>) | null, deps: unknown[]): Loaded<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(load !== null);
  const [tick, reload] = useRefreshOnShow();
  useEffect(() => {
    if (!load) { setData(null); setError(null); setLoading(false); return; }
    const controller = new AbortController();
    setLoading(true);
    load(controller.signal).then(
      (value) => { setData(value); setError(null); setLoading(false); },
      (e: unknown) => {
        if (controller.signal.aborted) return;
        setError(e instanceof Error ? e.message : "Could not read the rules");
        setLoading(false);
      },
    );
    return () => controller.abort();
    // `load` is rebuilt every render; the caller names what it depends on.
  }, [...deps, tick]); // eslint-disable-line react-hooks/exhaustive-deps
  return { data, error, loading, reload };
}

export function useMergedRules(subject: OrgRulesSubjectQuery): Loaded<OrgRulesMergedView> {
  const has = Boolean(subject.sessionId || subject.project);
  return useLoaded(has ? (signal) => fetchMergedRules(subject, signal) : null, [subject.sessionId, subject.project]);
}

export function useRulesLayer(scope: OrgRuleScope | null): Loaded<OrgRulesLayerDetail> {
  return useLoaded(scope ? (signal) => fetchRulesLayer(scope, signal) : null, [scope?.kind, scope?.id]);
}
