/**
 * The relay path's viewer: the shared Remote Desktop viewer over a `ServiceTransport` that
 * speaks to `/ws/console-host-relay` (`consoleHostRelayUrl`). The service authenticates the
 * passkey, and asks for it again before each sensitive action; PPM only carries the bytes.
 *
 * The shared viewer (`ConsoleHostViewer` in `src/web/remote-viewer/console-host/`) joins this
 * branch when the viewer package is merged; then this body becomes
 *   <ConsoleHostViewer url={consoleHostRelayUrl(window.location)} path="relay"
 *     settings={usePpmRemoteViewerSettings()} embedded={false} onClose={onClose} files={files} />
 * Until then it says so instead of opening a socket nothing would speak on.
 */
import { MonitorX } from "@/lib/icons";

export interface RelayFileHandlers { onSendFiles: (files: File[]) => void; onPullCopiedFiles: () => void }

export function ConsoleHostRelayView(_props: { onClose?: () => void; files?: RelayFileHandlers }) {
  return (
    <div
      className="flex h-full w-full flex-col items-center justify-center gap-3 bg-black px-4 text-center text-sm text-white"
      data-testid="console-host-relay-view"
    >
      <MonitorX className="size-6 opacity-70" />
      <span className="max-w-sm">Remote Desktop through PPM needs the shared viewer, which is not in this build yet.</span>
    </div>
  );
}
