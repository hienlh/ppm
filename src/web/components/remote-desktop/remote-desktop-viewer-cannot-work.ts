/**
 * When PPM's own viewer (the ordinary door) truly cannot show a picture, so the opening should go to
 * the Console Host's paths instead of PPM's checklist.
 *
 * Almost never. `videoReady: false` alone is NOT that: it is what the checklist exists for. A
 * disconnected Windows session ("Windows session on screen"), a missing ffmpeg, a display that is off
 * all turn `videoReady` false and all come with a button that fixes them from where the person sits
 * ("Bring session back", the ffmpeg install). Sending those openings to the service lost the fix and
 * landed the person on a passkey scan for a problem a tap would have cleared.
 *
 * What is left is what the checklist cannot help with: the host's capabilities cannot be read at all,
 * the platform has no capture of PPM's own, or a failing video requirement that offers no action.
 */
import type { RemoteDesktopCapabilities } from "./use-remote-desktop-readiness";

export function ordinaryViewerCannotWork(caps: RemoteDesktopCapabilities | null, failed: boolean): boolean {
  if (failed) return true;
  if (!caps) return false;
  // An older host may not send the field: only an explicit false counts.
  if (caps.platformSupported === false) return true;
  if (caps.videoReady) return false;
  // Every failing video row has nothing to press (or there is no failing row to explain it).
  return caps.requirements.filter((r) => !r.ok && r.gates === "video").every((r) => r.actions.length === 0);
}
