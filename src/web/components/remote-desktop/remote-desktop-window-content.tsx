/**
 * Remote Desktop window body. `ConsoleHostContainer` picks the way in: the Console Host's own
 * page or PPM's relay viewer when the service is installed, and otherwise the old path, which is
 * the shared screens over PPM's own connection (`PpmRemoteViewer`) behind its warning and
 * readiness gates. A window restored on a touch device shows the touch screen inside it.
 *
 * A window that appears while the full-screen sheet is open closes itself without connecting:
 * windows are saved and come back when the window layer first shows, which on a foldable is the
 * moment it is unfolded, and the host takes one session, so a second viewer would evict the
 * sheet's (and the sheet's Reconnect would evict it back).
 */
import { useCallback, useEffect } from "react";
import type { WindowContentProps } from "@/components/floating-window/window-content-registry";
import { useWindowStore } from "@/components/floating-window/window-store";
import { RemoteDesktopWarningGate } from "./remote-desktop-warning-gate";
import { RemoteDesktopReadinessGate } from "./remote-desktop-readiness-gate";
import { PpmRemoteViewer } from "./remote-desktop-ppm-viewer";
import { ConsoleHostContainer } from "@/components/console-host/console-host-container";
import { useRemoteDesktopMobileOpenState } from "./use-remote-desktop-mobile-open-state";

export default function RemoteDesktopWindowContent({ id }: WindowContentProps) {
  const closeWindow = useWindowStore((s) => s.close);
  const onCancel = useCallback(() => closeWindow(id), [closeWindow, id]);
  const sheetOpen = useRemoteDesktopMobileOpenState((s) => s.isOpen);
  useEffect(() => { if (sheetOpen) closeWindow(id); }, [sheetOpen, closeWindow, id]);
  if (sheetOpen) return null;
  return (
    <ConsoleHostContainer
      onClose={onCancel}
      legacy={
        <RemoteDesktopWarningGate onCancel={onCancel}>
          <RemoteDesktopReadinessGate onCancel={onCancel}>
            <PpmRemoteViewer onClose={onCancel} container="window" />
          </RemoteDesktopReadinessGate>
        </RemoteDesktopWarningGate>
      }
    />
  );
}
