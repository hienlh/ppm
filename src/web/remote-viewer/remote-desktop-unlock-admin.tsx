/**
 * "Unlock admin screens": the way from PPM's own viewer to the Console Host's, offered only where
 * the host gave the viewer `onUnlockAdmin` (the service is installed and on). PPM's viewer acts with
 * the signed-in user's rights, so the UAC prompt, the lock and sign-in screens and Ctrl+Alt+Del
 * are out of its reach; the admin door reaches them.
 *
 * Three places use these pieces: the secure-screen card, the desktop toolbar, and the phone's
 * Ctrl+Alt+Del key (a prompt, because Windows ignores a Ctrl+Alt+Del sent from here).
 */
import { useEffect, useState } from "react";
import { ShieldCheck, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE, TEXT_BUTTON } from "@/lib/control-size";

export const UNLOCK_ADMIN_LABEL = "Unlock admin screens";
export const CAD_HINT =
  "Windows ignores a Ctrl+Alt+Del sent from this view. Unlock admin screens to send a real one.";

/** A text button for a card over the picture (`pointer-events-auto`: the card itself lets taps through). */
export function UnlockAdminButton({ onClick, className, testId = "remote-desktop-unlock-admin" }: {
  onClick: () => void;
  className?: string;
  testId?: string;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      data-testid={testId}
      className={cn(
        TEXT_BUTTON,
        "pointer-events-auto inline-flex items-center justify-center bg-primary font-medium text-primary-foreground outline-none hover:bg-primary/90",
        className,
      )}
    >
      <ShieldCheck className="size-3.5" />{UNLOCK_ADMIN_LABEL}
    </button>
  );
}

/** The desktop toolbar's item: an icon in the control strip, never over the picture. */
export function UnlockAdminToolbarButton({ onClick }: { onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={UNLOCK_ADMIN_LABEL}
      title="Admin screens / Ctrl+Alt+Del"
      data-testid="remote-desktop-unlock-admin-toolbar"
      className={cn(
        ICON_CONTROL_SIZE,
        "flex shrink-0 items-center justify-center rounded bg-white/5 text-white/70 outline-none hover:bg-white/15 hover:text-white",
      )}
    >
      <ShieldCheck className="size-3.5" />
    </button>
  );
}

/** What a phone's Ctrl+Alt+Del key shows when it cannot send one: the way to a real one. Sits at
 *  the bottom of the picture area, in the thumb zone just above the key bar. */
export function UnlockAdminCadPrompt({ open, onUnlock, onDismiss }: {
  open: boolean;
  onUnlock: () => void;
  onDismiss: () => void;
}) {
  if (!open) return null;
  return (
    <div className="pointer-events-none absolute inset-x-0 bottom-3 z-30 flex justify-center px-4" data-testid="remote-desktop-cad-prompt">
      <div role="status" className="pointer-events-auto flex max-w-sm flex-col items-center gap-2 rounded-lg border border-white/15 bg-black/90 px-3 py-2.5 text-center text-xs text-white shadow-lg">
        <p className="text-white/80">{CAD_HINT}</p>
        <div className="flex items-center gap-2">
          <UnlockAdminButton onClick={onUnlock} testId="remote-desktop-cad-unlock" />
          <button type="button" onClick={onDismiss} aria-label="Dismiss" title="Dismiss" data-testid="remote-desktop-cad-dismiss"
            className={cn(ICON_CONTROL_SIZE, "flex items-center justify-center rounded bg-white/10 text-white/80 hover:bg-white/20")}>
            <X className="size-3.5" />
          </button>
        </div>
      </div>
    </div>
  );
}

/** Stays true for `ms` after `active` turns false: a UAC prompt that opens and closes quickly
 *  must not make the button flash away before a finger reaches it. */
export function useLingering(active: boolean, ms: number): boolean {
  const [lingering, setLingering] = useState(false);
  useEffect(() => {
    if (active) { setLingering(true); return; }
    const t = setTimeout(() => setLingering(false), ms);
    return () => clearTimeout(t);
  }, [active, ms]);
  return active || lingering;
}
