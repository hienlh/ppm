/**
 * Sends at most one wheel and one mouse move per animation frame: wheels that arrive within a frame
 * are summed, moves keep the last position. A 120 Hz trackpad or screen otherwise sends twice what
 * Chrome takes (it answers each wheel or move after about one vsync), ppm/90. Every other message
 * first sends what is waiting, so a click or a key never overtakes the move or wheel before it.
 */
import type { WebBrowserClientMessage } from "../../../shared/web-browser-protocol";

type Wheel = Extract<WebBrowserClientMessage, { type: "wheel" }>;
type Pointer = Extract<WebBrowserClientMessage, { type: "pointer" }>;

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
  let pending: Wheel | Pointer | null = null;
  let frame = 0;
  const flush = () => {
    if (frame) cancel(frame);
    frame = 0;
    const m = pending;
    pending = null;
    if (m) send(m);
  };
  return {
    later(msg) {
      if (pending?.type === "wheel" && msg.type === "wheel") {
        pending = { ...msg, dx: pending.dx + msg.dx, dy: pending.dy + msg.dy };
      } else {
        if (pending && pending.type !== msg.type) flush();
        pending = msg;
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
