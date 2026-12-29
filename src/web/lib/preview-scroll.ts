/** The HTML preview's scroll position, kept across reloads of its sandboxed frame. */
import { getView, setView } from "./tab-view-memory";

export interface Point { x: number; y: number }

/** How long after a restore a smaller position is taken for its echo, not for the reader. */
const ECHO_MS = 500;

interface Kept { at?: Point; sentAt: number; moved: boolean }

export function previewScroll(tabId: string, file: string) {
  const key = `html\n${file}`;
  const read = () => {
    let kept = getView<Kept>(tabId, key);
    if (!kept) setView(tabId, key, (kept = { sentAt: -Infinity, moved: false }));
    return kept;
  };
  return {
    /** A `scroll` from the page. A frame with no size is not the reader scrolling. */
    record(at: Point, visible: boolean, now = performance.now()): void {
      if (!visible) return;
      const kept = read();
      // A page still short when restored answers with the clamped position.
      if (kept.at && now - kept.sentAt < ECHO_MS && (at.y < kept.at.y || at.x < kept.at.x)) return;
      kept.at = at;
      kept.moved = true;
    },
    /** What a new document should be scrolled to. */
    restore(now = performance.now()): Point | null {
      const kept = read();
      kept.moved = false;
      if (!kept.at || (!kept.at.x && !kept.at.y)) return null;
      kept.sentAt = now;
      return kept.at;
    },
    /** Once more when the page has finished loading, unless the reader has scrolled since. */
    again(now = performance.now()): Point | null {
      return read().moved ? null : this.restore(now);
    },
  };
}
