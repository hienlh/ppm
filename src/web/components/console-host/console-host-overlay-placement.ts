/**
 * Where PPM's toasts may go while the Console Host's page is framed on screen: the first corner
 * whose toast area does not reach the frame, starting with the app's own choice. Pure, so the
 * geometry is tested on its own; `console-host-frame-presence.ts` feeds it live rects.
 *
 * The toast area is an estimate of where sonner draws (2.x: 356px wide, 24px from the edges, full
 * width with 16px margins below 600px) and of how tall a short stack gets. A toast that still
 * lands on the frame is hidden one by one by the presence module, so the estimate only has to be
 * good enough to pick a corner, not exact.
 */

export type ToastPosition = "top-left" | "top-center" | "top-right" | "bottom-left" | "bottom-center" | "bottom-right";

export interface Box { left: number; top: number; right: number; bottom: number }

export const TOAST_WIDTH = 356;
export const TOAST_OFFSET = 24;
export const TOAST_FULL_WIDTH_BELOW = 600;
export const TOAST_MOBILE_OFFSET = 16;
/** A toast with a description plus the edges of the two stacked behind it. */
export const TOAST_AREA_HEIGHT = 180;

const ORDER: ToastPosition[] = ["bottom-left", "bottom-right", "top-right", "top-left", "bottom-center", "top-center"];

export function intersects(a: Box, b: Box): boolean {
  return a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
}

/** The box sonner's toasts occupy at `position` in a `vw` x `vh` viewport. */
export function toastArea(position: ToastPosition, vw: number, vh: number): Box {
  const fullWidth = vw < TOAST_FULL_WIDTH_BELOW;
  const offset = fullWidth ? TOAST_MOBILE_OFFSET : TOAST_OFFSET;
  const width = fullWidth ? Math.max(0, vw - 2 * offset) : TOAST_WIDTH;
  const left = fullWidth ? offset
    : position.endsWith("left") ? offset
    : position.endsWith("right") ? vw - offset - width
    : (vw - width) / 2;
  const top = position.startsWith("top") ? offset : vh - offset - TOAST_AREA_HEIGHT;
  return { left, top, right: left + width, bottom: top + TOAST_AREA_HEIGHT };
}

/** `base` when it is clear of every frame (or there are none), else the first clear corner, else `base`. */
export function toastPositionClearOf(base: ToastPosition, frames: readonly Box[], vw: number, vh: number): ToastPosition {
  if (frames.length === 0) return base;
  const clear = (p: ToastPosition) => !frames.some((f) => intersects(toastArea(p, vw, vh), f));
  return [base, ...ORDER.filter((p) => p !== base)].find(clear) ?? base;
}
