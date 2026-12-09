/**
 * The web browser's input coalescer (ppm/90): one wheel and one mouse move per frame at most,
 * wheels summed, moves at their last position, and nothing overtaking what was sent before it.
 */
import { expect, it } from "bun:test";
import { createInputCoalescer } from "../../src/web/lib/web-browser/input-coalescer";
import type { WebBrowserClientMessage } from "../../src/shared/web-browser-protocol";

function harness() {
  const sent: WebBrowserClientMessage[] = [];
  const frames: Array<() => void> = [];
  const c = createInputCoalescer((m) => sent.push(m), (cb) => frames.push(cb), () => { frames.length = 0; });
  const tick = () => { const run = frames.splice(0); for (const f of run) f(); };
  return { sent, frames, c, tick };
}
const wheel = (dy: number, xFrac = 0.5) => ({ type: "wheel" as const, xFrac, yFrac: 0.5, dx: 0, dy });
const move = (xFrac: number) => ({ type: "pointer" as const, xFrac, yFrac: 0.5, button: "none" as const, down: null });

it("sums the wheels of one frame and sends them on the frame", () => {
  const h = harness();
  h.c.later(wheel(40, 0.1));
  h.c.later(wheel(40, 0.2));
  h.c.later(wheel(-10, 0.3));
  expect(h.sent).toEqual([]);
  expect(h.frames.length).toBe(1);
  h.tick();
  expect(h.sent).toEqual([{ type: "wheel", xFrac: 0.3, yFrac: 0.5, dx: 0, dy: 70 }]);
});

it("keeps only the last mouse move of a frame", () => {
  const h = harness();
  for (let i = 1; i <= 5; i++) h.c.later(move(i / 10));
  h.tick();
  expect(h.sent).toEqual([move(0.5)]);
});

it("sends what is waiting before a click or a key", () => {
  const h = harness();
  h.c.later(move(0.1));
  h.c.later(move(0.2));
  h.c.now({ type: "pointer", xFrac: 0.2, yFrac: 0.5, button: "left", down: true, clickCount: 1 });
  h.c.later(wheel(10));
  h.c.later(move(0.3));
  h.c.now({ type: "text", text: "a" });
  h.tick();
  expect(h.sent.map((m) => m.type === "pointer" ? `${m.down === null ? "move" : "down"}${m.xFrac}` : m.type === "wheel" ? `wheel${m.dy}` : m.type))
    .toEqual(["move0.2", "down0.2", "move0.3", "wheel10", "text"]);
  expect(h.frames.length).toBe(0);
});

it("flush sends what is waiting and a later frame sends nothing twice", () => {
  const h = harness();
  h.c.later(wheel(5));
  h.c.flush();
  h.tick();
  expect(h.sent).toEqual([wheel(5)]);
});

it("scrolling while the mouse moves sends one wheel and one move per frame", () => {
  const h = harness();
  for (let i = 1; i <= 10; i++) { h.c.later(wheel(10)); h.c.later(move(i / 100)); }
  expect(h.sent).toEqual([]);
  h.tick();
  expect(h.sent).toEqual([move(0.1), wheel(100)]);
});

it("keeps a summed wheel within the server's bound", () => {
  const h = harness();
  for (let i = 0; i < 5; i++) h.c.later(wheel(4000));
  h.c.later(wheel(-30000));
  h.tick();
  expect(h.sent).toEqual([wheel(-10000)]);
  h.c.later(wheel(25000));
  h.tick();
  expect(h.sent.at(-1)).toEqual(wheel(10000));
});
