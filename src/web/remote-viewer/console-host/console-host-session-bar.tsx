/**
 * The console host's own controls: which surface the console is on, which path this session uses,
 * view only vs control, Ctrl+Alt+Del and full screen (`ConsoleHostSessionControls`, in the viewer's
 * strip, never over the picture) — and the notices that come and go: an input the service refused,
 * and the one-tap confirmation the click guard asks for (`ConsoleHostSessionNotices`).
 */
import { useEffect, useState } from "react";
import { Eye, Hand, Keyboard, Maximize, Minimize, MonitorSmartphone, ShieldAlert, ShieldCheck, Lock } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { ConsoleBlocked } from "./use-console-host-connection";
import type { Path, SurfaceKind } from "../transport/sealed-channel-format";

export const SURFACE_LABEL: Record<SurfaceKind, string> = {
  desktop: "Desktop",
  login: "Sign-in screen",
  lock: "Lock screen",
  uac: "Administrator prompt",
  cad: "Ctrl+Alt+Del screen",
  elevated: "Administrator window",
  secure: "Secure screen",
  unknown: "Unknown screen",
};

/**
 * Whether this session acts with the signed-in user's rights only: the service says so in
 * `session.capped` (the tunnel door unless an administrator gave it full rights). The relay has
 * the machine's full rights, so the door alone decides nothing.
 */
export function isCappedSession(session: { capped: boolean } | null | undefined): boolean {
  return session?.capped === true;
}

/**
 * What to do instead, shown beside a dimmed Control button, when a capped session faces a
 * surface it can only watch. Null when Control is usable.
 */
export function cappedControlHint(capped: boolean, surface: SurfaceKind): string | null {
  if (!capped) return null;
  switch (surface) {
    // An admin window can be closed; a UAC prompt can only be answered, and the lock, sign-in and
    // secure (Ctrl+Alt+Del) screens only got past.
    case "elevated": return "Close the admin window, or use Tailscale";
    case "uac": return "Answer it over Tailscale or at the machine";
    case "lock": case "login": case "secure": return "Unlock or sign in over Tailscale";
    default: return null;
  }
}

export function blockedText(b: ConsoleBlocked, path: Path = "direct"): string {
  switch (b.reason) {
    // A capped session (the machine's own Cloudflare name with ordinary rights)
    // can watch the sign-in, lock, UAC, secure and administrator surfaces but not use them, and
    // cannot turn on privacy mode on the desktop either.
    case "needs-direct": {
      const via = path === "tunnel" ? "Through this address" : "Through PPM";
      const elsewhere = path === "tunnel" ? "over Tailscale" : "over Tailscale or the machine's own address";
      return b.surface === "desktop"
        ? `${via} this needs the machine's full rights. Open Remote Desktop ${elsewhere}.`
        : `${via} you can only watch this screen. To click it, open Remote Desktop ${elsewhere}.`;
    }
    case "unsupported": return "The machine does not offer that right now.";
    case "view-only": return "View only. Turn on Control to click and type.";
    case "rate-limited": return "Too much input at once; some of it was dropped.";
    case "not-desktop": return "That only works on the normal desktop.";
    default: return "The machine did not accept that.";
  }
}

export interface ConsoleHostSessionControlsProps {
  path: Path;
  surface: SurfaceKind;
  controlEnabled: boolean;
  onSetControl: (on: boolean) => void;
  /** Lock the machine; absent when the service does not offer it. */
  onLock?: () => void;
  /** Absent when the service offers no Ctrl+Alt+Del. */
  onSas?: () => void;
  /** The phone layout leaves Ctrl+Alt+Del to the key bar and full screen to the browser. */
  compact?: boolean;
  /** Offered on the relay when the console shows a surface that needs a fingerprint per action. */
  onApproveAction?: () => void;
  /** Set when this session can only watch the surface in front: Control is dimmed and this says why. */
  controlHint?: string | null;
  /** A tap on the dimmed Control: shows where it can be done instead. */
  onControlBlocked?: () => void;
  /** "Add a device" (a relay code with its QR code); absent when this session may not give one. */
  onAddDevice?: () => void;
  /** Set when this session was opened with no passkey: "Signed in as this Tailscale device (<name>)". */
  signedInNote?: string;
}

/** The row of controls, laid out by its parent (the viewer's strip above the picture). */
export function ConsoleHostSessionControls({
  path, surface, controlEnabled, onSetControl, onSas, compact, onApproveAction, controlHint, onControlBlocked, onLock, onAddDevice, signedInNote,
}: ConsoleHostSessionControlsProps) {
  const [fullscreen, setFullscreen] = useState(false);
  useEffect(() => {
    const on = () => setFullscreen(!!document.fullscreenElement);
    document.addEventListener("fullscreenchange", on);
    return () => document.removeEventListener("fullscreenchange", on);
  }, []);

  return (
    <div className="flex flex-wrap items-center gap-1.5" data-testid="console-host-session-bar">
      <span
        className="inline-flex h-7 items-center rounded-full bg-white/10 px-2.5 text-[11.5px] text-white max-md:h-[26px] max-md:px-[5px]"
        data-testid="console-host-surface"
        data-surface={surface}
      >
        {SURFACE_LABEL[surface]} · {path === "direct" ? "Tailscale" : path === "tunnel" ? "Own address" : "Through PPM"}
      </span>
      {signedInNote && (
        <span
          className={cn("inline-flex h-7 items-center truncate rounded-full bg-white/10 px-2.5 text-[11.5px] text-white max-md:h-[26px] max-md:px-[5px]", compact ? "max-w-[11.5rem]" : "max-w-[22rem]")}
          title={signedInNote}
          data-testid="console-host-signed-in-device"
        >
          {signedInNote}
        </span>
      )}
      <Button
        variant={controlEnabled ? "default" : "secondary"}
        className={cn(TEXT_BUTTON, controlHint && "opacity-50")}
        // Dimmed rather than disabled: a tap still answers, with where it can be done instead.
        onClick={() => (controlHint ? onControlBlocked?.() : onSetControl(!controlEnabled))}
        aria-pressed={controlEnabled}
        aria-disabled={controlHint ? true : undefined}
        data-dimmed={controlHint ? "true" : undefined}
        aria-describedby={controlHint ? "console-host-control-hint" : undefined}
        data-testid="console-host-control-toggle"
      >
        {controlEnabled ? <Hand className="size-3.5" /> : <Eye className="size-3.5" />}
        {controlEnabled ? "Control" : "View only"}
      </Button>
      {controlHint && (
        <span
          id="console-host-control-hint"
          className={cn(
            "inline-flex items-center bg-white/10 text-[11.5px] text-white",
            // On a phone the file buttons share this strip: wrap rather than run under them.
            compact ? "max-w-[11.5rem] rounded-lg px-[5px] py-1 leading-tight" : "h-7 rounded-full px-2.5",
          )}
          data-testid="console-host-control-hint"
        >
          {controlHint}
        </span>
      )}
      {onApproveAction && (
        <Button className={TEXT_BUTTON} onClick={onApproveAction} data-testid="console-host-approve-action">
          <ShieldCheck className="size-3.5" /> Approve with fingerprint
        </Button>
      )}
      {/* Win+L cannot be sent: Windows ignores it from injected input, so locking is its own
          command. On the phone too, where there is no key bar entry for it. */}
      {onLock && (
        <Button variant="secondary" className={TEXT_BUTTON} onClick={onLock} data-testid="console-host-lock">
          <Lock className="size-3.5" /> Lock
        </Button>
      )}
      {/* In the strip rather than only in the settings menu: it is how a new phone or computer gets
          in without anyone remembering the Tailscale address. */}
      {onAddDevice && (
        <Button variant="secondary" className={TEXT_BUTTON} onClick={onAddDevice} data-testid="console-host-add-device">
          <MonitorSmartphone className="size-3.5" /> {compact ? "Add device" : "Add a device"}
        </Button>
      )}
      {onSas && !compact && (
        <Button variant="secondary" className={TEXT_BUTTON} onClick={onSas} data-testid="console-host-sas">
          <Keyboard className="size-3.5" /> Ctrl+Alt+Del
        </Button>
      )}
      {!compact && document.fullscreenEnabled && (
        <Button
          variant="secondary"
          className={TEXT_BUTTON}
          onClick={() => void (fullscreen ? document.exitFullscreen() : document.documentElement.requestFullscreen())}
        >
          {fullscreen ? <Minimize className="size-3.5" /> : <Maximize className="size-3.5" />}
          {fullscreen ? "Exit full screen" : "Full screen"}
        </Button>
      )}
    </div>
  );
}

export interface ConsoleHostSessionNoticesProps {
  path: Path;
  blocked: ConsoleBlocked | null;
  needsConfirm: boolean;
  onConfirm: () => void;
  obscured: boolean;
  /** `overlay`: over the picture's top left (desktop, where the picture must not move for a
   *  notice). `inline`: in the phone's strip, which grows for as long as one is shown. */
  placement: "overlay" | "inline";
}

/** Notices that come and go. Over the picture only while one is shown, and never on its bottom
 *  edge, where the host's taskbar is. */
export function ConsoleHostSessionNotices({ path, blocked, needsConfirm, onConfirm, obscured, placement }: ConsoleHostSessionNoticesProps) {
  const [showBlocked, setShowBlocked] = useState<ConsoleBlocked | null>(null);
  useEffect(() => {
    if (!blocked) return;
    setShowBlocked(blocked);
    const t = setTimeout(() => setShowBlocked(null), 5000);
    return () => clearTimeout(t);
  }, [blocked]);
  if (!needsConfirm && !obscured && !showBlocked) return null;

  return (
    <div
      className={cn(
        "flex flex-col items-start gap-1.5",
        placement === "overlay" ? "pointer-events-none absolute left-2 top-2 z-40 max-w-[calc(100%-1rem)]" : "w-full",
      )}
      data-testid="console-host-session-notices"
    >
      {needsConfirm && (
        <div className="pointer-events-auto flex max-w-md items-center gap-2 rounded-lg bg-amber-500/95 px-3 py-2 text-xs text-black" data-testid="console-host-uac-confirm">
          <ShieldAlert className="size-4 shrink-0" />
          <span className="flex-1">An administrator prompt is open. Confirm before your taps reach it.</span>
          <Button variant="secondary" className={TEXT_BUTTON} onClick={onConfirm}>I opened this</Button>
        </div>
      )}
      {obscured && (
        <div className="pointer-events-auto max-w-md rounded-lg bg-amber-500/95 px-3 py-2 text-xs text-black" data-testid="console-host-obscured">
          Something on the page is over Remote Desktop, so clicks are not sent. Close or move the window, menu or badge that is over it, or drag Remote Desktop clear of it.
        </div>
      )}
      {showBlocked && (
        <div className="pointer-events-auto max-w-md rounded-lg bg-black/85 px-3 py-2 text-xs text-white" role="status" data-testid="console-host-blocked" data-reason={showBlocked.reason}>
          {blockedText(showBlocked, path)}
        </div>
      )}
    </div>
  );
}
