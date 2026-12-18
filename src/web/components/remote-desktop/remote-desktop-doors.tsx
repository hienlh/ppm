/**
 * The body of every Remote Desktop surface (floating window, phone sheet, separate window): two
 * doors onto the same machine.
 *
 * - **Ordinary** (every opening starts here): PPM's own viewer behind its warning and readiness
 *   gates. PPM sign-in is the only gate: no passkey, no enrolment code, no probe of the service.
 * - **Admin**: the Console Host's paths (`ConsoleHostContainer`), only when the person pressed
 *   "Unlock admin screens", for the UAC, lock and sign-in screens and Ctrl+Alt+Del.
 *
 * Which door is open lives in `use-remote-desktop-door.ts`. Switching unmounts one viewer before
 * the other mounts (the container passes through its "Connecting…" state), because the host
 * takes one session and two viewers evict each other.
 */
import { Suspense, lazy, useEffect, useState } from "react";
import { ConsoleHostContainer, type OrdinaryDoorContext } from "@/components/console-host/console-host-container";
import { hasHeldEnrolCode } from "@/remote-viewer/console-host/console-host-enrol-link";
import { RemoteDesktopWarningGate } from "./remote-desktop-warning-gate";
import { RemoteDesktopReadinessGate } from "./remote-desktop-readiness-gate";
import { useRemoteDesktopDoor } from "./use-remote-desktop-door";

const PpmRemoteViewer = lazy(() => import("./remote-desktop-ppm-viewer"));

export interface RemoteDesktopDoorsProps {
  onClose: () => void;
  container: "window" | "sheet";
  /** This box is the separate Remote Desktop window: it holds the session, offers no new window. */
  holderWindow?: boolean;
}

export function RemoteDesktopDoors({ onClose, container, holderWindow }: RemoteDesktopDoorsProps) {
  // Set before the first render below reads it, so an opening never starts on the wrong door. The
  // initializer is idempotent (StrictMode runs it twice). A relay enrolment link (a QR code for
  // "add a device") is for the admin door's passkey form, so it opens there.
  useState(() => { useRemoteDesktopDoor.getState().reset(hasHeldEnrolCode("relay") ? "admin" : "ordinary"); return true; });
  useEffect(() => () => useRemoteDesktopDoor.getState().reset(), []);

  return (
    <ConsoleHostContainer
      onClose={onClose}
      holderWindow={holderWindow}
      renderOrdinary={(ctx) => <OrdinaryDoor ctx={ctx} onClose={onClose} container={container} />}
    />
  );
}

function OrdinaryDoor({ ctx, onClose, container }: { ctx: OrdinaryDoorContext; onClose: () => void; container: "window" | "sheet" }) {
  const unlockAdmin = useRemoteDesktopDoor((s) => s.unlockAdmin);
  const markUnavailable = useRemoteDesktopDoor((s) => s.markOrdinaryUnavailable);
  // Only where the service is on: elsewhere there is no admin door to offer or fall back to.
  const adminOpen = ctx.adminAvailable;
  return (
    <RemoteDesktopWarningGate onCancel={onClose}>
      <RemoteDesktopReadinessGate onCancel={onClose} onVideoUnavailable={adminOpen ? markUnavailable : undefined}>
        <Suspense fallback={<div className="flex h-full items-center justify-center text-sm text-text-2">Loading…</div>}>
          <PpmRemoteViewer onClose={onClose} container={container} onUnlockAdmin={adminOpen ? unlockAdmin : undefined} />
        </Suspense>
      </RemoteDesktopReadinessGate>
    </RemoteDesktopWarningGate>
  );
}
