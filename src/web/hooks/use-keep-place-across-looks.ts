/**
 * Keeps the reading spot when "Tool calls in chat" changes (ppm/313).
 *
 * The two looks draw the same call at very different heights, and a whole reply is one row, so
 * keeping the row's top (the reading anchor of `use-scroll-anchor-pin.ts`) lets the text being
 * read slide by hundreds of pixels. This remembers the first block or paragraph in view and puts
 * it back once the new look is laid out, or once a chat hidden during the switch (Settings on a
 * phone is a tab of its own) is shown again. Only a change of look does this.
 */
import { useEffect, useRef } from "react";
import { attrSelector } from "@/components/chat/scroll-row-anchor";
import { useSettingsStore } from "@/stores/settings-store";

/** The new look settles over several layouts (rows fold, highlight and measure). */
const SETTLE_MS = 600;
/** The reader taking over. */
const TAKEOVER = ["wheel", "touchstart", "pointerdown", "keydown"] as const;

/** What can be read: a tool call in either look, and a piece of an answer. */
const READABLE = "[data-tool-ref], .md-chat > *";

interface Place {
  node: Element;
  /** A call is drawn as another element in the other look, so it is found again by its id. */
  ref: string | null;
  /** Distance from the scroller's top to the node's top. */
  offset: number;
}

function placeAt(el: HTMLElement): Place | null {
  const top = el.getBoundingClientRect().top;
  const found = el.querySelectorAll(READABLE);
  // In document order the tops never go down, so the first one in view is found by halving.
  let lo = 0;
  let hi = found.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    // A pixel over the edge is a place just put back, rounded by the browser: still in view.
    if (found[mid]!.getBoundingClientRect().top >= top - 1) hi = mid;
    else lo = mid + 1;
  }
  let node = found[lo];
  // Nothing starts in the upper half: the reader is inside the one above.
  if (!node || node.getBoundingClientRect().top - top > el.clientHeight / 2) node = found[lo - 1] ?? node;
  if (!node) return null;
  return { node, ref: node.getAttribute("data-tool-ref"), offset: node.getBoundingClientRect().top - top };
}

function restorePlace(el: HTMLElement, place: Place): void {
  const node = place.ref ? el.querySelector(attrSelector("data-tool-ref", place.ref)) : place.node;
  if (!node?.isConnected) return;
  const rect = node.getBoundingClientRect();
  // A block read from its middle can be shorter in the other look: keep part of it in view.
  const offset = Math.max(place.offset, Math.min(0, 24 - rect.height));
  const drift = rect.top - el.getBoundingClientRect().top - offset;
  if (Math.abs(drift) >= 1) el.scrollTop += drift;
}

/**
 * `following` says the list is following its bottom (its follower owns the position then);
 * `onKept` hears that the position was moved to keep the place.
 */
export function useKeepPlaceAcrossLooks(el: HTMLElement | null, following: () => boolean, onKept: () => void): void {
  // Read through a ref: rebuilding on a new function would drop a place waiting to be put back.
  const caller = useRef({ following, onKept });
  caller.current = { following, onKept };
  useEffect(() => {
    if (!el) return;
    /** The place at the last scroll: all there is for a chat hidden at the moment of the switch. */
    let seen: Place | null = null;
    let due: Place | null = null;
    let reading = 0;
    let waiting = 0;
    let settled: ReturnType<typeof setTimeout> | undefined;
    const visible = () => el.clientHeight > 0;
    const read = () => (caller.current.following() ? null : placeAt(el));
    const onScroll = () => {
      reading ||= requestAnimationFrame(() => {
        reading = 0;
        if (visible() && !due) seen = read();
      });
    };
    const release = () => {
      if (!due) return;
      clearTimeout(settled);
      settled = undefined;
      due = null;
      seen = read();
    };
    const restore = () => {
      if (!due || !visible()) return;
      restorePlace(el, due);
      caller.current.onKept();
      settled ??= setTimeout(release, SETTLE_MS);
    };
    // Made after the reading anchor's observer, so this one has the last word in a layout.
    const sizes = new ResizeObserver(restore);
    sizes.observe(el);
    if (el.firstElementChild) sizes.observe(el.firstElementChild);
    el.addEventListener("scroll", onScroll, { passive: true });
    for (const type of TAKEOVER) el.addEventListener(type, release, { passive: true });
    const unsubscribe = useSettingsStore.subscribe((now, before) => {
      if (now.shellCommandStyle === before.shellCommandStyle) return;
      clearTimeout(settled);
      settled = undefined;
      // The new look is not drawn yet: the last moment the old one can be measured.
      due = visible() ? read() : seen;
      // A chat with no call in it changes no size, and the place must not wait for a later change.
      cancelAnimationFrame(waiting);
      waiting = requestAnimationFrame(() => { waiting = requestAnimationFrame(restore); });
    });
    return () => {
      unsubscribe();
      sizes.disconnect();
      el.removeEventListener("scroll", onScroll);
      for (const type of TAKEOVER) el.removeEventListener(type, release);
      clearTimeout(settled);
      cancelAnimationFrame(reading);
      cancelAnimationFrame(waiting);
    };
  }, [el]);
}
