/**
 * A Remote Desktop window frames another site's page that holds clicks while anything of PPM's
 * is drawn over it, so its grab strips must stay wholly outside the window. Measured as boxes
 * against a 400 x 300 window, for both pointer sizes.
 */
import { describe, expect, it } from "bun:test";
import { RESIZE_HANDLES } from "../../../src/web/components/floating-window/window-geometry";
import { MOUSE_SIZES, OUTSIDE_GRAB_KINDS, styleFor, TOUCH_SIZES } from "../../../src/web/components/floating-window/window-resize-handles";

const W = 400, H = 300;
function box(style: React.CSSProperties) {
  const n = (v: unknown) => (typeof v === "number" ? v : undefined);
  const left = n(style.left) ?? W - (n(style.right) ?? 0) - (n(style.width) ?? 0);
  const top = n(style.top) ?? H - (n(style.bottom) ?? 0) - (n(style.height) ?? 0);
  const right = n(style.width) !== undefined ? left + (style.width as number) : W - (n(style.right) ?? 0);
  const bottom = n(style.height) !== undefined ? top + (style.height as number) : H - (n(style.bottom) ?? 0);
  return { left, top, right, bottom };
}
const reachesInside = (b: ReturnType<typeof box>) => b.left < W && b.right > 0 && b.top < H && b.bottom > 0;

describe("window grab strips", () => {
  it("Remote Desktop keeps them outside", () => {
    expect(OUTSIDE_GRAB_KINDS.has("remote-desktop")).toBe(true);
  });

  for (const [name, sizes] of [["mouse", MOUSE_SIZES], ["touch", TOUCH_SIZES]] as const) {
    it(`outside: no strip reaches inside the window (${name})`, () => {
      for (const h of RESIZE_HANDLES) {
        const b = box(styleFor(h, sizes, true));
        expect({ h, inside: reachesInside(b) }).toEqual({ h, inside: false });
        expect(b.right - b.left).toBeGreaterThan(0);
        expect(b.bottom - b.top).toBeGreaterThan(0);
      }
    });

    it(`outside: the strips still touch the border all round (${name})`, () => {
      const touching = RESIZE_HANDLES.map((h) => box(styleFor(h, sizes, true)));
      // Every side is fully covered from end to end by its edge strip.
      expect(touching.some((b) => b.bottom === 0 && b.left <= 0 && b.right >= W)).toBe(true);
      expect(touching.some((b) => b.top === H && b.left <= 0 && b.right >= W)).toBe(true);
      expect(touching.some((b) => b.right === 0 && b.top <= 0 && b.bottom >= H)).toBe(true);
      expect(touching.some((b) => b.left === W && b.top <= 0 && b.bottom >= H)).toBe(true);
    });

    it(`other windows keep strips centred on the border (${name})`, () => {
      const e = box(styleFor("e", sizes));
      expect(e.left).toBe(W - sizes.edge / 2);
    });
  }
});
