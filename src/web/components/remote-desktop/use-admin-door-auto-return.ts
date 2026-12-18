/**
 * Leaves the admin door by itself once it has nothing left to do there: two minutes on the
 * normal desktop surface, with no admin window and no secure screen up, mean the person is done
 * with the screens that needed it, and the ordinary door is the one that opens at once.
 *
 * Relay only. A direct frame tells PPM nothing but `ready`, so PPM cannot see what surface it is on.
 * Any other surface (UAC, lock, sign-in, an elevated window, Ctrl+Alt+Del) stops the clock, and a
 * return to the desktop starts it again from zero.
 */
import { useEffect } from "react";
import type { SurfaceKind } from "@/remote-viewer/transport/sealed-channel-format";

export const ADMIN_AUTO_RETURN_MS = 2 * 60_000;

export function useAdminDoorAutoReturn({ enabled, surface, onReturn, ms = ADMIN_AUTO_RETURN_MS }: {
  /** The admin door is open on the relay. */
  enabled: boolean;
  /** The surface the service last reported; null before it has said. */
  surface: SurfaceKind | null;
  onReturn: () => void;
  ms?: number;
}): void {
  useEffect(() => {
    if (!enabled || surface !== "desktop") return;
    const timer = setTimeout(onReturn, ms);
    return () => clearTimeout(timer);
  }, [enabled, surface, onReturn, ms]);
}
