/**
 * PPM's stats overlay: the shared one, shown or hidden by PPM's own device setting. The shared
 * package takes `visible` as a prop because it must not read an app's settings store.
 */
import { useSettingsStore } from "@/stores/settings-store";
import {
  RemoteDesktopStatsOverlay as SharedStatsOverlay,
  type RemoteDesktopStatsOverlayProps as SharedProps,
} from "@/remote-viewer/remote-desktop-stats-overlay";

export type RemoteDesktopStatsOverlayProps = Omit<SharedProps, "visible">;

export function RemoteDesktopStatsOverlay(props: RemoteDesktopStatsOverlayProps) {
  const visible = useSettingsStore((s) => s.remoteDesktopStatsVisible);
  return <SharedStatsOverlay {...props} visible={visible} />;
}
