/**
 * Keeps a list that follows its bottom at the bottom in the same frame its content grows.
 *
 * use-stick-to-bottom follows from a `requestAnimationFrame` after its ResizeObserver report, so
 * one frame is drawn with the content grown and the offset where it was. Growth below the view
 * costs nothing that frame (the new part is just out of sight), but growth above it moves
 * everything in view down for a frame and back: in the Assistant each page of older cards placed
 * above the reader flashed the stream to cards from days earlier, and a reconnect loads twenty such
 * pages one after the other. A ResizeObserver runs after layout and before paint, so moving the
 * offset there means the shifted frame is never drawn.
 *
 * Only while the list follows (`following`): away from the bottom the reading anchor keeps the
 * reader's row (`use-scroll-anchor-pin.ts`). Nothing is done while the container has no height (a
 * parked tab), and a shrink is left to the browser, which clamps the offset itself.
 */
export function followBottomBeforePaint(
  scroller: HTMLElement,
  content: Element,
  following: () => boolean,
  Observer: typeof ResizeObserver = ResizeObserver,
): () => void {
  let last: number | null = null;
  const ro = new Observer((entries) => {
    const height = entries[entries.length - 1]?.contentRect.height ?? 0;
    const grew = last !== null && height > last;
    last = height;
    if (!grew || scroller.clientHeight === 0 || !following()) return;
    const bottom = scroller.scrollHeight - scroller.clientHeight;
    if (scroller.scrollTop < bottom) scroller.scrollTop = bottom;
  });
  ro.observe(content);
  return () => ro.disconnect();
}
