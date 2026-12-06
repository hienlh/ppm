/**
 * The live input picture for `remote-viewer-screen-choice.ts`: the `md` breakpoint and what the
 * main pointer is, re-read whenever a media query flips or the window is resized — folding or
 * unfolding a phone, a mouse becoming the main pointer — so the viewer swaps screens in place,
 * on the same connection, without a reload.
 *
 * Kept free of PPM's stores: the console host's own page uses it too.
 */
import { useSyncExternalStore } from "react";
import {
  chooseViewerScreen, choiceForScreen, isTouchPrimary,
  type ViewerScreen, type ViewerScreenChoice,
} from "./remote-viewer-screen-choice";

/** Tailwind's `md` breakpoint, the width under which PPM is laid out for a phone. */
export const PHONE_WIDTH_QUERY = "(max-width: 767px)";
const COARSE_QUERY = "(pointer: coarse)";
const FINE_QUERY = "(pointer: fine)";

export interface ViewerInputState {
  phoneWidth: boolean;
  touchPrimary: boolean;
  /** Any touch screen at all, main pointer or not: whether the touch screen is worth offering. */
  hasTouch: boolean;
}

function matches(query: string): boolean {
  return typeof matchMedia === "function" && matchMedia(query).matches;
}

export function readViewerInputState(): ViewerInputState {
  const maxTouchPoints = typeof navigator !== "undefined" ? navigator.maxTouchPoints ?? 0 : 0;
  return {
    phoneWidth: matches(PHONE_WIDTH_QUERY),
    touchPrimary: isTouchPrimary({ maxTouchPoints, coarsePointer: matches(COARSE_QUERY), finePointer: matches(FINE_QUERY) }),
    hasTouch: maxTouchPoints > 0,
  };
}

/** The screen to show right now, for code outside React (opening the viewer). */
export function currentViewerScreen(choice: ViewerScreenChoice): ViewerScreen {
  const state = readViewerInputState();
  return chooseViewerScreen({ phoneWidth: state.phoneWidth, touchPrimary: state.touchPrimary, choice });
}

function subscribe(onChange: () => void): () => void {
  if (typeof window === "undefined") return () => {};
  const lists = typeof matchMedia === "function"
    ? [PHONE_WIDTH_QUERY, COARSE_QUERY, FINE_QUERY].map((q) => matchMedia(q))
    : [];
  for (const list of lists) list.addEventListener("change", onChange);
  // A resize as well: some browsers report a fold through the viewport alone, and
  // `maxTouchPoints` has no change event of its own.
  window.addEventListener("resize", onChange);
  return () => {
    for (const list of lists) list.removeEventListener("change", onChange);
    window.removeEventListener("resize", onChange);
  };
}

// A primitive snapshot: `useSyncExternalStore` compares with `Object.is`, so a fresh object per
// read would re-render forever.
function snapshot(): string {
  const s = readViewerInputState();
  return `${+s.phoneWidth}${+s.touchPrimary}${+s.hasTouch}`;
}

export function useViewerInputState(): ViewerInputState {
  const key = useSyncExternalStore(subscribe, snapshot, () => "000");
  return { phoneWidth: key[0] === "1", touchPrimary: key[1] === "1", hasTouch: key[2] === "1" };
}

export interface ViewerScreenSwitch {
  screen: ViewerScreen;
  phoneWidth: boolean;
  /** Offered on the touch screen when the desktop one would fit; absent otherwise. */
  switchToDesktop?: () => void;
  /** Offered on the desktop screen of a device that has a touch screen; absent otherwise. */
  switchToTouch?: () => void;
}

/**
 * The screen to show for `choice`, plus the two hand switches. A switch is offered only where
 * the other screen can work: the desktop screen does not fit a phone, and the touch screen
 * listens to touches alone, so it is no use on a machine without a touch screen.
 */
export function useViewerScreenSwitch(
  choice: ViewerScreenChoice,
  setChoice: ((choice: ViewerScreenChoice) => void) | undefined,
): ViewerScreenSwitch {
  const { phoneWidth, touchPrimary, hasTouch } = useViewerInputState();
  const screen = chooseViewerScreen({ phoneWidth, touchPrimary, choice });
  return {
    screen,
    phoneWidth,
    switchToDesktop: setChoice && screen === "mobile" && !phoneWidth
      ? () => setChoice(choiceForScreen("desktop", touchPrimary))
      : undefined,
    switchToTouch: setChoice && screen === "desktop" && hasTouch
      ? () => setChoice(choiceForScreen("mobile", touchPrimary))
      : undefined,
  };
}
