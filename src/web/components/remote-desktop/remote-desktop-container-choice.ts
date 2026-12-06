/**
 * Where PPM opens its Remote Desktop viewer: the full-screen sheet or a floating window.
 * Pure, so it can be tested without the window and settings stores
 * (`open-remote-desktop.ts` reads those and calls this).
 */
export type RemoteDesktopContainer = "sheet" | "focus-window" | "new-window";

export function remoteDesktopContainer(input: {
  /** Below `md`: the window layer renders nothing, so only the sheet can show the viewer. */
  phoneWidth: boolean;
  /** The touch screen is the one to show (`currentViewerScreen(...) === "mobile"`). */
  touchScreen: boolean;
  /** A Remote Desktop window already exists (opened earlier, or restored after a reload). */
  windowOpen: boolean;
}): RemoteDesktopContainer {
  if (input.phoneWidth) return "sheet";
  // A touch device gets the sheet even over a window saved from before: the window layer goes
  // away when a foldable is folded, and the session with it. The caller closes such a window,
  // because the host takes one session at a time and a second viewer would evict the first.
  if (input.touchScreen) return "sheet";
  return input.windowOpen ? "focus-window" : "new-window";
}
