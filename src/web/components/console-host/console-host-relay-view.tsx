/**
 * The relay path's viewer: the shared Remote Desktop viewer (`src/web/remote-viewer/`) over a
 * `ServiceTransport` that talks to `/ws/console-host-relay`. Both come from the shared viewer
 * package; until that package is merged into this branch, this says so instead of opening a
 * socket that has nothing to speak on it.
 *
 * Kept as its own file so the container does not change when the real viewer is plugged in.
 */
import { MonitorX } from "@/lib/icons";

export function ConsoleHostRelayView() {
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
