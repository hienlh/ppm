import { useCallback } from "react";
import { getView, setView } from "@/lib/tab-view-memory";

/** How long a restored view may take to grow tall enough (lazy renderer, images). */
const GIVE_UP_MS = 3000;
const USER_INPUT = ["wheel", "pointerdown", "keydown", "touchstart"] as const;

/**
 * Keeps the scroll position of the one scroller matching `selector` across unmounts.
 * The returned ref goes on a `display: contents` element around the view.
 */
export function useKeptScroll(tabId: string | undefined, key: string, selector: string) {
  return useCallback((root: HTMLElement | null) => {
    if (!root || !tabId) return;
    let wanted = getView<{ top: number; left: number }>(tabId, key);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const apply = () => {
      const el = wanted && root.querySelector<HTMLElement>(selector);
      if (!wanted || !el || el.clientHeight === 0) return;
      el.scrollTop = wanted.top;
      el.scrollLeft = wanted.left;
      if (el.scrollHeight - el.clientHeight >= wanted.top) done();
    };
    const observer = new MutationObserver(apply);
    const done = () => {
      wanted = undefined;
      clearTimeout(timer);
      observer.disconnect();
      root.removeEventListener("load", apply, true);
      for (const type of USER_INPUT) root.removeEventListener(type, done, true);
    };
    const onScroll = (e: Event) => {
      const el = e.target as HTMLElement;
      // While restoring, a short view reports a clamped position; a hidden one has no size.
      if (wanted || el.clientHeight === 0 || !el.matches(selector)) return;
      setView(tabId, key, { top: el.scrollTop, left: el.scrollLeft });
    };
    root.addEventListener("scroll", onScroll, true);
    if (wanted) {
      observer.observe(root, { subtree: true, childList: true, attributes: true });
      root.addEventListener("load", apply, true);
      for (const type of USER_INPUT) root.addEventListener(type, done, true);
      timer = setTimeout(done, GIVE_UP_MS);
      apply();
    }
    return () => { done(); root.removeEventListener("scroll", onScroll, true); };
  }, [tabId, key, selector]);
}
