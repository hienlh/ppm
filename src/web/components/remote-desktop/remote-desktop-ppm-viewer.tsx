/**
 * PPM's viewer: the shared touch screen (`RemoteViewerMobile`) or desktop screen
 * (`RemoteViewerDesktop`) over PPM's own connection (`use-remote-desktop-connection`: nonce,
 * WebSocket or WebRTC, ping), settings and `/capabilities`.
 *
 * Which screen is decided by how the device is driven, not by its width
 * (`useViewerScreenSwitch`): a foldable opened flat is tablet-wide but still driven by a finger.
 * Both screens hang off the one connection held here, so folding or unfolding, a mouse becoming
 * the main pointer, or a switch by hand swaps the screen without dropping the session.
 *
 * Hosted by the floating window (`remote-desktop-window-content.tsx`) and by the full-screen
 * sheet (`remote-desktop-mobile-sheet.tsx`). The sheet has no window chrome, so the desktop
 * screen gets a close button of its own there.
 */
import { useMemo, useRef } from "react";
import { X } from "@/lib/icons";
import { RemoteViewerDesktop } from "@/remote-viewer/remote-viewer-desktop";
import { RemoteViewerMobile } from "@/remote-viewer/remote-viewer-mobile";
import { useViewerScreenSwitch } from "@/remote-viewer/use-remote-viewer-screen";
import { useRemoteDesktopConnection } from "./use-remote-desktop-connection";
import { usePictureProof } from "./use-picture-proof";
import { useRemoteDesktopDisplayChoice } from "./use-remote-desktop-display-choice";
import { usePpmRemoteViewerHost, usePpmRemoteViewerSettings } from "./use-ppm-remote-viewer-inputs";

export interface PpmRemoteViewerProps {
  onClose: () => void;
  container: "window" | "sheet";
  /** Opens the admin door; given only while the Console Host is on (`remote-desktop-doors.tsx`). */
  onUnlockAdmin?: () => void;
}

export function PpmRemoteViewer({ onClose, container, onUnlockAdmin }: PpmRemoteViewerProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const display = useRemoteDesktopDisplayChoice();
  const connection = useRemoteDesktopConnection(canvasRef, { displayId: display.displayId });
  // A picture that keeps coming is what confirms the Windows safety net (the gate does the call).
  usePictureProof(connection.connState === "streaming", connection.getFrameCount);
  const settings = usePpmRemoteViewerSettings();
  const ppmHost = usePpmRemoteViewerHost(display);
  const host = useMemo(() => ({ ...ppmHost, onUnlockAdmin }), [ppmHost, onUnlockAdmin]);
  const screenSwitch = useViewerScreenSwitch(settings.viewerScreen, settings.setViewerScreen);

  if (screenSwitch.screen === "mobile") {
    return (
      <RemoteViewerMobile
        canvasRef={canvasRef}
        connection={connection}
        settings={settings}
        host={host}
        onClose={onClose}
        onUseDesktopControls={screenSwitch.switchToDesktop}
      />
    );
  }
  return (
    <RemoteViewerDesktop
      canvasRef={canvasRef}
      connection={connection}
      settings={settings}
      host={host}
      onUseTouchControls={screenSwitch.switchToTouch}
      controlsEnd={container === "sheet" ? <SheetCloseButton onClose={onClose} /> : undefined}
    />
  );
}

/** In the viewer's strip, beside the toolbar's own buttons, never over the picture. A small icon
 *  button (rule 3 of `docs/design-guidelines.md`): the sheet shows the desktop screen only at `md`
 *  and up. */
function SheetCloseButton({ onClose }: { onClose: () => void }) {
  return (
    <button
      type="button"
      onClick={onClose}
      aria-label="Close"
      title="Close"
      className="flex h-6 min-w-[26px] shrink-0 items-center justify-center rounded bg-white/5 text-white/70 outline-none hover:bg-white/15 hover:text-white"
      data-testid="remote-desktop-sheet-close"
    >
      <X className="size-3.5" />
    </button>
  );
}

export default PpmRemoteViewer;
