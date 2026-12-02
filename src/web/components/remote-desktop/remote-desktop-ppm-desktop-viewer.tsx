/**
 * PPM's desktop viewer: the shared `RemoteViewerDesktop` screen over PPM's own connection
 * (`use-remote-desktop-connection`: nonce, WebSocket or WebRTC, ping), settings and
 * `/capabilities`. What the floating window shows once its gates have cleared.
 */
import { useRef } from "react";
import { RemoteViewerDesktop } from "@/remote-viewer/remote-viewer-desktop";
import { useRemoteDesktopConnection } from "./use-remote-desktop-connection";
import { usePictureProof } from "./use-picture-proof";
import { useRemoteDesktopDisplayChoice } from "./use-remote-desktop-display-choice";
import { usePpmRemoteViewerHost, usePpmRemoteViewerSettings } from "./use-ppm-remote-viewer-inputs";

export function PpmRemoteDesktopViewer() {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const display = useRemoteDesktopDisplayChoice();
  const connection = useRemoteDesktopConnection(canvasRef, { displayId: display.displayId });
  // A picture that keeps coming is what confirms the Windows safety net (the gate does the call).
  usePictureProof(connection.connState === "streaming", connection.getFrameCount);
  const settings = usePpmRemoteViewerSettings();
  const host = usePpmRemoteViewerHost(display);
  return <RemoteViewerDesktop canvasRef={canvasRef} connection={connection} settings={settings} host={host} />;
}
