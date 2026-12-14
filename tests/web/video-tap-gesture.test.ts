/**
 * Touch gestures on the video picture. iOS reports every tap as `click.detail === 1`, so a double
 * tap cannot be read from `detail` or `dblclick`; the player keeps the last tap itself and asks
 * these pure functions what the next one means.
 */
import { describe, expect, it } from "bun:test";
import { DOUBLE_TAP_MS, doubleTapSeek, isDoubleTap, tapZone } from "../../src/web/components/editor/video-player/video-tap-gesture";

describe("tapZone", () => {
  it("splits the picture into left third, middle and right third", () => {
    expect(tapZone(10, 300)).toBe("left");
    expect(tapZone(150, 300)).toBe("center");
    expect(tapZone(290, 300)).toBe("right");
  });
  it("answers center for a picture with no width yet", () => {
    expect(tapZone(5, 0)).toBe("center");
  });
});

describe("isDoubleTap", () => {
  const first = { t: 1000, x: 100, y: 100 };
  it("is a second tap soon after and near the first", () => {
    expect(isDoubleTap(first, { t: 1000 + DOUBLE_TAP_MS - 1, x: 110, y: 95 })).toBe(true);
  });
  it("is not when the first tap is too old, too far away, or missing", () => {
    expect(isDoubleTap(first, { t: 1000 + DOUBLE_TAP_MS + 1, x: 100, y: 100 })).toBe(false);
    expect(isDoubleTap(first, { t: 1100, x: 220, y: 100 })).toBe(false);
    expect(isDoubleTap(null, { t: 1100, x: 100, y: 100 })).toBe(false);
  });
});

describe("doubleTapSeek", () => {
  it("jumps 10 s back on the left, 10 s forward on the right, and plays or pauses in the middle", () => {
    expect(doubleTapSeek("left")).toBe(-10);
    expect(doubleTapSeek("right")).toBe(10);
    expect(doubleTapSeek("center")).toBe(0);
  });
});
