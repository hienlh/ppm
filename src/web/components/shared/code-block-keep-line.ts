/**
 * Keeps the line being read in place when a long code block is wrapped or unwrapped (ppm/298).
 *
 * With the block's bar stuck, every line above the reader is re-laid too, and the chat's scrollers
 * opt out of the browser's scroll anchoring, so the view jumped by hundreds of pixels.
 */
import { firstBelow } from "@/components/chat/scroll-row-anchor";
import { scrollParent } from "@/lib/reveal-in-scroll-list";

/**
 * Sent to the scroller itself (it does not bubble) once a block has put the reader's line back, so
 * what keeps a place or follows the bottom there takes this one. `detail` is true when that left
 * the view farther from the bottom than the change found it.
 */
export const READER_HELD_EVENT = "ppm:reader-held";

type Line = Pick<Element, "getBoundingClientRect" | "getClientRects">;

/** The block's logical lines as they are drawn now: coloured, a diff, or one plain text node. */
function linesOf(pre: HTMLElement): ArrayLike<Line> {
  const spans = pre.querySelectorAll(".line, .code-line");
  if (spans.length > 0) return spans;
  const text = (pre.querySelector("code") ?? pre).firstChild;
  if (!text || text.nodeType !== 3) return [];
  const lines: Range[] = [];
  const value = text.textContent ?? "";
  for (let at = 0; at < value.length; at = value.indexOf("\n", at) + 1 || value.length) {
    // The whole line, so its box covers every row it wraps to; an empty line is its own newline.
    const end = value.indexOf("\n", at);
    const range = document.createRange();
    range.setStart(text, at);
    range.setEnd(text, end === at ? at + 1 : end < 0 ? value.length : end);
    lines.push(range);
  }
  return lines;
}

/**
 * Call before the block changes; the function answered, run once the change is laid out, scrolls the
 * line back. Null when nothing above the reader can move.
 */
export function holdReadingLine(block: HTMLElement): (() => void) | null {
  const scroller = scrollParent(block);
  const bar = block.querySelector(":scope > .code-block-bar");
  const body = block.querySelector<HTMLElement>(":scope > .code-block-body");
  const pre = body?.querySelector("pre");
  if (!scroller || !bar || !body || !pre) return null;
  // Only while the bar is stuck: with the block's top in view its first lines stay where they are.
  if (block.getBoundingClientRect().top >= scroller.getBoundingClientRect().top) return null;
  // A folded block keeps its height, and its lines are clipped inside it.
  if (pre.scrollHeight > pre.clientHeight + 1) return null;

  const toBottom = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
  // A chat that is following can be a paragraph behind at this moment, so the change is judged by
  // what it adds to this, not by whether the view is at the bottom.
  const wasToBottom = toBottom();
  const edge = bar.getBoundingClientRect().bottom;
  const lines = linesOf(pre);
  const index = firstBelow(lines, edge);
  const line = lines[index];
  // Past the last line (on "Show less", a command's output): what follows the code stays put.
  let place = () => body.getBoundingClientRect().bottom;
  let want = place();
  if (line) {
    place = () => linesOf(pre)[index]?.getBoundingClientRect().top ?? want;
    want = place();
    const rowHeight = parseFloat(getComputedStyle(pre).lineHeight) || 20;
    // Above and below the text inside its row.
    const lead = Math.max(0, (rowHeight - (line.getClientRects()[0]?.height ?? rowHeight)) / 2);
    // A row or more of this line is already under the bar (a wrapped line, read further down): one
    // row of it could be left after unwrapping, so it starts just below the bar.
    if (edge - (want - lead) >= rowHeight - 1) want = edge + lead;
  }
  return () => {
    const drift = place() - want;
    if (Math.abs(drift) >= 0.5) scroller.scrollTop += drift;
    scroller.dispatchEvent(new CustomEvent(READER_HELD_EVENT, { detail: toBottom() > wasToBottom + 1 }));
  };
}
