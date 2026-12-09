/**
 * Which viewer screen to show — the touch one (`remote-viewer-mobile.tsx`: tap, pinch, the
 * Touch/Mouse toggle, the soft keyboard) or the desktop one (`remote-viewer-desktop.tsx`: mouse
 * and keyboard capture, the menu toolbar) — and why it is decided by the input rather than the
 * width.
 *
 * Width alone got it wrong on a foldable: a Galaxy Z Fold opened flat is as wide as a tablet, so a
 * width test showed the desktop screen, which only listens to a mouse, and the person had no way
 * to control the machine with their finger. So a device whose main pointer is a finger gets the
 * touch screen at any width. A narrow screen still always gets it too: the desktop screen does
 * not fit there, and PPM has no floating window below `md` to put it in.
 *
 * Pure: the hook in `use-remote-viewer-screen.ts` feeds it the live media queries.
 */
import type { RemoteDesktopInputMode } from "./remote-desktop-touch-gesture-tracker";

/** What the person chose on this device. `auto` follows the input; the other two override it. */
export type ViewerScreenChoice = "auto" | "touch" | "desktop";
export type ViewerScreen = "mobile" | "desktop";

/** What the browser says about how the device is driven. */
export interface InputEnvironment {
  /** `navigator.maxTouchPoints`: 0 on a device with no touch screen. */
  maxTouchPoints: number;
  /** `(pointer: coarse)`: the main pointer is a finger. */
  coarsePointer: boolean;
  /** `(pointer: fine)`: the main pointer is a mouse, trackpad or pen. */
  finePointer: boolean;
}

/** The main pointer is a finger. A mouse or pen that is merely attached (`any-pointer: fine`)
 *  does not change that; it only counts once the browser reports it as the main pointer. */
export function isTouchPrimary(env: InputEnvironment): boolean {
  return env.maxTouchPoints > 0 && env.coarsePointer && !env.finePointer;
}

export function chooseViewerScreen(input: {
  phoneWidth: boolean;
  touchPrimary: boolean;
  choice: ViewerScreenChoice;
}): ViewerScreen {
  if (input.phoneWidth) return "mobile";
  if (input.choice === "touch") return "mobile";
  if (input.choice === "desktop") return "desktop";
  return input.touchPrimary ? "mobile" : "desktop";
}

/** The choice to store when the person picks `screen` by hand: `auto` when that is what the
 *  device would pick anyway, so that plugging in a mouse later still switches by itself. */
export function choiceForScreen(screen: ViewerScreen, touchPrimary: boolean): ViewerScreenChoice {
  const automatic: ViewerScreen = touchPrimary ? "mobile" : "desktop";
  if (screen === automatic) return "auto";
  return screen === "mobile" ? "touch" : "desktop";
}

export function parseViewerScreenChoice(value: unknown): ViewerScreenChoice {
  return value === "touch" || value === "desktop" ? value : "auto";
}

/** The touch screen's Touch/Mouse toggle, read back from storage. Mouse (trackpad) is the default. */
export function parseTouchInputMode(value: unknown): RemoteDesktopInputMode {
  return value === "touch" ? "touch" : "mouse";
}
