/**
 * Sends at most one wheel and one mouse move per animation frame: wheels that arrive within a frame
 * are summed, moves keep the last position. A 120 Hz trackpad or screen otherwise sends twice what
 * Chrome takes (it answers each wheel or move after about one vsync), ppm/90. Every other message
 * first sends what is waiting, so a click or a key never overtakes the move or wheel before it.
 */
import type { WebBrowserClientMessage } from "../../../shared/web-browser-protocol";

type Wheel = Extract<WebBrowserClientMessage, { type: "wheel" }>;
type Pointer = Extract<WebBrowserClientMessage, { type: "pointer" }>;

/** The server's bound on a wheel delta (`protocol.rs` refuses the whole message past it). */
const WHEEL_LIMIT = 10_000;
const clampDelta = (v: number) => Math.max(-WHEEL_LIMIT, Math.min(WHEEL_LIMIT, v));

export interface InputCoalescer {
  /** A wheel or a mouse move (`pointer` with `down: null`): sent on the next frame, merged. */
  later(msg: Wheel | Pointer): void;
  /** Anything else: what is waiting goes first, then this. */
  now(msg: WebBrowserClientMessage): void;
  /** Sends what is waiting and stops the frame callback. */
  flush(): void;
}

export function createInputCoalescer(
  send: (msg: WebBrowserClientMessage) => void,
  schedule: (cb: () => void) => number = (cb) => requestAnimationFrame(cb),
  cancel: (id: number) => void = (id) => cancelAnimationFrame(id),
): InputCoalescer {
  // One slot per kind, so scrolling while the mouse moves still sends one of each per frame. Each
  // wheel carries its own position, so the two are independent; the move goes first.
  let move: Pointer | null = null;
  let wheel: Wheel | null = null;
  let frame = 0;
  const flush = () => {
    if (frame) cancel(frame);
    frame = 0;
    const m = move, w = wheel;
    move = null;
    wheel = null;
    if (m) send(m);
    if (w) send(w);
  };
  return {
    later(msg) {
      if (msg.type === "wheel") {
        wheel = wheel
          ? { ...msg, dx: clampDelta(wheel.dx + msg.dx), dy: clampDelta(wheel.dy + msg.dy) }
          : { ...msg, dx: clampDelta(msg.dx), dy: clampDelta(msg.dy) };
      } else {
        move = msg;
      }
      if (!frame) frame = schedule(() => { frame = 0; flush(); });
    },
    now(msg) {
      flush();
      send(msg);
    },
    flush,
  };
}
