import { useEffect, useMemo, useState } from "react";
import { highlightSync, highlightToHtml } from "@/theme/adapters/shiki-adapter";

/**
 * Shiki-highlighted HTML for a code block. Null while `enabled` is off (the block is still being
 * written) or until it can be highlighted: the caller draws the raw code meanwhile.
 * Re-highlights on theme change (listens to the adapter's re-emit event), which the adapter also
 * sends when a highlighter that failed to load arrives after all.
 */
export function useShikiHtml(code: string, lang: string | undefined, enabled: boolean, readable = false): string | null {
  const [tick, setTick] = useState(0);
  const [loaded, setLoaded] = useState<{ code: string; html: string } | null>(null);
  // The warm path is synchronous, so a block that can be highlighted is at its final height on the
  // first paint: no null→async→grow reflow that jerks the transcript on scroll.
  const ready = useMemo(() => (enabled ? highlightSync(code, lang, readable) : null), [code, lang, enabled, readable, tick]);

  useEffect(() => {
    if (!enabled) return;
    const redraw = () => setTick((t) => t + 1);
    window.addEventListener("ppm:shiki-theme-change", redraw);
    return () => window.removeEventListener("ppm:shiki-theme-change", redraw);
  }, [enabled]);

  useEffect(() => {
    if (!enabled || ready !== null) return;
    let cancelled = false;
    highlightToHtml(code, lang, readable)
      .then((html) => { if (!cancelled) setLoaded({ code, html }); })
      .catch(() => { /* drawn plain; the adapter logs it, retries and says when to redraw */ });
    return () => { cancelled = true; };
  }, [code, lang, enabled, readable, ready, tick]);

  if (!enabled) return null;
  return ready ?? (loaded?.code === code ? loaded.html : null);
}
