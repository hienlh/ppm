/**
 * Keeps the reading spot when "Tool calls in chat" changes (ppm/313).
 *
 * The two looks draw the same call at very different heights, and a whole reply is one row, so
 * keeping the row's top (the reading anchor of `use-scroll-anchor-pin.ts`) lets the text being
 * read slide by hundreds of pixels. This remembers the first block or paragraph in view and puts
 * it back once the new look is laid out, or once a chat hidden during the switch (Settings on a
 * phone is a tab of its own) is shown again. Only a change of look does this, and a place still
 * waiting is dropped the moment something else moves the reader (`takePlace`).
 */
import { useEffect, useRef } from "react";
import { attrSelector, firstBelow, PLACE_TAKEN_EVENT } from "@/components/chat/scroll-row-anchor";
import { useSettingsStore } from "@/stores/settings-store";

/** The new look settles over several layouts (rows fold, highlight and measure). */
const SETTLE_MS = 600;
/** Scrolling has stopped: the place is read then, not on every frame of the way. */
const SCROLL_REST_MS = 150;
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

/** Whether something between `node` and its row cuts it off: a collapsed message, an open thought. */
function boxedIn(node: Element, row: Element): boolean {
  for (let box = node.parentElement; box && box !== row; box = box.parentElement) {
    if (box.scrollHeight > box.clientHeight + 1 && getComputedStyle(box).overflowY !== "visible") return true;
  }
  return false;
}

/**
 * The first block or paragraph starting in the upper half of the view, else the one the reader is
 * inside. Rows are in order but what a row holds need not be (a box hides text far below itself),
 * so the row is found first and only its visible parts are read.
 */
function placeAt(el: HTMLElement): Place | null {
  const top = el.getBoundingClientRect().top;
  const half = el.clientHeight / 2;
  const rows = el.querySelectorAll<HTMLElement>("[data-msg-id]");
  const first = firstBelow(rows, top);
  const at = (node: Element, offset: number): Place => ({ node, ref: node.getAttribute("data-tool-ref"), offset });
  let inside: Place | null = null;
  for (let i = first; i < rows.length && (i === first || rows[i]!.getBoundingClientRect().top - top <= half); i++) {
    const row = rows[i]!;
    for (const node of row.querySelectorAll(READABLE)) {
      const rect = node.getBoundingClientRect();
      if (!rect.height || boxedIn(node, row)) continue;
      const offset = rect.top - top;
      // A pixel over the edge is a place just put back, rounded by the browser: still in view.
      if (offset >= -1) return offset <= half ? at(node, offset) : inside;
      if (rect.bottom > top) inside = at(node, offset);
    }
  }
  return inside;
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
    let reading: ReturnType<typeof setTimeout> | undefined;
    let waiting = 0;
    let settled: ReturnType<typeof setTimeout> | undefined;
    const visible = () => el.clientHeight > 0;
    const read = () => (caller.current.following() ? null : placeAt(el));
    const onScroll = () => {
      clearTimeout(reading);
      reading = setTimeout(() => {
        if (visible() && !due) seen = read();
      }, SCROLL_REST_MS);
    };
    const release = () => {
      if (!due) return;
      clearTimeout(settled);
      settled = undefined;
      due = null;
      seen = read();
    };
    // A jump or the bottom button: the reader is meant to be somewhere else now.
    const forget = () => {
      clearTimeout(settled);
      settled = undefined;
      due = null;
      seen = null;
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
    el.addEventListener(PLACE_TAKEN_EVENT, forget);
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
      el.removeEventListener(PLACE_TAKEN_EVENT, forget);
      clearTimeout(settled);
      clearTimeout(reading);
      cancelAnimationFrame(waiting);
    };
  }, [el]);
}
