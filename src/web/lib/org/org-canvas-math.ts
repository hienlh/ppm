/**
 * Pan and zoom for the chart's canvas. A transform maps content pixels to viewport pixels as
 * `translate(x, y) scale(scale)` with the origin at the content's top-left.
 */
export interface CanvasTransform { x: number; y: number; scale: number }
export interface Size { w: number; h: number }

export const MIN_SCALE = 0.25;
export const MAX_SCALE = 1.5;
export const ZOOM_STEP = 1.2;

export const clampScale = (s: number): number => Math.min(MAX_SCALE, Math.max(MIN_SCALE, s));

/** Everything in view, centred sideways and never magnified past 100%. */
export function fitTransform(content: Size, viewport: Size, pad = 24): CanvasTransform {
  if (content.w <= 0 || content.h <= 0 || viewport.w <= 0 || viewport.h <= 0) return { x: 0, y: 0, scale: 1 };
  const scale = clampScale(Math.min(1, (viewport.w - pad * 2) / content.w, (viewport.h - pad * 2) / content.h));
  return { x: (viewport.w - content.w * scale) / 2, y: pad, scale };
}

/** Zooms by `factor` keeping the content under `point` (viewport pixels) where it is. */
export function zoomAt(t: CanvasTransform, factor: number, point: { x: number; y: number }): CanvasTransform {
  const scale = clampScale(t.scale * factor);
  if (scale === t.scale) return t;
  const k = scale / t.scale;
  return { scale, x: point.x - (point.x - t.x) * k, y: point.y - (point.y - t.y) * k };
}

export const panBy = (t: CanvasTransform, dx: number, dy: number): CanvasTransform => ({ ...t, x: t.x + dx, y: t.y + dy });

/** The multiplier a ctrl/cmd-wheel step of `deltaY` stands for; smooth for a trackpad's small steps. */
export const wheelFactor = (deltaY: number): number => Math.exp(-deltaY * 0.0025);
