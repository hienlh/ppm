/**
 * The relay path's viewer: the shared Console Host viewer over `/ws/console-host-relay`
 * (`consoleHostRelayUrl`, PPM's token added like every PPM socket). The service authenticates
 * the passkey and acts with the signed-in user's rights on this path; PPM only carries the bytes.
 * Files the person sends or asks for go through PPM's own file actions (`files`).
 */
import { useMemo } from "react";
import { ConsoleHostViewer, type ConsoleHostViewerSettings } from "@/remote-viewer/console-host/console-host-viewer";
import type { SurfaceKind } from "@/remote-viewer/transport/sealed-channel-format";
import { usePpmRemoteViewerSettings } from "@/components/remote-desktop/use-ppm-remote-viewer-inputs";
import { useSettingsStore } from "@/stores/settings-store";
import { consoleHostRelayUrl } from "./console-host-relay-url";

export interface RelayFileHandlers { onSendFiles: (files: File[]) => void; onPullCopiedFiles: () => void }

export function ConsoleHostRelayView({ onClose, files, directOrigin, startWithControl, onSurface }: {
  onClose?: () => void;
  files?: RelayFileHandlers;
  /** The person just asked for admin screens: act at once, no Control tap. */
  startWithControl?: boolean;
  /** The screen the service says it is on (`desktop`, `uac`, …). */
  onSurface?: (kind: SurfaceKind) => void;
  /** The service's own page over Tailscale, offered when the relay refuses something that needs it. */
  directOrigin?: string;
}) {
  const base = usePpmRemoteViewerSettings();
  const setQualityChoice = useSettingsStore((s) => s.setRemoteDesktopQuality);
  const setCustomQuality = useSettingsStore((s) => s.setRemoteDesktopCustomQuality);
  // A chosen rung is remembered in PPM's settings, as the old viewer does.
  const settings: ConsoleHostViewerSettings = useMemo(
    () => ({ ...base, setQualityChoice, setCustomQuality }),
    [base, setQualityChoice, setCustomQuality],
  );
  const url = useMemo(() => consoleHostRelayUrl(window.location), []);
  const escapeRoutes = useMemo(() => ({ directOrigin }), [directOrigin]);
  return (
    <div className="h-full w-full" data-testid="console-host-relay-view">
      <ConsoleHostViewer url={url} path="relay" settings={settings} embedded={false} onClose={onClose} files={files} escapeRoutes={escapeRoutes} belowBar startWithControl={startWithControl} onSurface={onSurface} />
    </div>
  );
}
