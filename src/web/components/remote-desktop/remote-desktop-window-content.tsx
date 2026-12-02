/**
 * Remote Desktop window body. `ConsoleHostContainer` picks the way in: the Console Host's own
 * page or PPM's relay viewer when the service is installed, and otherwise the old path, which is
 * the shared desktop screen over PPM's own connection (`PpmRemoteDesktopViewer`) behind its
 * warning and readiness gates.
 */
import { useCallback } from "react";
import type { WindowContentProps } from "@/components/floating-window/window-content-registry";
import { useWindowStore } from "@/components/floating-window/window-store";
import { RemoteDesktopWarningGate } from "./remote-desktop-warning-gate";
import { RemoteDesktopReadinessGate } from "./remote-desktop-readiness-gate";
import { PpmRemoteDesktopViewer } from "./remote-desktop-ppm-desktop-viewer";
import { ConsoleHostContainer } from "@/components/console-host/console-host-container";

export default function RemoteDesktopWindowContent({ id }: WindowContentProps) {
  const closeWindow = useWindowStore((s) => s.close);
  const onCancel = useCallback(() => closeWindow(id), [closeWindow, id]);
  return (
    <ConsoleHostContainer
      onClose={onCancel}
      legacy={
        <RemoteDesktopWarningGate onCancel={onCancel}>
          <RemoteDesktopReadinessGate onCancel={onCancel}>
            <PpmRemoteDesktopViewer />
          </RemoteDesktopReadinessGate>
        </RemoteDesktopWarningGate>
      }
    />
  );
}
