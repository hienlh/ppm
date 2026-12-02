/**
 * While the Console Host's page is shown in a frame, nothing of PPM may paint over it. Chromium's
 * IntersectionObserver v2, which the viewer's click guard relies on, calls a cross-origin frame
 * covered as a whole when anything of the embedding page is drawn over any part of it — the BETA
 * ribbon's corner, a toast, a tooltip, another window — and every click is then held back.
 *
 * So the box marks `<html data-console-host-frame>` for as long as a frame is on screen, and
 * `globals.css` hides PPM's own floating chrome (ribbon, device badge, toasts, tooltips) and keeps
 * the Remote Desktop window above other windows while the mark is there. A count rather than a
 * flag: the desktop window and the phone sheet could both hold a frame for a moment.
 */
import { useEffect } from "react";

export const CONSOLE_HOST_FRAME_ATTR = "data-console-host-frame";

let shown = 0;

function apply(): void {
  if (typeof document === "undefined") return;
  if (shown > 0) document.documentElement.setAttribute(CONSOLE_HOST_FRAME_ATTR, "");
  else document.documentElement.removeAttribute(CONSOLE_HOST_FRAME_ATTR);
}

/** Holds the mark while `active` is true and the component is mounted. */
export function useConsoleHostFrameMark(active: boolean): void {
  useEffect(() => {
    if (!active) return;
    shown++;
    apply();
    return () => {
      shown = Math.max(0, shown - 1);
      apply();
    };
  }, [active]);
}

/** For tests. */
export function consoleHostFrameMarkCount(): number {
  return shown;
}
