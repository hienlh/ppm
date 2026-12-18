/**
 * "The PC is showing a secure screen": shown on PPM's own Remote Desktop path while the PC shows a
 * UAC prompt, the lock or sign-in screen, or Ctrl+Alt+Del. Windows keeps those on a desktop only
 * SYSTEM can open, so this path cannot see or press them; the host keeps the session open and
 * captures again by itself when the screen closes (`secureScreen` from the host).
 *
 * Before this the viewer ended with ffmpeg's own words and a Reconnect button that could only fail
 * while the prompt was still up (reported from a phone on 06/12). The last picture stays around the
 * card, so the person can see where they were, and the toolbars stay usable.
 *
 * Text only: on a phone the Remote Desktop sheet covers the whole screen, so a link into Settings
 * would open behind it. With the Console Host on (`onUnlockAdmin`), the card instead carries the
 * way to those screens, "Unlock admin screens", and stays five seconds after the prompt closes so
 * a prompt that flashes by still leaves the button under the finger.
 */
import { ShieldAlert } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { UnlockAdminButton, useLingering } from "./remote-desktop-unlock-admin";

/** How long the unlock button outlives the secure screen that showed it. */
export const UNLOCK_LINGER_MS = 5_000;

export const SECURE_SCREEN_TITLE = "The PC is showing a secure screen";
export const SECURE_SCREEN_BODY =
  "A UAC prompt, the lock screen or the sign-in screen is up on the PC. Windows does not let this "
  + "connection see or press it. The picture comes back by itself when it closes.";
export const SECURE_SCREEN_HINT =
  "To answer these screens from here, set up the sign-in screen service in Settings → Remote Desktop.";

export const SECURE_SCREEN_UNLOCK_HINT = "Unlock admin screens to answer it from here.";

export function RemoteDesktopSecureScreenPanel({ active, className, onUnlockAdmin }: {
  active: boolean;
  className?: string;
  onUnlockAdmin?: () => void;
}) {
  const lingering = useLingering(active && !!onUnlockAdmin, UNLOCK_LINGER_MS);
  // The card outlives the prompt only to keep the button; without a button there is nothing to keep.
  const shown = active || (lingering && !!onUnlockAdmin);
  if (!shown) return null;
  return (
    <div
      role="status"
      aria-live="polite"
      // No full-size backdrop, and taps pass through: the phone toolbar (Close, Keyboard) and the
      // desktop toolbar stay usable while the card is up. The host drops input anyway until the
      // secure screen closes.
      className={cn("pointer-events-none absolute inset-0 z-30 flex items-center justify-center px-4", className)}
      data-testid="remote-desktop-secure-screen"
    >
      <div className="flex max-w-sm flex-col items-center gap-2 rounded-lg border border-amber-300/30 bg-black/90 px-4 py-3 text-center text-sm text-white shadow-lg">
        <ShieldAlert className="size-6 text-amber-300" />
        <p className="font-medium">{SECURE_SCREEN_TITLE}</p>
        <p className="text-xs text-white/80">{SECURE_SCREEN_BODY}</p>
        {onUnlockAdmin ? (
          <>
            <p className="text-xs text-white/60">{SECURE_SCREEN_UNLOCK_HINT}</p>
            <UnlockAdminButton onClick={onUnlockAdmin} />
          </>
        ) : (
          <p className="text-xs text-white/60">{SECURE_SCREEN_HINT}</p>
        )}
      </div>
    </div>
  );
}
