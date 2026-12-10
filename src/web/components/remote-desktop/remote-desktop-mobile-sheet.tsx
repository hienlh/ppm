/**
 * Full-screen mobile presentation of the Remote Desktop viewer — `WindowLayer` renders nothing
 * below `md`, so this is what mobile opens instead of the desktop floating window (see
 * `open-remote-desktop.ts`). A device driven by a finger opens it at any width too (a foldable
 * opened flat, a tablet), and it stays mounted across a fold, so the session survives one. Self-gated singleton, mounted once at the app root beside the
 * other mobile overlays (`MobileExplorerSheet`, `TeamMemberSheet`) — renders nothing until
 * `useRemoteDesktopMobileOpenState().open()` is called.
 *
 * Deliberately NOT the shared `BottomSheet`: that component tracks `visualViewport` and shrinks
 * its panel to leave room above the on-screen keyboard (right for a chat input you need visible
 * next to the keyboard), but this viewer's "keyboard" is just a hidden input forwarding
 * keystrokes — nothing here needs to stay visible above it, and shrinking the canvas viewport
 * every time the toolbar's Keyboard button is tapped is exactly the wrong behavior. It also
 * wires swipe-to-dismiss on touchstart/move/end, which fights the gesture engine's own
 * `stopPropagation()`-based touch handling. A plain `fixed inset-0` portal sidesteps both —
 * this stays full-viewport no matter what the keyboard does; the touch screen
 * (`remote-viewer-mobile.tsx`) reads `visualViewport` itself and floats just its toolbar/key-bar
 * row above the keyboard.
 *
 * The heavy viewer (canvas, WebCodecs decoder, gesture engine) is a nested lazy import, same as
 * `TeamMemberSheet` does for its content — nothing here loads until the sheet actually opens,
 * and the lazy chunk itself sits behind `RemoteDesktopWarningGate`, so it isn't even fetched
 * until the user continues past the warning.
 */
import { Suspense, lazy } from "react";
import { createPortal } from "react-dom";
import { usePortalContainer } from "@/components/ui/portal-container-context";
import { useRemoteDesktopMobileOpenState } from "./use-remote-desktop-mobile-open-state";
import { RemoteDesktopWarningGate } from "./remote-desktop-warning-gate";
import { RemoteDesktopReadinessGate } from "./remote-desktop-readiness-gate";
import { ConsoleHostContainer } from "@/components/console-host/console-host-container";

const PpmRemoteViewer = lazy(() => import("./remote-desktop-ppm-viewer"));

export function RemoteDesktopMobileSheet() {
  const isOpen = useRemoteDesktopMobileOpenState((s) => s.isOpen);
  const close = useRemoteDesktopMobileOpenState((s) => s.close);
  const portalContainer = usePortalContainer();

  if (!isOpen) return null;

  return createPortal(
    <div className="fixed inset-0 z-[45] bg-black" data-testid="remote-desktop-mobile-sheet">
      {/* The same box as the desktop window: the Console Host's paths when it is installed, the
          old phone viewer otherwise. */}
      <ConsoleHostContainer
        onClose={close}
        legacy={
          <RemoteDesktopWarningGate onCancel={close}>
            <RemoteDesktopReadinessGate onCancel={close}>
              <Suspense fallback={<div className="flex h-full items-center justify-center text-sm text-text-2">Loading…</div>}>
                <PpmRemoteViewer onClose={close} container="sheet" />
              </Suspense>
            </RemoteDesktopReadinessGate>
          </RemoteDesktopWarningGate>
        }
      />
    </div>,
    portalContainer ?? document.getElementById("root") ?? document.body,
  );
}
