/**
 * Hiding a tab (or a minimised window) without making it forget where it was.
 *
 * `display: none` drops an iframe's scroll position, which the parent can neither read nor
 * put back. A tab holding `[data-keep-place]` therefore keeps its layout: `visibility` hides
 * it, `opacity` also hides descendants that set `visibility: visible`, and `inert` takes
 * clicks and focus away. Every other tab keeps `display: none`, which much of the app reads
 * (by size) as "not on screen".
 */
export function parkElement(el: HTMLElement, parked: boolean, keepLayout: boolean): void {
  const keep = parked && keepLayout;
  el.style.display = parked && !keep ? "none" : "";
  el.style.visibility = keep ? "hidden" : "";
  el.style.opacity = keep ? "0" : "";
  el.inert = keep;
  el.toggleAttribute("data-parked", parked);
}

/**
 * The same for a whole project, hidden behind the active one. On a phone its tabs stay in it,
 * so hiding the project is what would lose their place. A kept project leaves the flow, or
 * it would still take its share of the column.
 */
export function parkProject(el: HTMLElement, parked: boolean): void {
  // Only with a single tab on screen: a second one (a chat beside the preview) reads its size
  // to know it is hidden.
  const alone = el.querySelectorAll("[data-tab-pool-id]:not([data-parked])").length === 1;
  const keep = parked && alone && windowHoldsPlace(el);
  parkElement(el, parked, keep);
  el.style.position = keep ? "absolute" : "";
  el.style.inset = keep ? "0" : "";
}

export function holdsPlace(tab: Element): boolean {
  return tab.querySelector("[data-keep-place]") !== null;
}

/** A window counts only the tab it shows: a chat in front must still get `display: none`. */
export function windowHoldsPlace(frame: Element): boolean {
  return frame.querySelector("[data-tab-pool-id]:not([data-parked]) [data-keep-place]") !== null;
}
