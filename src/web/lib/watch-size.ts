/** One observer for everything drawn in a chat: it reports after layout, so reading a width in it forces none. */
let observer: ResizeObserver | null = null;
const watched = new WeakMap<Element, () => void>();

export function watchSize(el: Element, onSize: () => void): () => void {
  if (typeof ResizeObserver === "undefined") return () => {};
  observer ??= new ResizeObserver((entries) => entries.forEach((e) => watched.get(e.target)?.()));
  watched.set(el, onSize);
  observer.observe(el);
  return () => {
    observer?.unobserve(el);
    watched.delete(el);
  };
}
