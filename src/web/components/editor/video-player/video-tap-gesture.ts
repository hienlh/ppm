/**
 * What a tap on the video picture means. iOS reports every tap as `click.detail === 1`, so a
 * double tap cannot be read from `detail` or `dblclick`: the player remembers the last tap itself
 * and asks these pure functions about the next one.
 */

export interface Tap { t: number; x: number; y: number }

/** A second tap this soon after the first, and this near it, is a double tap. */
export const DOUBLE_TAP_MS = 300;
export const DOUBLE_TAP_PX = 40;
/** A press that moved further than this, or lasted longer, is a drag or a hold, not a tap. */
export const TAP_SLOP_PX = 10;
export const TAP_MAX_MS = 500;
/** Seconds a double tap on the left or right of the picture jumps. */
export const DOUBLE_TAP_SEEK_SECONDS = 10;

export type TapZone = "left" | "center" | "right";

export function tapZone(x: number, width: number): TapZone {
  if (width <= 0) return "center";
  const f = x / width;
  return f < 1 / 3 ? "left" : f > 2 / 3 ? "right" : "center";
}

export function isDoubleTap(prev: Tap | null, next: Tap): boolean {
  if (!prev) return false;
  return next.t - prev.t <= DOUBLE_TAP_MS && Math.hypot(next.x - prev.x, next.y - prev.y) <= DOUBLE_TAP_PX;
}

/** Seconds to seek for a double tap in `zone`; 0 means "play or pause" (the middle). */
export function doubleTapSeek(zone: TapZone): number {
  return zone === "left" ? -DOUBLE_TAP_SEEK_SECONDS : zone === "right" ? DOUBLE_TAP_SEEK_SECONDS : 0;
}
