/**
 * "Windows is ignoring input": shown while the host drops what this viewer sends because an app
 * running as administrator has focus there (Windows' UIPI; the host reports it as `inputBlocked`).
 * Without it the picture streams fine and the pointer simply does not move, with nothing to say
 * why — what a real host did with WireGuard's window in front. Shared by the desktop window and
 * the mobile viewer; it goes away by itself when input gets through again, and can be dismissed
 * until the next block.
 *
 * Two buttons let the person act from afar: "Show desktop" minimises every window on the PC (the
 * taskbar can minimise an administrator window, injected input cannot; the host then says input
 * gets through and this bar goes), and "Unlock admin screens" opens the admin door, which can
 * drive that window. Each shows only where the host offers it.
 */
import { useEffect, useState } from "react";
import { Monitor, ShieldAlert, X } from "@/lib/icons";
import { ICON_CONTROL_SIZE, TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { UnlockAdminButton } from "./remote-desktop-unlock-admin";

export const SHOW_DESKTOP_LABEL = "Show desktop";

export interface InputBlocked {
  /** File name of the administrator app in front, when the host could read it. */
  app: string | null;
}

/** The `blocked` field of an `inputBlocked` message; anything unexpected reads as "not blocked". */
export function parseInputBlocked(value: unknown): InputBlocked | null {
  if (!value || typeof value !== "object") return null;
  const v = value as { reason?: unknown; app?: unknown };
  if (v.reason !== "elevated-window") return null;
  return { app: typeof v.app === "string" && v.app ? v.app : null };
}

export function inputBlockedText(app: string | null): string {
  return `Windows is ignoring input: ${app ?? "the window in front"} runs as administrator. `
    + "Bring another window to the front on the PC.";
}

/** How long "Show desktop" stays pressed: the host needs about half a second to minimise, and a
 *  second tap meanwhile would only toggle nothing. */
const SHOW_DESKTOP_PENDING_MS = 2500;

/** Minimises every window on the PC. A text button over the picture, so `pointer-events-auto`. */
function ShowDesktopButton({ onClick, error }: { onClick: () => void; error?: string | null }) {
  const [pending, setPending] = useState(false);
  useEffect(() => {
    if (!pending) return;
    const t = setTimeout(() => setPending(false), SHOW_DESKTOP_PENDING_MS);
    return () => clearTimeout(t);
  }, [pending]);
  // The host refused: nothing is working any more, so the button is ready for another try.
  useEffect(() => { if (error) setPending(false); }, [error]);
  return (
    <button
      type="button"
      disabled={pending}
      onClick={() => { setPending(true); onClick(); }}
      data-testid="remote-desktop-show-desktop"
      className={cn(
        TEXT_BUTTON,
        "pointer-events-auto inline-flex items-center justify-center bg-white/15 font-medium text-white outline-none hover:bg-white/25 disabled:opacity-60",
      )}
    >
      <Monitor className="size-3.5" />{pending ? "Showing…" : SHOW_DESKTOP_LABEL}
    </button>
  );
}

export function RemoteDesktopInputBlockedBar({
  blocked,
  onShowDesktop,
  showDesktopError,
  onUnlockAdmin,
  // Centred by auto margins, not `left-1/2` + translate: an absolute box placed at 50% may only
  // grow into the half that is left, which wrapped the sentence into a narrow column on a phone.
  positionClassName = "absolute inset-x-0 top-2 mx-auto w-fit max-w-[92%]",
}: {
  blocked: InputBlocked | null;
  /** Minimises every window on the PC (the host offers it); absent hides the button. */
  onShowDesktop?: () => void;
  /** Why the host could not, shown under the buttons until the next try or the next block. */
  showDesktopError?: string | null;
  /** The admin door: reaches windows that run as administrator. Absent hides the button. */
  onUnlockAdmin?: () => void;
  positionClassName?: string;
}) {
  // Dismissed for this block only: a new one (another app, or after input got through) shows again.
  const [dismissed, setDismissed] = useState<InputBlocked | null>(null);
  useEffect(() => { if (!blocked) setDismissed(null); }, [blocked]);
  if (!blocked || (dismissed && dismissed.app === blocked.app)) return null;
  return (
    <div
      role="status"
      className={cn(
        "z-40 flex flex-col gap-2 rounded-lg border border-amber-300/30 bg-black/85 px-3 py-2 text-xs text-amber-50 shadow-lg",
        positionClassName,
      )}
      data-testid="remote-desktop-input-blocked"
    >
      <div className="flex items-center gap-2">
        <ShieldAlert className="size-4 shrink-0 text-amber-300" />
        <span className="min-w-0 flex-1">{inputBlockedText(blocked.app)}</span>
        <button
          type="button"
          onClick={() => setDismissed(blocked)}
          aria-label="Dismiss"
          className={cn("inline-flex shrink-0 items-center justify-center rounded text-white/60 hover:bg-white/10 hover:text-white", ICON_CONTROL_SIZE)}
          data-testid="remote-desktop-input-blocked-dismiss"
        >
          <X className="size-3.5" />
        </button>
      </div>
      {(onShowDesktop || onUnlockAdmin) && (
        // Under the sentence and centred in the bar: two text buttons do not fit beside it on a phone.
        <div className="flex flex-wrap items-center justify-center gap-1.5" data-testid="remote-desktop-input-blocked-actions">
          {onShowDesktop && <ShowDesktopButton onClick={onShowDesktop} error={showDesktopError} />}
          {onUnlockAdmin && <UnlockAdminButton onClick={onUnlockAdmin} testId="remote-desktop-input-blocked-unlock" />}
        </div>
      )}
      {showDesktopError && (
        <p role="alert" className="text-center text-red-300" data-testid="remote-desktop-show-desktop-error">{showDesktopError}</p>
      )}
    </div>
  );
}
