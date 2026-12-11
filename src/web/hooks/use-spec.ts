/**
 * A spec as the browser shows it, kept fresh: refetched on `spec:changed` (an approval, a task
 * run — anything PPM records) and on `file:changed` under its folder (the AI writing a document).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "@/lib/api-client";
import { specsApi } from "@/lib/api-specs";
import type { SpecView } from "../../shared/spec-view";
import type { SpecSummary } from "../../shared/spec-types";

const SPECS_PREFIX = "specs/";

function useSpecEvents(projectName: string, onChange: (slug: string | null) => void): void {
  const cb = useRef(onChange);
  cb.current = onChange;
  useEffect(() => {
    if (!projectName) return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const pending = new Set<string | null>();
    // A burst of file writes (the AI saving a document) becomes one refetch.
    const queue = (slug: string | null) => {
      pending.add(slug);
      if (timer) return;
      timer = setTimeout(() => {
        timer = null;
        for (const s of pending) cb.current(s);
        pending.clear();
      }, 250);
    };
    const onSpec = (e: Event) => {
      const d = (e as CustomEvent<{ projectName?: string; slug?: string }>).detail;
      if (d?.projectName === projectName) queue(d.slug ?? null);
    };
    const onFile = (e: Event) => {
      const d = (e as CustomEvent<{ projectName?: string; path?: string }>).detail;
      if (d?.projectName !== projectName || !d.path?.startsWith(SPECS_PREFIX)) return;
      queue(d.path.slice(SPECS_PREFIX.length).split("/")[0] ?? null);
    };
    window.addEventListener("spec:changed", onSpec);
    window.addEventListener("file:changed", onFile);
    return () => {
      if (timer) clearTimeout(timer);
      window.removeEventListener("spec:changed", onSpec);
      window.removeEventListener("file:changed", onFile);
    };
  }, [projectName]);
}

export function useSpec(projectName: string, slug: string | null) {
  const [spec, setSpec] = useState<SpecView | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The server said there is no such spec (404): a chat still bound to one whose folder is gone.
  const [missing, setMissing] = useState(false);
  const seq = useRef(0);

  const refresh = useCallback(async () => {
    if (!projectName || !slug) { setSpec(null); return; }
    const mine = ++seq.current;
    try {
      const v = await specsApi.get(projectName, slug);
      if (mine === seq.current) { setSpec(v); setError(null); setMissing(false); }
    } catch (e) {
      if (mine === seq.current) { setError((e as Error).message); setMissing(e instanceof ApiError && e.status === 404); }
    }
  }, [projectName, slug]);

  useEffect(() => { setSpec(null); setMissing(false); void refresh(); }, [refresh]);
  useSpecEvents(projectName, (changed) => { if (!changed || changed === slug) void refresh(); });
  return { spec, error, missing, refresh, setSpec };
}

/** The spec a chat is bound to, looked up once per session (and again when a spec is created). */
/**
 * The spec a chat is bound to: `null` once the server said none, `undefined` while that is not
 * known (loading, or the lookup failed). Only `null` may offer to start a spec in the chat —
 * starting one in a chat that is in fact bound would take it off the spec it drives.
 */
export function useSessionSpec(projectName: string, sessionId: string | null | undefined) {
  const [binding, setBinding] = useState<{ slug: string; taskId: string | null } | null | undefined>(undefined);
  const refresh = useCallback(async () => {
    if (!projectName || !sessionId) { setBinding(null); return; }
    setBinding((b) => (b === null ? undefined : b));
    try {
      setBinding(await specsApi.bySession(projectName, sessionId));
    } catch {
      setBinding(undefined);
    }
  }, [projectName, sessionId]);
  useEffect(() => { void refresh(); }, [refresh]);
  // `spec_create` from the chat binds it mid-way; the event names the new spec.
  // A bound chat whose spec is gone starts a new one in place, so another slug's event counts too.
  useSpecEvents(projectName, (slug) => { if (!binding || (slug && slug !== binding.slug)) void refresh(); });
  return binding;
}

export function useSpecList(projectName: string) {
  const [specs, setSpecs] = useState<SpecSummary[] | null>(null);
  const refresh = useCallback(async () => {
    if (!projectName) return;
    try { setSpecs(await specsApi.list(projectName)); } catch { setSpecs([]); }
  }, [projectName]);
  useEffect(() => { void refresh(); }, [refresh]);
  useSpecEvents(projectName, () => void refresh());
  return { specs, refresh };
}
