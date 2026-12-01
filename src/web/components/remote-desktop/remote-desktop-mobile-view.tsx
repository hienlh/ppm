/**
 * PPM's phone viewer: the shared `RemoteViewerMobile` screen over PPM's own connection
 * (`use-remote-desktop-connection`: nonce, WebSocket or WebRTC, ping), settings and
 * `/capabilities`. Hosted inside `remote-desktop-mobile-sheet.tsx`'s full-viewport portal.
 */
import { useRef } from "react";
import { RemoteViewerMobile } from "@/remote-viewer/remote-viewer-mobile";
import { useRemoteDesktopConnection } from "./use-remote-desktop-connection";
import { usePictureProof } from "./use-picture-proof";
import { useRemoteDesktopDisplayChoice } from "./use-remote-desktop-display-choice";
import { usePpmRemoteViewerHost, usePpmRemoteViewerSettings } from "./use-ppm-remote-viewer-inputs";

export interface RemoteDesktopMobileViewProps {
  onClose: () => void;
}

export default function RemoteDesktopMobileView({ onClose }: RemoteDesktopMobileViewProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const display = useRemoteDesktopDisplayChoice();
  const connection = useRemoteDesktopConnection(canvasRef, { displayId: display.displayId });
  // A picture that keeps coming is what confirms the Windows safety net (the gate does the call).
  usePictureProof(connection.connState === "streaming", connection.getFrameCount);
  const settings = usePpmRemoteViewerSettings();
  const host = usePpmRemoteViewerHost(display);
  return (
    <RemoteViewerMobile canvasRef={canvasRef} connection={connection} settings={settings} host={host} onClose={onClose} />
  );
}
