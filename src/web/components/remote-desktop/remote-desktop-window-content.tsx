/**
 * Remote Desktop window body: `RemoteDesktopDoors`, PPM's own viewer (`PpmRemoteViewer`, behind
 * its warning and readiness gates) with the Console Host's admin screens one press away. A
 * window restored on a touch device shows the touch screen inside it.
 *
 * A window that appears while the full-screen sheet is open closes itself without connecting:
 * windows are saved and come back when the window layer first shows, which on a foldable is the
 * moment it is unfolded, and the host takes one session, so a second viewer would evict the
 * sheet's (and the sheet's Reconnect would evict it back).
 */
import { useCallback, useEffect } from "react";
import type { WindowContentProps } from "@/components/floating-window/window-content-registry";
import { useWindowStore } from "@/components/floating-window/window-store";
import { RemoteDesktopDoors } from "./remote-desktop-doors";
import { useRemoteDesktopMobileOpenState } from "./use-remote-desktop-mobile-open-state";

export default function RemoteDesktopWindowContent({ id }: WindowContentProps) {
  const closeWindow = useWindowStore((s) => s.close);
  const onCancel = useCallback(() => closeWindow(id), [closeWindow, id]);
  const sheetOpen = useRemoteDesktopMobileOpenState((s) => s.isOpen);
  useEffect(() => { if (sheetOpen) closeWindow(id); }, [sheetOpen, closeWindow, id]);
  if (sheetOpen) return null;
  return <RemoteDesktopDoors onClose={onCancel} container="window" />;
}
