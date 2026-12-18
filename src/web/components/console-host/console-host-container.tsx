/**
 * PPM's Remote Desktop box. Which door is open (`use-remote-desktop-door.ts`) decides what it
 * shows:
 * - the ordinary door: PPM's own viewer (`renderOrdinary`), at once, whether or not the service
 *   is installed; the service's paths below only take over if that viewer cannot show a picture;
 * - the admin door, which the person asked for, picks the way in by itself
 *   (`use-console-host-path.ts`) and has no switch for it:
 *   - the service's own page over Tailscale, framed here (or in its own window when PPM is on
 *     plain HTTP), which is the only way to the sign-in, lock and UAC screens;
 *   - the relay is not offered here once the service caps it to the signed-in user's rights: admin screens
 *     open only over Tailscale, and off it the box says so (a Tailscale link, plus a way to bring the user's
 *     own session back to the machine's screen). A service older than the cap keeps the relay for this door;
 *   - PPM's own viewer again, while the service is not installed or is off.
 *
 * The frame is only ever told its size (`fit`); everything a person does happens inside it.
 *
 * "Open in new window" moves the session to a browser window of its own (`?remoteDesktopWindow=1`,
 * `remote-desktop-window-app.tsx`); while that window holds it, every box of this PPM says so
 * instead of connecting (`use-remote-desktop-window-handoff.ts`), so the host never gets two.
 */
import { useEffect, useRef, useState, type ReactNode } from "react";
import { AppWindow, Loader2, Monitor, MonitorX, RotateCw, ExternalLink } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { useConsoleHostPath } from "./use-console-host-path";
import { useRemoteDesktopDoor } from "@/components/remote-desktop/use-remote-desktop-door";
import { FRAME_ALLOW, FRAME_SANDBOX, fitMessage, intentMessage } from "./console-host-frame-messages";
import type { PathChoiceReason } from "./console-host-path-choice";
import { ConsoleHostRelayView } from "./console-host-relay-view";
import { useAdminDoorAutoReturn } from "@/components/remote-desktop/use-admin-door-auto-return";
import type { SurfaceKind } from "@/remote-viewer/transport/sealed-channel-format";
import { ConsoleHostBar, type BarNote } from "./console-host-bar";
import { parseFrameFileMessage, sendFilesToMachine } from "./console-host-file-actions";
import { onToastHiddenOverConsoleHost, useConsoleHostFrameMark } from "./console-host-frame-presence";
import { useRemoteDesktopWindowHandoff, type RemoteDesktopWindowHandoff } from "./use-remote-desktop-window-handoff";
import { ConsoleHostTailscaleLink } from "@/remote-viewer/console-host/console-host-tailscale-link";

/** Said when `window.open` gets no window back, which is how a pop-up blocker answers. */
export const POPUP_BLOCKED_TEXT = "The browser blocked the new window. Allow pop-ups for this PPM address, then press the button again.";

const BLOCKED_TEXT: Partial<Record<PathChoiceReason, string>> = {
  "tailscale-only":
    "Admin screens open only from a device on your Tailscale: the sign-in and lock screens, administrator prompts and Ctrl+Alt+Del. Through PPM this machine acts with your own account's rights only. On a device with Tailscale, if the page could not be shown inside PPM, open it in its own window below.",
  "relay-off":
    "This device cannot reach the service over Tailscale, and the service was installed to accept Tailscale only. Open Remote Desktop from a device on your tailnet.",
  "insecure-page":
    "PPM is open over plain HTTP here, so this browser offers no passkeys. Open PPM through its HTTPS address, or use a device on your tailnet.",
  "temporary-address":
    "This PPM address changes every time PPM starts, so a passkey cannot be kept for it. Set up a fixed address in Settings → Remote Access, or use a device on your tailnet.",
};

/** What the ordinary door's content is told about the machine. */
export interface OrdinaryDoorContext {
  /** The service is installed and on: "Unlock admin screens" has somewhere to go. */
  adminAvailable: boolean;
}

export function ConsoleHostContainer({ renderOrdinary, onClose, holderWindow = false }: {
  renderOrdinary: (ctx: OrdinaryDoorContext) => ReactNode;
  onClose?: () => void;
  /** This box is the separate Remote Desktop window: it holds the session, offers no new window. */
  holderWindow?: boolean;
}) {
  const handoff = useRemoteDesktopWindowHandoff({ holder: holderWindow });
  if (handoff.elsewhere) return <ElsewhereBox handoff={handoff} holderWindow={holderWindow} onClose={onClose} />;
  return <ConsoleHostBox renderOrdinary={renderOrdinary} onClose={onClose} onOpenWindow={holderWindow ? undefined : handoff.popOut} />;
}

function ConsoleHostBox({ renderOrdinary, onClose, onOpenWindow }: {
  renderOrdinary: (ctx: OrdinaryDoorContext) => ReactNode;
  onClose?: () => void;
  onOpenWindow?: () => boolean;
}) {
  const frameRef = useRef<HTMLIFrameElement | null>(null);
  const boxRef = useRef<HTMLDivElement | null>(null);
  const door = useRemoteDesktopDoor((s) => s.door);
  const ordinaryUnavailable = useRemoteDesktopDoor((s) => s.ordinaryUnavailable);
  const backToOrdinary = useRemoteDesktopDoor((s) => s.backToOrdinary);
  const { state, retry } = useConsoleHostPath(frameRef, door, ordinaryUnavailable);
  const choice = state.phase === "decided" ? state.choice : null;
  const showFrame = choice?.path === "direct";
  const origin = state.status?.directOrigin;
  const [filesOpen, setFilesOpen] = useState(false);
  const [note, setNote] = useState<BarNote | null>(null);
  // "Bring my session back" from the Tailscale-only panel: the relay, with the user's own rights, for the one thing
  // that needs no admin rights and cannot wait for a Tailscale device (nobody is signed in at the machine's screen).
  const [reclaimRelay, setReclaimRelay] = useState(false);
  useEffect(() => { if (choice?.path !== "blocked") setReclaimRelay(false); }, [choice?.path]);
  // The admin door on the relay goes back to PPM's own viewer after two quiet minutes on the desktop.
  const [relaySurface, setRelaySurface] = useState<SurfaceKind | null>(null);
  useEffect(() => { if (choice?.path !== "relay") setRelaySurface(null); }, [choice?.path]);
  useAdminDoorAutoReturn({ enabled: door === "admin" && choice?.path === "relay", surface: relaySurface, onReturn: backToOrdinary });
  // Nothing of PPM's may paint over the frame while it is on screen. A toast that cannot move
  // clear of it is hidden, and said here on PPM's strip instead.
  useConsoleHostFrameMark(showFrame, frameRef);
  useEffect(() => (showFrame ? onToastHiddenOverConsoleHost(setNote) : undefined), [showFrame]);

  // A note on the strip fades after a few seconds; an error stays a little longer.
  useEffect(() => {
    if (!note) return;
    const t = setTimeout(() => setNote(null), note.tone === "error" ? 12_000 : 6_000);
    return () => clearTimeout(t);
  }, [note]);

  // Files the framed page hands up (dropped, picked, or "fetch copied files"): PPM moves them
  // with the user's rights. Only from the frame PPM made, at the service's origin.
  useEffect(() => {
    if (!showFrame || !origin) return;
    const onMessage = (ev: MessageEvent) => {
      const req = parseFrameFileMessage(ev, origin, frameRef.current?.contentWindow);
      if (req?.kind === "drop") void sendFilesToMachine(req.files, setNote);
      else if (req?.kind === "pull") setFilesOpen(true);
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, [showFrame, origin]);

  // The admin door tells the framed page once that the person just asked for admin screens, so it can sign in
  // with no passkey when the service offers that and turn Control on. Only the admin door ever sends it.
  useEffect(() => {
    if (!showFrame || !origin || door !== "admin") return;
    frameRef.current?.contentWindow?.postMessage(intentMessage(), origin);
  }, [showFrame, origin, door]);

  // The box's size is the one thing the frame accepts from PPM.
  useEffect(() => {
    const box = boxRef.current;
    if (!showFrame || !box || !origin) return;
    const send = () => {
      const r = box.getBoundingClientRect();
      frameRef.current?.contentWindow?.postMessage(fitMessage(r.width, r.height), origin);
    };
    send();
    const ro = new ResizeObserver(send);
    ro.observe(box);
    return () => ro.disconnect();
  }, [showFrame, origin]);

  if (choice?.path === "legacy") {
    const status = state.status;
    return <>{renderOrdinary({ adminAvailable: !!status?.supported && status.service === "on" })}</>;
  }
  // Always there outside the old path: on a phone it holds the only way to close the sheet.
  const label = choice?.path === "direct" ? "Over Tailscale"
    : choice?.path === "relay" ? "Through PPM"
    : choice ? "Remote Desktop" : "Connecting…";
  const bar = (
    <ConsoleHostBar
      label={label}
      actions={choice?.path === "direct" || choice?.path === "relay"}
      note={note}
      filesOpen={filesOpen}
      onFilesOpenChange={setFilesOpen}
      onClose={onClose}
      onBackToOrdinary={door === "admin" ? backToOrdinary : undefined}
      onOpenWindow={onOpenWindow && (choice?.path === "direct" || choice?.path === "relay")
        ? () => { if (!onOpenWindow()) setNote({ text: POPUP_BLOCKED_TEXT, tone: "error" }); }
        : undefined}
    />
  );
  if (choice?.path === "relay" || reclaimRelay) {
    return (
      <div className="flex h-full w-full flex-col bg-black" data-testid="console-host-shell">
        {bar}
        <div className="min-h-0 flex-1">
          <ConsoleHostRelayView
            onClose={onClose}
            startWithControl={door === "admin"}
            onSurface={setRelaySurface}
            directOrigin={state.status?.directOrigin}
            files={{ onSendFiles: (f) => void sendFilesToMachine(f, setNote), onPullCopiedFiles: () => setFilesOpen(true) }}
          />
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full w-full flex-col bg-black" data-testid="console-host-shell">
    {bar}
    <div ref={boxRef} className="relative min-h-0 w-full flex-1 bg-black" data-testid="console-host-container" data-path={choice?.path ?? "checking"}>
      {state.frameUrl && (
        <iframe
          ref={frameRef}
          src={state.frameUrl}
          title="Remote Desktop"
          allow={FRAME_ALLOW}
          sandbox={FRAME_SANDBOX}
          data-testid="console-host-frame"
          // Kept invisible while it is only being tried, so a page that never says `ready`
          // is never shown or clicked.
          className={cn("absolute inset-0 h-full w-full border-0", !showFrame && "pointer-events-none opacity-0")}
        />
      )}
      {state.phase === "checking" && (
        <Panel>
          <Loader2 className="size-6 animate-spin opacity-70" />
          <span>Connecting…</span>
        </Panel>
      )}
      {choice?.path === "direct-window" && origin && (
        <Panel>
          <span className="max-w-sm">
            PPM is open over plain HTTP here, and a page framed inside it gets no passkeys, so Remote Desktop
            opens in its own window.
          </span>
          <Button asChild variant="secondary" className={TEXT_BUTTON}>
            <a href={origin} target="_blank" rel="noopener noreferrer" data-testid="console-host-open-window">
              <ExternalLink className="size-3.5" />Open Remote Desktop
            </a>
          </Button>
        </Panel>
      )}
      {choice?.path === "blocked" && (
        <Panel>
          <MonitorX className="size-6 opacity-70" />
          <span className="max-w-sm" data-testid="console-host-blocked">{BLOCKED_TEXT[choice.reason] ?? "Remote Desktop cannot open from here."}</span>
          <Button variant="secondary" className={TEXT_BUTTON} onClick={retry}>
            <RotateCw className="size-3.5" />Try again
          </Button>
          {choice.reclaimViaRelay && (
            <Button variant="secondary" className={TEXT_BUTTON} onClick={() => setReclaimRelay(true)} data-testid="console-host-reclaim-via-relay">
              <Monitor className="size-3.5" />Nobody at the screen? Bring my session back
            </Button>
          )}
          {/* Every reason here comes down to "use a device on your tailnet": say where. */}
          <ConsoleHostTailscaleLink origin={origin} title="On a device with Tailscale" className="w-full max-w-sm" />
        </Panel>
      )}
    </div>
    </div>
  );
}

/** In place of the viewer while another window holds the session: nothing here connects. */
function ElsewhereBox({ handoff, holderWindow, onClose }: {
  handoff: RemoteDesktopWindowHandoff;
  holderWindow: boolean;
  onClose?: () => void;
}) {
  const { elsewhere, bringBack, showOther } = handoff;
  const text = elsewhere === "open" ? "Remote Desktop is open in another window."
    : elsewhere === "closed" ? "The other Remote Desktop window was closed."
    : "Remote Desktop went back to PPM's window. You can close this one.";
  return (
    <div className="flex h-full w-full flex-col bg-black" data-testid="console-host-shell">
      <ConsoleHostBar label="Remote Desktop" actions={false} filesOpen={false} onFilesOpenChange={() => {}} onClose={onClose} />
      <div className="relative min-h-0 w-full flex-1 bg-black" data-testid="console-host-container" data-path="elsewhere" data-elsewhere={elsewhere ?? undefined}>
        <Panel>
          <AppWindow className="size-6 opacity-70" />
          <span className="max-w-sm" data-testid="console-host-elsewhere">{text}</span>
          <div className="flex flex-wrap justify-center gap-2">
            {elsewhere === "open" && showOther && !holderWindow && (
              <Button variant="secondary" className={TEXT_BUTTON} onClick={showOther} data-testid="console-host-show-window">
                <ExternalLink className="size-3.5" />Show that window
              </Button>
            )}
            <Button variant="secondary" className={TEXT_BUTTON} onClick={bringBack} data-testid="console-host-bring-back">
              <RotateCw className="size-3.5" />{elsewhere === "open" ? "Bring it back here" : "Open here"}
            </Button>
          </div>
        </Panel>
      </div>
    </div>
  );
}

function Panel({ children }: { children: ReactNode }) {
  return (
    // Scrolls on a short phone screen; the auto margins keep it centred while it fits.
    <div className="absolute inset-0 flex flex-col items-center gap-3 overflow-y-auto px-4 py-4 text-center text-sm text-white [&>:first-child]:mt-auto [&>:last-child]:mb-auto">
      {children}
    </div>
  );
}
