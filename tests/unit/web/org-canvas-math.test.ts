/** Pan and zoom maths of the chart's canvas. */
import { describe, expect, it } from "bun:test";
import { clampScale, fitTransform, MAX_SCALE, MIN_SCALE, panBy, wheelFactor, zoomAt } from "../../../src/web/lib/org/org-canvas-math";

describe("fitTransform", () => {
  it("never magnifies past 100% and centres a small tree sideways", () => {
    expect(fitTransform({ w: 400, h: 200 }, { w: 1000, h: 600 }, 20)).toEqual({ scale: 1, x: 300, y: 20 });
  });

  it("shrinks a wide tree so all of it is in view", () => {
    const t = fitTransform({ w: 3000, h: 400 }, { w: 1000, h: 800 }, 20);
    expect(t.scale).toBeCloseTo(960 / 3000, 5);
    expect(t.x).toBeCloseTo(20, 5);
  });

  it("is limited by the height when the tree is tall", () => {
    expect(fitTransform({ w: 500, h: 2000 }, { w: 1000, h: 540 }, 20).scale).toBeCloseTo(500 / 2000, 5);
  });

  it("holds the minimum zoom for an enormous tree, and answers 100% for an unmeasured one", () => {
    expect(fitTransform({ w: 100000, h: 10 }, { w: 1000, h: 800 }).scale).toBe(MIN_SCALE);
    expect(fitTransform({ w: 0, h: 0 }, { w: 1000, h: 800 })).toEqual({ x: 0, y: 0, scale: 1 });
    expect(fitTransform({ w: 10, h: 10 }, { w: 0, h: 0 })).toEqual({ x: 0, y: 0, scale: 1 });
  });
});

describe("zoomAt", () => {
  it("keeps the content under the pointer where it is", () => {
    const t = { x: 40, y: 10, scale: 1 };
    const p = { x: 300, y: 200 };
    const z = zoomAt(t, 1.4, p);
    // The content point under `p` before: ((300-40)/1, (200-10)/1); after, it must map to `p` again.
    expect(z.x + 260 * z.scale).toBeCloseTo(p.x, 5);
    expect(z.y + 190 * z.scale).toBeCloseTo(p.y, 5);
    expect(z.scale).toBeCloseTo(1.4, 5);
  });

  it("stops at the limits and returns the same transform when nothing changes", () => {
    const max = { x: 0, y: 0, scale: MAX_SCALE };
    expect(zoomAt(max, 2, { x: 5, y: 5 })).toBe(max);
    expect(zoomAt({ x: 0, y: 0, scale: 1 }, 100, { x: 0, y: 0 }).scale).toBe(MAX_SCALE);
    expect(zoomAt({ x: 0, y: 0, scale: 1 }, 0.0001, { x: 0, y: 0 }).scale).toBe(MIN_SCALE);
  });
});

describe("panBy, clampScale, wheelFactor", () => {
  it("moves without changing the scale", () => {
    expect(panBy({ x: 1, y: 2, scale: 0.5 }, 10, -4)).toEqual({ x: 11, y: -2, scale: 0.5 });
  });
  it("clamps", () => {
    expect(clampScale(0)).toBe(MIN_SCALE);
    expect(clampScale(9)).toBe(MAX_SCALE);
    expect(clampScale(0.8)).toBe(0.8);
  });
  it("turns a wheel step into a smooth factor: up zooms in, down zooms out", () => {
    expect(wheelFactor(0)).toBe(1);
    expect(wheelFactor(-100)).toBeGreaterThan(1);
    expect(wheelFactor(100)).toBeLessThan(1);
  });
});
