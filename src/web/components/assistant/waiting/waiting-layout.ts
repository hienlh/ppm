/**
 * How the "Waiting on you" window lays itself out, by the width of its OWN box, never the viewport and never
 * `useIsMobile()`: it is a floating window the user drags to any size, a tab in a narrow panel of a split screen, or the
 * whole screen of a phone, and a narrow panel on a wide monitor is not a phone.
 *
 *   narrow  under 40rem  one column: the list, then a request with a Back button
 *   medium  40rem–60rem  a collapsed sidebar (a rail of kind tiles that opens as the full list) beside the request
 *   wide    60rem and up the list and the request side by side
 *
 * The same 40rem is the `@[40rem]/win:` break the window's components use for their own details (key caps, paddings, a
 * row of buttons that stacks), so the JS layout and the CSS can never disagree about what "narrow" is.
 */
export type WaitingLayout = "narrow" | "medium" | "wide";

/** The container-query break between narrow and the rest, in rem (`@[40rem]/win:` in a class). */
export const WAITING_NARROW_REM = 40;
export const WAITING_WIDE_REM = 60;

/** The layout for a window `width` px wide. An unmeasured box (no layout engine, not yet laid out) counts as wide. */
export function waitingLayout(width: number | null | undefined, remPx = 16): WaitingLayout {
  if (!width || !Number.isFinite(width) || width <= 0) return "wide";
  if (width < WAITING_NARROW_REM * remPx) return "narrow";
  return width < WAITING_WIDE_REM * remPx ? "medium" : "wide";
}
