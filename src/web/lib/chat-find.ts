/**
 * Find in chat (ppm/152, Claude Code 2.1.346's "Find in session"): every match of a query in the
 * text a chat has drawn, marked with the CSS Custom Highlight API so React's DOM is never touched.
 * Matches are listed newest first (ppm/204). Only what is rendered is searched: older pages not loaded
 * yet, and folded tool output, are not — the bar opens older pages itself while stepping.
 */

/** At most this many matches are marked: a one-letter query in a long chat would mark thousands. */
export const MAX_FIND_MATCHES = 2000;

export const FIND_HIGHLIGHT = "ppm-chat-find";
export const FIND_CURRENT_HIGHLIGHT = "ppm-chat-find-current";

/** Never searched: the find bar itself, and anything a person types into. */
const SKIP = "[data-chat-find-bar], script, style, textarea, input";

/** How the loop that opens older history while stepping paces itself (a test shortens the wait). */
export const findTuning = {
  /** The longest a page is waited for after `loadMore` returns: it may return before the page lands. */
  pageWaitMs: 2000,
  /** The longest a load the transcript started itself is waited for before asking anyway. */
  loadingWaitMs: 30000,
  /** Pages opened by one Enter before the bar says "Keep searching older". */
  maxPagesPerStep: 10,
};

/** The id of the first message row drawn: it changes when a page of older history lands above it. */
export function topRowId(root: Element): string | null {
  return root.querySelector("[data-msg-id]")?.getAttribute("data-msg-id") ?? null;
}

/** Every match of `query` in the text under `root`, case-insensitive, newest (last in the document) first. */
export function findRanges(root: Element, query: string, max = MAX_FIND_MATCHES): Range[] {
  const needle = query.toLocaleLowerCase();
  if (!needle.trim()) return [];
  const doc = root.ownerDocument;
  const skipped = new Map<Element, boolean>();
  const isSkipped = (el: Element | null): boolean => {
    if (!el) return false;
    const known = skipped.get(el);
    if (known !== undefined) return known;
    const skip = !!el.closest(SKIP);
    skipped.set(el, skip);
    return skip;
  };
  const walker = doc.createTreeWalker(root, 4 /* NodeFilter.SHOW_TEXT */);
  const out: Range[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node.nodeValue ?? "";
    if (text.length < needle.length || isSkipped(node.parentElement)) continue;
    const hay = text.toLocaleLowerCase();
    for (let at = hay.indexOf(needle); at >= 0; at = hay.indexOf(needle, at + needle.length)) {
      const range = doc.createRange();
      range.setStart(node, at);
      range.setEnd(node, at + needle.length);
      out.push(range);
    }
    // Keep the newest `max` (the cap drops the oldest), without holding every match of a one-letter query.
    if (out.length > max * 2) out.splice(0, out.length - max);
  }
  if (out.length > max) out.splice(0, out.length - max);
  return out.reverse();
}

/** The next index after a step (+1 = older, -1 = newer); it stops at both ends, it does not wrap. */
export function stepIndex(index: number, count: number, delta: 1 | -1): number {
  if (count === 0) return -1;
  if (index < 0) return 0;
  return Math.min(count - 1, Math.max(0, index + delta));
}

/** "3 of 12", "No results", or "2,000+ matches" when the cap was hit. */
export function findCountLabel(index: number, count: number, capped: boolean): string {
  if (count === 0) return "No results";
  const total = `${count.toLocaleString("en-US")}${capped ? "+" : ""}`;
  return index < 0 ? `${total} ${count === 1 ? "match" : "matches"}` : `${(index + 1).toLocaleString("en-US")} of ${total}`;
}

interface HighlightRegistry { set(name: string, value: unknown): void; delete(name: string): void }
type HighlightCtor = new (...ranges: Range[]) => unknown;

function registry(): { highlights: HighlightRegistry; Highlight: HighlightCtor } | null {
  const css = (globalThis as { CSS?: { highlights?: HighlightRegistry } }).CSS;
  const Highlight = (globalThis as { Highlight?: HighlightCtor }).Highlight;
  return css?.highlights && Highlight ? { highlights: css.highlights, Highlight } : null;
}

/** Whether this browser can mark matches (Chrome 105, Safari 17.2, Firefox 140). */
export function canHighlight(): boolean {
  return registry() !== null;
}

/** Mark every match and the current one; with no ranges, clear both. */
export function paintMatches(ranges: readonly Range[], current: number): void {
  const r = registry();
  if (!r) return;
  if (ranges.length === 0) {
    r.highlights.delete(FIND_HIGHLIGHT);
    r.highlights.delete(FIND_CURRENT_HIGHLIGHT);
    return;
  }
  r.highlights.set(FIND_HIGHLIGHT, new r.Highlight(...ranges.filter((_, i) => i !== current)));
  if (current >= 0 && ranges[current]) r.highlights.set(FIND_CURRENT_HIGHLIGHT, new r.Highlight(ranges[current]!));
  else r.highlights.delete(FIND_CURRENT_HIGHLIGHT);
}
