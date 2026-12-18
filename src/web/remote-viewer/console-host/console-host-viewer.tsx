/**
 * The whole console host viewer: the gate before a session, then the shared desktop or phone
 * screen over the console host's sealed channel, with the console host's own controls on top.
 *
 * Used in two places with the same code: the service's own page on `:8444` (direct path, built
 * into `native/ppm-console-host/ui/`), and PPM's Remote Desktop container on the relay path,
 * which hands in `/ws/console-host-relay` as the URL and PPM's settings.
 */
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { RemoteViewerDesktop } from "../remote-viewer-desktop";
import { RemoteViewerMobile } from "../remote-viewer-mobile";
import { useViewerScreenSwitch } from "../use-remote-viewer-screen";
import type { RemoteViewerConnection, RemoteViewerHost, RemoteViewerSettings } from "../remote-viewer-contract";
import type { QualityChoice } from "../../../shared/remote-desktop-quality";
import type { Path, SurfaceKind } from "../transport/sealed-channel-format";
import { localStoragePinStore, type ServicePinStore } from "../transport/service-key-pins";
import { useConsoleHostConnection } from "./use-console-host-connection";
import { consoleStatsExtra } from "./console-host-stats";
import { ADD_DEVICE_LABEL, ConsoleHostRelayCode } from "./console-host-relay-code";
import { ConsoleHostEscape, escapeReasonFor, type ConsoleHostEscapeRoutes, type EscapeReason } from "./console-host-escape";
import { MonitorSmartphone } from "@/lib/icons";
import { ConsoleHostGate, embeddingOrigin } from "./console-host-gate";
import { addDevicePpmOrigin } from "./console-host-add-device";
import { ConsoleHostSessionControls, ConsoleHostSessionNotices, cappedControlHint, isCappedSession } from "./console-host-session-bar";
import { useClickGuard, useFullscreenKeyboardLock } from "./use-click-guard";
import { ConsoleHostFileButtons, ConsoleHostFileDrop, type ConsoleHostFileHandlers } from "./console-host-file-drop";
import { ConsoleHostActionConfirm, needsActionConfirm, sensitiveActionLabel } from "./console-host-action-confirm";

export type ConsoleHostViewerSettings = RemoteViewerSettings & {
  /** Remember a chosen rung; absent when the caller keeps no such preference. */
  setQualityChoice?: (choice: QualityChoice) => void;
  setCustomQuality?: (percent: number, fps: number) => void;
};

export interface ConsoleHostViewerProps {
  /** `wss://…:8444/ws` on the direct path, PPM's `/ws/console-host-relay` on the relay. */
  url: string;
  path: Path;
  settings: ConsoleHostViewerSettings;
  /** Running inside another page's frame: turns on the click guard. */
  embedded: boolean;
  onClose?: () => void;
  /** Phone or desktop screen; `auto` takes the phone (touch) screen below `md` or when the main
   *  pointer is a finger, unless this device picked one by hand (`settings.viewerScreen`). */
  layout?: "auto" | "desktop" | "mobile";
  pins?: ServicePinStore;
  /** Where sent files go and copied files come from: PPM, which moves them with the user's own
   *  rights. Absent where there is no PPM to hand them to (the standalone page). */
  files?: ConsoleHostFileHandlers;
  /** Extra controls over the picture. */
  overlays?: ReactNode;
  /** The page puts a bar of its own above the viewer that already pads for the notch, so the
   *  phone screen's control strip must not pad for it again. */
  belowBar?: boolean;
  /** Where a capped session can send someone for what it may not do (PPM's status of the
   *  console host). Absent: only getting Tailscale is offered. */
  escapeRoutes?: ConsoleHostEscapeRoutes;
  /** The PPM address a new device should open with an "Add a device" code. Left out, it is worked
   *  out from where the viewer runs (`addDevicePpmOrigin`). */
  addDeviceOrigin?: string | null;
  /** Turn control on once, right after the session opens: the person just asked for this view to
   *  act on the machine (PPM's "Unlock admin screens"), so a Control tap would be a second ask. */
  startWithControl?: boolean;
  /** Told each time the service reports which screen it is on (`desktop`, `uac`, `lock`, …). */
  onSurface?: (kind: SurfaceKind) => void;
}

/** What the strip says about a session opened with no passkey. The name is the service's own record of the device. */
export function deviceNote(name: string | null | undefined): string {
  return name ? `Signed in as this Tailscale device (${name})` : "Signed in as this Tailscale device";
}

export function ConsoleHostViewer({
  url, path, settings, embedded, onClose, layout = "auto", pins, files, overlays, escapeRoutes, belowBar = false, addDeviceOrigin,
  startWithControl = false, onSurface,
}: ConsoleHostViewerProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const pinStore = useMemo(() => pins ?? localStoragePinStore(), [pins]);
  const { connection, console: ch } = useConsoleHostConnection(canvasRef, {
    url, path, pageOrigin: location.origin, pins: pinStore,
    qualityChoice: settings.qualityChoice, customPercent: settings.customQualityPercent,
    customFps: settings.customFps, clipboardSync: settings.clipboardSync,
  });
  const guard = useClickGuard(rootRef, ch.surface, embedded);
  // Once per session, never again: a person who turns control off keeps it off.
  const controlAsked = useRef(false);
  const setControlRef = useRef(ch.setControlEnabled);
  setControlRef.current = ch.setControlEnabled;
  useEffect(() => {
    if (ch.transportState !== "session") { controlAsked.current = false; return; }
    if (!startWithControl || controlAsked.current) return;
    controlAsked.current = true;
    setControlRef.current(true);
  }, [ch.transportState, startWithControl]);
  // The person just asked for admin screens (`startWithControl`) and the service lets this device in with no
  // passkey: sign in at once, once, so Unlock stays one tap. Once per page load: a viewer that comes back to the gate
  // (Try again, a new challenge) waits for a tap. A failure shows on the gate, which keeps its button.
  const deviceTried = useRef(false);
  const signInRef = useRef(ch.signInAsDevice);
  signInRef.current = ch.signInAsDevice;
  useEffect(() => {
    if (ch.transportState === "session") return;
    if (!startWithControl || !ch.deviceSignInOffered || deviceTried.current) return;
    deviceTried.current = true;
    void signInRef.current().catch(() => { /* the gate shows the reason and its button */ });
  }, [ch.transportState, ch.deviceSignInOffered, startWithControl]);
  const onSurfaceRef = useRef(onSurface);
  onSurfaceRef.current = onSurface;
  useEffect(() => {
    if (ch.transportState === "session") onSurfaceRef.current?.(ch.surface);
  }, [ch.surface, ch.transportState]);
  useFullscreenKeyboardLock();
  // `auto` follows the main pointer as well as the width: a foldable opened flat is tablet-wide
  // but driven by a finger (remote-viewer-screen-choice.ts). Swapping screens keeps the session.
  const screenSwitch = useViewerScreenSwitch(settings.viewerScreen, layout === "auto" ? settings.setViewerScreen : undefined);
  const mobile = layout === "mobile" || (layout === "auto" && screenSwitch.screen === "mobile");

  // Remember a chosen rung where the caller keeps one; the console host itself starts each
  // session on its own default, so the choice is re-sent when the session opens.
  // A refusal of what only the machine's full rights can do opens a panel with the way there.
  // The service names the surface, not the action, so the last Ctrl+Alt+Del or privacy request
  // (within a few seconds) says which one it was.
  const [escape, setEscape] = useState<EscapeReason | null>(null);
  const lastAction = useRef<{ kind: "sas" | "privacy"; at: number } | null>(null);
  const blocked = ch.lastBlocked;
  useEffect(() => {
    if (!blocked || blocked.reason !== "needs-direct") return;
    const recent = lastAction.current && blocked.at - lastAction.current.at < 3_000 ? lastAction.current.kind : null;
    setEscape({ kind: escapeReasonFor(blocked.surface, recent), at: blocked.at });
  }, [blocked]);

  const conn: RemoteViewerConnection = {
    ...connection,
    setPrivacyOn: (on) => { if (on) lastAction.current = { kind: "privacy", at: Date.now() }; connection.setPrivacyOn(on); },
    setQuality: (choice) => { settings.setQualityChoice?.(choice); connection.setQuality(choice); },
    setCustomQuality: (percent, fps) => { settings.setCustomQuality?.(percent, fps); connection.setCustomQuality(percent, fps); },
  };

  const caps = ch.session?.caps;
  const capped = isCappedSession(ch.session);
  // "Add a device": a session with full rights (direct or relay, never the tunnel door) may let
  // another device in through PPM, when the service says it gives codes. An older service says
  // `enrollCode: false` on the relay, so its viewers never see a button that would be refused.
  const addDevice = (path === "direct" || path === "relay") && caps?.enrollCode ? ch.requestRelayCode : undefined;
  // The PPM the new device should open; read once, the page's own address does not change.
  const [ppmOrigin] = useState(() => addDeviceOrigin !== undefined ? addDeviceOrigin
    : addDevicePpmOrigin({ path, embedded, pageOrigin: location.origin, embeddingOrigin: embeddingOrigin() }));
  const host: RemoteViewerHost = {
    display: ch.display,
    codecs: [],
    hostModes: [],
    canResizeHost: false,
    audioReason: caps && !caps.audio ? "The machine has no sound to send." : null,
    privacyReason: caps && !caps.privacy ? "The black screen is not available on this machine."
      : capped ? "Privacy mode needs the machine's full rights. Open Remote Desktop over Tailscale." : null,
    privacyCanBlank: caps?.privacy ?? false,
    // The machine can do it, this session may not: a tap says where it can be done.
    onPrivacyUnavailable: caps?.privacy && capped ? () => setEscape({ kind: "privacy", at: Date.now() }) : undefined,
    cursorToggle: (caps as { cursor?: boolean } | undefined)?.cursor === true,
    clipboardFix: null,
    statsExtra: consoleStatsExtra(ch.stats, ch.rttMs),
    menuNote: ch.session?.auth === "tailscale-device" ? deviceNote(ch.session.device)
      : ch.passkeyId ? `This device's passkey: ${ch.passkeyId}` : null,
    // Also in the menu, under the same name as the strip's button.
    menuActions: addDevice
      ? [{ id: "relay-code", label: ADD_DEVICE_LABEL, icon: <MonitorSmartphone className="size-3.5" />, onSelect: addDevice }]
      : [],
  };

  if (ch.transportState !== "session") {
    return (
      <div ref={rootRef} className="h-full w-full">
        <ConsoleHostGate
          state={ch.transportState}
          detail={ch.detail}
          path={path}
          onScan={ch.scan}
          deviceOffered={ch.deviceSignInOffered}
          onSignInAsDevice={ch.signInAsDevice}
          onEnroll={ch.enroll}
          onReconnect={ch.reconnect}
          reclaimOffer={ch.reclaimOffer}
          reclaiming={ch.reclaiming}
          onReclaim={ch.reclaim}
          preferScan={embedded}
          tailscaleOrigin={escapeRoutes?.directOrigin}
        />
      </div>
    );
  }

  const inputEnabled = ch.controlEnabled && guard.allowed;
  // On the relay the service asks for a fingerprint per action on sensitive surfaces; offering the
  // scan up front saves the first click from being refused. Hidden while a confirmation is open.
  const confirmOpen = ch.confirm.open && ch.confirm.open.surface === ch.surface;
  const confirmOffered = (caps as { confirm?: boolean } | undefined)?.confirm === true;
  const actionConfirmOffered = confirmOffered
    && needsActionConfirm(path, ch.surface) && !confirmOpen && !ch.confirm.needed;
  const sas = caps?.sas ? () => { lastAction.current = { kind: "sas", at: Date.now() }; ch.sas(); } : undefined;
  // In the strip above the picture: nothing that stays on screen may cover the host's own
  // controls (its Start button and taskbar at the bottom, a window's buttons in a corner).
  const controls = (
    <ConsoleHostSessionControls
      path={path}
      surface={ch.surface}
      controlEnabled={ch.controlEnabled}
      onSetControl={ch.setControlEnabled}
      onSas={sas}
      onLock={(caps as { lock?: boolean } | undefined)?.lock === true ? ch.lock : undefined}
      compact={mobile}
      onApproveAction={actionConfirmOffered ? () => ch.requestConfirm("click") : undefined}
      controlHint={cappedControlHint(capped, ch.surface)}
      onControlBlocked={() => setEscape({ kind: escapeReasonFor(ch.surface), at: Date.now() })}
      onAddDevice={addDevice}
      signedInNote={ch.session?.auth === "tailscale-device" ? deviceNote(ch.session.device) : undefined}
    />
  );
  const fileButtons = files ? <ConsoleHostFileButtons {...files} compact={mobile} /> : null;
  const notices = (
    <ConsoleHostSessionNotices
      path={path}
      // needs-direct gets the panel with a way out instead of the short notice.
      blocked={blocked && blocked.reason !== "needs-direct" ? blocked : null}
      needsConfirm={guard.needsConfirm}
      onConfirm={guard.confirm}
      obscured={guard.obscured}
      placement={mobile ? "inline" : "overlay"}
    />
  );

  const needed = ch.confirm.needed;
  const extra = (
    <>
      {!mobile && notices}
      {/* Only a service that offers per-action confirmation (`caps.confirm`) ever gets a prompt. */}
      {needed && confirmOffered && (
        <ConsoleHostActionConfirm
          label={sensitiveActionLabel(ch.confirm.challenge?.surface ?? needed.surface, needed.kind, ch.confirm.challenge?.process)}
          onApprove={ch.approveConfirm}
          onCancel={ch.dismissConfirm}
          compact={mobile}
        />
      )}
      {files && <ConsoleHostFileDrop onSendFiles={files.onSendFiles} />}
      {/* Keyed by the code: a new one starts with no "Copied" left over from the last. */}
      <ConsoleHostRelayCode key={ch.relayCode.status === "ready" ? ch.relayCode.code : "pending"} state={ch.relayCode} onRetry={ch.requestRelayCode} onScan={ch.scanForRelayCode} onClose={ch.dismissRelayCode} ppmOrigin={ppmOrigin} directOrigin={location.origin} compact={mobile} />
      {escape && <ConsoleHostEscape reason={escape} path={path} routes={escapeRoutes} onClose={() => setEscape(null)} compact={mobile} />}
      {overlays}
    </>
  );

  return (
    <div
      ref={rootRef}
      className="h-full w-full"
      data-testid="console-host-viewer"
      data-path={path}
      // Focus inside (the enrol gate, the toolbar, the picture) owns the keyboard: PPM's shortcuts
      // stand aside (src/web/lib/keyboard-owner.ts).
      data-keyboard-owner="remote-viewer"
      // What is on the wire, for diagnostics and the end-to-end tests.
      data-video-codec={ch.video?.codec}
      data-first-key={ch.video ? String(ch.video.firstKey) : undefined}
      data-decoder={connection.decoderStatus}
      data-encoder={ch.stats?.encoder}
      data-quality={connection.quality.preset}
    >
      {mobile ? (
        <RemoteViewerMobile
          canvasRef={canvasRef}
          connection={conn}
          settings={settings}
          host={host}
          onClose={onClose ?? (() => {})}
          inputEnabled={inputEnabled}
          onSas={sas}
          overlays={extra}
          controlsTop={<>{controls}{fileButtons}{notices}</>}
          controlsTopSafeArea={!belowBar}
          onUseDesktopControls={screenSwitch.switchToDesktop}
        />
      ) : (
        <RemoteViewerDesktop
          canvasRef={canvasRef}
          connection={conn}
          settings={settings}
          host={host}
          inputEnabled={inputEnabled}
          overlays={extra}
          controlsStart={controls}
          controlsEnd={fileButtons}
          onUseTouchControls={screenSwitch.switchToTouch}
        />
      )}
    </div>
  );
}
