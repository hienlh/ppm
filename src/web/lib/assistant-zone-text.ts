/**
 * The Assistant's time zone in Settings → PPM Assistant → Digest & quiet hours: the line naming the
 * zone the times are read in, and which zone a save of a time sends. A saved zone is never replaced
 * as a side effect of saving a time from a device in another zone.
 */

/** The line under the zone pickers: what the times are read in now, and this device's zone when it differs. */
export function zoneLine(saved: string | undefined, device: string | undefined): string {
  if (!saved) return `No zone chosen yet: times are in the server's zone. Saving a time here sets this device's zone${device ? ` (${device})` : ""}.`;
  return device && device !== saved ? `Times are in ${saved}. This device is on ${device}.` : `Times are in ${saved}.`;
}

/** The zone a save of a quiet-hours or digest time sends: this browser's only while none is saved. */
export function zoneForTimeSave(saved: string | undefined, device: string | undefined): string | undefined {
  return saved ? undefined : device;
}
