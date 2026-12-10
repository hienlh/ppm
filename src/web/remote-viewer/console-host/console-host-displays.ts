/**
 * The console host's display list as the viewer's display menus take it. The service sends the
 * list in its own order (primary first, then by device number) with ids like `\\.\DISPLAY2` —
 * the same ids PPM's own viewer uses — so the order and the ids are kept exactly as sent.
 */
import type { ConsoleDisplay } from "../transport/sealed-channel-format";
import type { RemoteDisplay } from "../remote-viewer-host-types";

export function toViewerDisplays(displays: readonly ConsoleDisplay[]): RemoteDisplay[] {
  return displays.map((d) => ({ id: d.id, label: d.label, primary: d.primary, width: d.width, height: d.height }));
}

/** The display after the one shown, for the phone toolbar's one-button cycle; null with one display. */
export function nextDisplayId(displays: readonly RemoteDisplay[], index: number): string | null {
  if (displays.length < 2) return null;
  return displays[(index + 1) % displays.length]!.id;
}
