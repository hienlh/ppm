/**
 * Opens the Remote Desktop viewer: a floating window on desktop, the full-screen sheet below `md`
 * (`WindowLayer` renders nothing there — same split `open-explorer.ts` makes for the file
 * explorer) and on any device driven by a finger, whatever its width. A foldable opened flat is
 * tablet-wide, and a floating window there both looks wrong and disappears with the window layer
 * the moment the phone is folded, taking the session with it; the sheet is mounted at every
 * width, so it survives a fold.
 *
 * There is one host to control and it takes one session, so a second call focuses the existing
 * window instead of opening another, and opening the sheet closes any Remote Desktop window (one
 * saved from before would otherwise keep a touch device out of the sheet); the sheet is a
 * singleton already.
 */
import { useCallback } from "react";
import { useWindowStore } from "@/components/floating-window/window-store";
import { isMobileDevice } from "@/hooks/use-is-mobile";
import { useSettingsStore } from "@/stores/settings-store";
import { currentViewerScreen } from "@/remote-viewer/use-remote-viewer-screen";
import { useRemoteDesktopMobileOpenState } from "./use-remote-desktop-mobile-open-state";
import { remoteDesktopContainer } from "./remote-desktop-container-choice";

export function useOpenRemoteDesktop(): () => void {
  const openWindow = useWindowStore((s) => s.open);
  const focusWindow = useWindowStore((s) => s.focus);
  const closeWindow = useWindowStore((s) => s.close);
  const openMobileSheet = useRemoteDesktopMobileOpenState((s) => s.open);

  return useCallback(() => {
    const windows = Object.values(useWindowStore.getState().windows).filter((w) => w.kind === "remote-desktop");
    const where = remoteDesktopContainer({
      phoneWidth: isMobileDevice(),
      touchScreen: currentViewerScreen(useSettingsStore.getState().remoteDesktopViewerScreen) === "mobile",
      windowOpen: windows.length > 0,
    });
    if (where === "sheet") {
      // The host takes one session: a window left open would compete with the sheet for it.
      for (const w of windows) closeWindow(w.id);
      openMobileSheet();
    } else if (where === "focus-window") focusWindow(windows[0]!.id);
    else openWindow("remote-desktop");
  }, [openWindow, focusWindow, closeWindow, openMobileSheet]);
}
