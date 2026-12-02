/**
 * Small, unobtrusive fps/KB-per-s/resolution overlay — shared by the desktop floating window
 * (`remote-desktop-window-content.tsx`) and the mobile full-screen viewer
 * (`remote-desktop-mobile-view.tsx`), and by the console host's page. Whether it shows is passed
 * in (`visible`): this package never reads an app's settings store itself.
 *
 * Polls the connection/decoder's ref-backed counters at ~2Hz — not a render dependency on every
 * frame/message, which would defeat the point of keeping them refs.
 */
import { useEffect, useRef, useState } from "react";
import { computeRemoteDesktopStats, type RemoteDesktopStatsSample } from "./remote-desktop-stats";
import type { RemoteViewerStatsExtra } from "./remote-viewer-contract";

const POLL_INTERVAL_MS = 500;

export interface RemoteDesktopStatsOverlayProps {
  visible: boolean;
  canvasRef: React.RefObject<HTMLCanvasElement | null>;
  getFrameCount: () => number;
  getTotalBytes: () => number;
  /** Position utility classes (default top-left). The mobile viewer overrides this to sit below
   *  the app's top-left device-name pill + the notch safe-area, which otherwise cover it. */
  positionClassName?: string;
  /** A second line from the host's own report (the console host's `stats` and round trip). */
  extra?: RemoteViewerStatsExtra | null;
}

export function RemoteDesktopStatsOverlay({ visible, canvasRef, getFrameCount, getTotalBytes, positionClassName = "left-1 top-1", extra }: RemoteDesktopStatsOverlayProps) {
  const [display, setDisplay] = useState({ fps: 0, kbps: 0, width: 0, height: 0 });
  const lastSampleRef = useRef<RemoteDesktopStatsSample>({ frameCount: 0, totalBytes: 0, atMs: 0 });

  useEffect(() => {
    if (!visible) return;
    lastSampleRef.current = { frameCount: getFrameCount(), totalBytes: getTotalBytes(), atMs: performance.now() };
    const id = setInterval(() => {
      const next: RemoteDesktopStatsSample = { frameCount: getFrameCount(), totalBytes: getTotalBytes(), atMs: performance.now() };
      const { fps, kbps } = computeRemoteDesktopStats(lastSampleRef.current, next);
      lastSampleRef.current = next;
      const canvas = canvasRef.current;
      setDisplay({ fps, kbps, width: canvas?.width ?? 0, height: canvas?.height ?? 0 });
    }, POLL_INTERVAL_MS);
    return () => clearInterval(id);
  }, [visible, canvasRef, getFrameCount, getTotalBytes]);

  if (!visible) return null;

  return (
    <div
      className={`pointer-events-none absolute z-40 rounded bg-black/60 px-1.5 py-0.5 font-mono text-[10px] text-white/80 ${positionClassName}`}
      data-testid="remote-desktop-stats-overlay"
      {...Object.fromEntries(Object.entries(extra?.data ?? {}).map(([k, v]) => [`data-${k}`, String(v)]))}
    >
      {Math.round(display.fps)} fps · {Math.round(display.kbps)} KB/s · {display.width}×{display.height}
      {extra && <div data-testid="remote-desktop-stats-extra">{extra.line}</div>}
    </div>
  );
}
