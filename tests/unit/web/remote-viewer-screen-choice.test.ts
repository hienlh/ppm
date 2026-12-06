/**
 * Which Remote Desktop screen a device gets. The bug this pins: a Galaxy Z Fold opened flat is
 * tablet-wide, the old width test gave it the desktop screen, which only listens to a mouse, and
 * the person could not control the machine with a finger.
 */
import { describe, expect, it } from "bun:test";
import {
  chooseViewerScreen, choiceForScreen, isTouchPrimary, parseTouchInputMode, parseViewerScreenChoice,
} from "../../../src/web/remote-viewer/remote-viewer-screen-choice.ts";
import { remoteDesktopContainer } from "../../../src/web/components/remote-desktop/remote-desktop-container-choice.ts";

const FINGER = { maxTouchPoints: 10, coarsePointer: true, finePointer: false };
const MOUSE = { maxTouchPoints: 0, coarsePointer: false, finePointer: true };
const TOUCH_LAPTOP = { maxTouchPoints: 10, coarsePointer: false, finePointer: true };

describe("isTouchPrimary", () => {
  it("is true for a phone or an unfolded foldable, whose main pointer is a finger", () => {
    expect(isTouchPrimary(FINGER)).toBe(true);
  });
  it("is false for a mouse, and for a touch-screen laptop whose main pointer is its trackpad", () => {
    expect(isTouchPrimary(MOUSE)).toBe(false);
    expect(isTouchPrimary(TOUCH_LAPTOP)).toBe(false);
  });
  it("is false when a coarse pointer is reported with no touch points (no screen to touch)", () => {
    expect(isTouchPrimary({ maxTouchPoints: 0, coarsePointer: true, finePointer: false })).toBe(false);
  });
  it("is false once the browser reports a mouse as the main pointer", () => {
    expect(isTouchPrimary({ maxTouchPoints: 10, coarsePointer: true, finePointer: true })).toBe(false);
  });
});

describe("chooseViewerScreen", () => {
  it("gives the touch screen to a wide device driven by a finger (the unfolded Fold)", () => {
    expect(chooseViewerScreen({ phoneWidth: false, touchPrimary: true, choice: "auto" })).toBe("mobile");
  });
  it("gives the desktop screen to a wide device driven by a mouse", () => {
    expect(chooseViewerScreen({ phoneWidth: false, touchPrimary: false, choice: "auto" })).toBe("desktop");
  });
  it("always gives the touch screen below md, whatever was chosen: the desktop one does not fit", () => {
    for (const choice of ["auto", "touch", "desktop"] as const) {
      expect(chooseViewerScreen({ phoneWidth: true, touchPrimary: false, choice })).toBe("mobile");
    }
  });
  it("follows a hand choice at md and up", () => {
    expect(chooseViewerScreen({ phoneWidth: false, touchPrimary: true, choice: "desktop" })).toBe("desktop");
    expect(chooseViewerScreen({ phoneWidth: false, touchPrimary: false, choice: "touch" })).toBe("mobile");
  });
});

describe("choiceForScreen", () => {
  it("stores auto when the hand choice matches what the device picks anyway", () => {
    expect(choiceForScreen("mobile", true)).toBe("auto");
    expect(choiceForScreen("desktop", false)).toBe("auto");
  });
  it("stores the override when it differs", () => {
    expect(choiceForScreen("desktop", true)).toBe("desktop");
    expect(choiceForScreen("mobile", false)).toBe("touch");
  });
});

describe("stored values", () => {
  it("read anything unknown as the defaults (auto screen, Mouse mode)", () => {
    expect(parseViewerScreenChoice(undefined)).toBe("auto");
    expect(parseViewerScreenChoice("phone")).toBe("auto");
    expect(parseViewerScreenChoice("touch")).toBe("touch");
    expect(parseViewerScreenChoice("desktop")).toBe("desktop");
    expect(parseTouchInputMode(undefined)).toBe("mouse");
    expect(parseTouchInputMode("trackpad")).toBe("mouse");
    expect(parseTouchInputMode("touch")).toBe("touch");
  });
});

describe("remoteDesktopContainer", () => {
  it("opens the full-screen sheet on a wide touch device instead of a desktop window", () => {
    expect(remoteDesktopContainer({ phoneWidth: false, touchScreen: true, windowOpen: false })).toBe("sheet");
  });
  it("opens a window on a wide mouse device", () => {
    expect(remoteDesktopContainer({ phoneWidth: false, touchScreen: false, windowOpen: false })).toBe("new-window");
  });
  it("opens the sheet below md even if a window exists, because no window is drawn there", () => {
    expect(remoteDesktopContainer({ phoneWidth: true, touchScreen: true, windowOpen: true })).toBe("sheet");
  });
  it("focuses a mouse device's existing window rather than opening a second connection", () => {
    expect(remoteDesktopContainer({ phoneWidth: false, touchScreen: false, windowOpen: true })).toBe("focus-window");
  });
  it("takes a touch device to the sheet even over a window saved from before (it would vanish on a fold)", () => {
    expect(remoteDesktopContainer({ phoneWidth: false, touchScreen: true, windowOpen: true })).toBe("sheet");
  });
});
