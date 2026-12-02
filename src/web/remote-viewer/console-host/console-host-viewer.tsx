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
import type { RemoteViewerConnection, RemoteViewerHost, RemoteViewerSettings } from "../remote-viewer-contract";
import type { QualityChoice } from "../../../shared/remote-desktop-quality";
import type { Path } from "../transport/sealed-channel-format";
import { localStoragePinStore, type ServicePinStore } from "../transport/service-key-pins";
import { useConsoleHostConnection } from "./use-console-host-connection";
import { consoleStatsExtra } from "./console-host-stats";
import { ConsoleHostRelayCode } from "./console-host-relay-code";
import { KeyRound } from "@/lib/icons";
import { ConsoleHostGate } from "./console-host-gate";
import { ConsoleHostSessionBar, cappedControlHint, isCappedSession } from "./console-host-session-bar";
import { useClickGuard, useFullscreenKeyboardLock } from "./use-click-guard";
import { ConsoleHostFileDrop, type ConsoleHostFileHandlers } from "./console-host-file-drop";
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
  /** Phone or desktop screen; `auto` follows the width (the `md` breakpoint). */
  layout?: "auto" | "desktop" | "mobile";
  pins?: ServicePinStore;
  /** Where sent files go and copied files come from: PPM, which moves them with the user's own
   *  rights. Absent where there is no PPM to hand them to (the standalone page). */
  files?: ConsoleHostFileHandlers;
  /** Extra controls over the picture. */
  overlays?: ReactNode;
}

const PHONE_QUERY = "(max-width: 767px)";

function usePhoneWidth(): boolean {
  const [phone, setPhone] = useState(() => typeof matchMedia !== "undefined" && matchMedia(PHONE_QUERY).matches);
  useEffect(() => {
    if (typeof matchMedia === "undefined") return;
    const mq = matchMedia(PHONE_QUERY);
    const on = () => setPhone(mq.matches);
    mq.addEventListener("change", on);
    return () => mq.removeEventListener("change", on);
  }, []);
  return phone;
}

export function ConsoleHostViewer({
  url, path, settings, embedded, onClose, layout = "auto", pins, files, overlays,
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
  useFullscreenKeyboardLock();
  const phone = usePhoneWidth();
  const mobile = layout === "mobile" || (layout === "auto" && phone);

  // Remember a chosen rung where the caller keeps one; the console host itself starts each
  // session on its own default, so the choice is re-sent when the session opens.
  const conn: RemoteViewerConnection = {
    ...connection,
    setQuality: (choice) => { settings.setQualityChoice?.(choice); connection.setQuality(choice); },
    setCustomQuality: (percent, fps) => { settings.setCustomQuality?.(percent, fps); connection.setCustomQuality(percent, fps); },
  };

  const caps = ch.session?.caps;
  const capped = isCappedSession(ch.session, path);
  const host: RemoteViewerHost = {
    display: ch.display,
    codecs: [],
    hostModes: [],
    canResizeHost: false,
    audioReason: caps && !caps.audio ? "The machine has no sound to send." : null,
    privacyReason: caps && !caps.privacy ? "The black screen is not available on this machine."
      : capped ? "Privacy mode needs the machine's full rights. Open Remote Desktop over Tailscale." : null,
    privacyCanBlank: caps?.privacy ?? false,
    cursorToggle: (caps as { cursor?: boolean } | undefined)?.cursor === true,
    clipboardFix: null,
    statsExtra: consoleStatsExtra(ch.stats, ch.rttMs),
    // Only a direct session may ask for a relay code, and only when the service says it gives them.
    menuActions: path === "direct" && caps?.enrollCode
      ? [{ id: "relay-code", label: "Code for PPM (relay)", icon: <KeyRound className="size-3.5" />, onSelect: ch.requestRelayCode }]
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
          onEnroll={ch.enroll}
          onReconnect={ch.reconnect}
          preferScan={embedded}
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
  const sas = caps?.sas ? ch.sas : undefined;
  const bar = (
    <ConsoleHostSessionBar
      path={path}
      surface={ch.surface}
      controlEnabled={ch.controlEnabled}
      onSetControl={ch.setControlEnabled}
      onSas={sas}
      blocked={ch.lastBlocked}
      needsConfirm={guard.needsConfirm}
      onConfirm={guard.confirm}
      obscured={guard.obscured}
      compact={mobile}
      onApproveAction={actionConfirmOffered ? () => ch.requestConfirm("click") : undefined}
      controlHint={cappedControlHint(capped, ch.surface)}
    />
  );

  const needed = ch.confirm.needed;
  const extra = (
    <>
      {bar}
      {/* Only a service that offers per-action confirmation (`caps.confirm`) ever gets a prompt. */}
      {needed && confirmOffered && (
        <ConsoleHostActionConfirm
          label={sensitiveActionLabel(ch.confirm.challenge?.surface ?? needed.surface, needed.kind, ch.confirm.challenge?.process)}
          onApprove={ch.approveConfirm}
          onCancel={ch.dismissConfirm}
          compact={mobile}
        />
      )}
      {files && <ConsoleHostFileDrop {...files} compact={mobile} />}
      <ConsoleHostRelayCode state={ch.relayCode} onRetry={ch.requestRelayCode} onClose={ch.dismissRelayCode} compact={mobile} />
      {overlays}
    </>
  );

  return (
    <div
      ref={rootRef}
      className="h-full w-full"
      data-testid="console-host-viewer"
      data-path={path}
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
        />
      ) : (
        <RemoteViewerDesktop
          canvasRef={canvasRef}
          connection={conn}
          settings={settings}
          host={host}
          inputEnabled={inputEnabled}
          overlays={extra}
        />
      )}
    </div>
  );
}
