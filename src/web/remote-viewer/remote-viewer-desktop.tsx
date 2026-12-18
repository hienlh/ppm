/**
 * The desktop viewer screen: canvas, pointer/keyboard capture, toolbar, stats, clipboard notice
 * and the custom-quality dialog. Shared by PPM's floating window and the console host's page;
 * each hands it a connection, its settings and what it knows about the host
 * (`remote-viewer-contract.ts`), so nothing here knows which transport carries the picture.
 *
 * Every control that stays on screen lives in the strip above the picture, never over it: the
 * picture is the host's own screen, and a button floating on it hides and swallows clicks meant
 * for the host's own controls (the Windows Start button, the taskbar, a window's close button in
 * a corner). Only notices that come and go are drawn over the picture.
 */
import { useMemo, useState, type ReactNode } from "react";
import { RotateCw, MonitorX, Hand } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useRemoteInputCapture } from "./use-remote-input-capture";
import { RemoteDesktopStatsOverlay } from "./remote-desktop-stats-overlay";
import { RemoteDesktopClipboardNotice } from "./remote-desktop-clipboard-notice";
import { RemoteDesktopToolbar } from "./remote-desktop-toolbar";
import { canvasCssSize } from "./remote-desktop-view-style";
import { useRemoteDesktopRecorder } from "./use-remote-desktop-recorder";
import { saveCanvasScreenshot } from "./remote-desktop-recording";
import { RemoteDesktopCustomQualityDialog } from "./remote-desktop-custom-quality-dialog";
import { RemoteDesktopInputBlockedBar } from "./remote-desktop-input-blocked-bar";
import { RemoteDesktopSecureScreenPanel } from "./remote-desktop-secure-screen-panel";
import { UnlockAdminToolbarButton } from "./remote-desktop-unlock-admin";
import type { RemoteViewerConnection, RemoteViewerHost, RemoteViewerSettings } from "./remote-viewer-contract";

export interface RemoteViewerDesktopProps {
  canvasRef: React.RefObject<HTMLCanvasElement | null>;
  connection: RemoteViewerConnection;
  settings: RemoteViewerSettings;
  host: RemoteViewerHost;
  /** False keeps the picture but sends no pointer or key: a view-only session. */
  inputEnabled?: boolean;
  /** Rendered last over the picture: things that come and go (notices, prompts, a drop target). */
  overlays?: ReactNode;
  /** The host's own controls for the strip above the picture: left, and right before the toolbar. */
  controlsStart?: ReactNode;
  controlsEnd?: ReactNode;
  /** Switches this device to the touch screen; offered in the settings menu when given
   *  (`useViewerScreenSwitch` gives it only on a device with a touch screen). */
  onUseTouchControls?: () => void;
}

export function RemoteViewerDesktop({
  canvasRef, connection, settings, host, inputEnabled = true, overlays, controlsStart, controlsEnd, onUseTouchControls,
}: RemoteViewerDesktopProps) {
  const {
    connState, decoderStatus, sendMessage, reconnect,
    getFrameCount, getTotalBytes, frameSize, quality, setQuality, setCustomQuality,
    showCursor, setShowCursor, codec, setCodec, audioOn, setAudioOn, getAudioTracks,
    privacyOn, privacyError, setPrivacyOn,
    hostModeId, hostOriginalModeId, resolutionError, setHostMode, inputBlocked, showDesktopError, secureScreen,
    pendingHostClipboard, clearHostClipboard, sendClipboard, requestHostClipboard,
  } = connection;
  const { viewStyle, customScale, clipboardSync } = settings;
  const [customQualityOpen, setCustomQualityOpen] = useState(false);
  const [pasteAttempted, setPasteAttempted] = useState(false);

  // Stable object: `useRemoteInputCapture` lists it as an effect dependency, so a fresh literal
  // per render would re-bind every canvas listener on every render.
  //
  // Undefined with sync off, which is the whole implementation of the toggle: the hook then
  // stops exempting Ctrl+V from `preventDefault` and forwards it as an ordinary keystroke, so
  // the host pastes its *own* clipboard and no text crosses the connection either way.
  const clipboardHooks = useMemo(() => (clipboardSync ? {
    onPasteText: (text: string, shift: boolean) => { setPasteAttempted(true); sendClipboard(text, true, shift); },
    onCopyCombo: requestHostClipboard,
  } : undefined), [clipboardSync, sendClipboard, requestHostClipboard]);

  useRemoteInputCapture(canvasRef, sendMessage, connState === "streaming" && inputEnabled, clipboardHooks);

  // The recorder muxes the session audio in when it is playing, so one file carries both.
  const recorder = useRemoteDesktopRecorder(canvasRef, getAudioTracks);

  // null in `adaptive` (and before the first frame): the canvas keeps its `max-*-full` classes
  // and the browser fits it, which is the path this viewer has always been on.
  const cssSize = canvasCssSize(viewStyle, customScale, frameSize);

  const overlayMessage = viewerOverlayMessage(connection);

  // The host's own items, then the switch to the touch screen (last: it leaves this screen).
  const menuActions = useMemo(() => [
    ...(host.menuActions ?? []),
    ...(onUseTouchControls
      ? [{ id: "touch-controls", label: "Use touch controls", icon: <Hand className="size-3.5" />, onSelect: onUseTouchControls }]
      : []),
  ], [host.menuActions, onUseTouchControls]);

  return (
    <div
      className="flex h-full w-full flex-col bg-black"
      data-testid="remote-desktop-window"
      data-conn-state={connState}
      // Focus inside owns the keyboard: PPM's shortcuts stand aside (src/web/lib/keyboard-owner.ts).
      data-keyboard-owner="remote-viewer"
    >
      <div
        className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-white/10 bg-neutral-900 px-1.5 py-1"
        data-testid="remote-desktop-controls-bar"
      >
        {controlsStart}
        <div className="ml-auto flex flex-wrap items-center justify-end gap-1.5">
          {controlsEnd}
          {host.onUnlockAdmin && <UnlockAdminToolbarButton onClick={host.onUnlockAdmin} />}
          <RemoteDesktopToolbar
            displays={host.display.displays}
            currentDisplayId={host.display.current?.id}
            onSelectDisplay={host.display.select}
            quality={quality}
            qualityChoice={settings.qualityChoice}
            onSetQuality={setQuality}
            onOpenCustomQuality={() => setCustomQualityOpen(true)}
            codecs={host.codecs}
            codec={codec}
            onSetCodec={setCodec}
            hostModes={host.hostModes}
            hostModeId={hostModeId}
            hostOriginalModeId={hostOriginalModeId}
            onSetHostMode={setHostMode}
            canResizeHost={host.canResizeHost}
            resolutionError={resolutionError}
            viewStyle={viewStyle}
            customScale={customScale}
            onSetViewStyle={settings.setViewStyle}
            onSetCustomScale={settings.setCustomScale}
            showCursor={showCursor}
            onSetShowCursor={setShowCursor}
            cursorToggle={host.cursorToggle !== false}
            menuActions={menuActions}
            onPrivacyUnavailable={host.onPrivacyUnavailable}
            menuNote={host.menuNote}
            audioOn={audioOn}
            audioReason={host.audioReason}
            onSetAudioOn={setAudioOn}
            privacyOn={privacyOn}
            privacyReason={privacyError ?? host.privacyReason}
            privacyCanBlank={host.privacyCanBlank}
            onSetPrivacyOn={setPrivacyOn}
            recording={recorder.recording}
            recordingElapsedSec={recorder.elapsedSec}
            recordingSupported={recorder.supported}
            onToggleRecording={recorder.toggle}
            onScreenshot={() => void saveCanvasScreenshot(canvasRef.current)}
            clipboardEnabled={clipboardSync}
            onSetClipboardEnabled={settings.setClipboardSync}
            statsVisible={settings.statsVisible}
            onToggleStats={settings.toggleStats}
          />
        </div>
      </div>
      <div className="relative flex min-h-0 w-full flex-1 items-center justify-center" data-testid="remote-desktop-picture-area">
      {/* The scroll container is a child rather than this root, because the overlays below are
          absolutely positioned against the root — inside a scroller they would scroll away with
          the picture. `m-auto` on the canvas rather than `justify-center` on the box: centring
          an oversized child with `justify-content` puts half the overflow *before* the scroll
          origin, where no scrollbar can reach it (the top-left of a 1:1 3440×1440 capture in a
          small window). Auto margins collapse to 0 when the child overflows, so both work. */}
      <div className={cn("flex h-full w-full", cssSize ? "overflow-auto" : "overflow-hidden")}>
        <canvas
          ref={canvasRef}
          data-testid="remote-desktop-canvas"
          data-view-style={viewStyle}
          className={cn("m-auto outline-none", !cssSize && "max-h-full max-w-full")}
          style={cssSize ? { width: cssSize.width, height: cssSize.height } : undefined}
        />
      </div>
      <RemoteDesktopStatsOverlay
        visible={settings.statsVisible}
        canvasRef={canvasRef}
        getFrameCount={getFrameCount}
        getTotalBytes={getTotalBytes}
        extra={host.statsExtra}
      />
      <RemoteDesktopInputBlockedBar
        blocked={inputBlocked}
        onShowDesktop={host.canShowDesktop ? () => sendMessage({ type: "showDesktop" }) : undefined}
        showDesktopError={showDesktopError}
        onUnlockAdmin={host.onUnlockAdmin}
      />
      <RemoteDesktopSecureScreenPanel active={secureScreen} onUnlockAdmin={host.onUnlockAdmin} />
      {/* Only after a real paste attempt: a host with no clipboard tool is not worth a warning
          until the user actually reaches for it. */}
      <RemoteDesktopClipboardNotice
        pendingText={pendingHostClipboard}
        onDismiss={clearHostClipboard}
        missingToolAction={pasteAttempted ? host.clipboardFix : null}
        onRunCommand={host.onRunCommand}
        onDismissMissingTool={() => setPasteAttempted(false)}
      />
      <RemoteDesktopCustomQualityDialog
        open={customQualityOpen}
        onOpenChange={setCustomQualityOpen}
        percent={settings.customQualityPercent}
        fps={settings.customFps}
        more={settings.customQualityMore}
        onSetMore={settings.setCustomQualityMore}
        onCommit={setCustomQuality}
        frameSize={frameSize}
      />
      {overlays}
      {overlayMessage && (
        <ViewerStateOverlay
          message={overlayMessage}
          canReconnect={(connState === "error" || connState === "closed") && decoderStatus !== "unsupported"}
          onReconnect={reconnect}
        />
      )}
      </div>
    </div>
  );
}

/** What covers the picture while there is none to show, or null while streaming. */
export function viewerOverlayMessage(c: Pick<RemoteViewerConnection, "connState" | "errorMessage" | "decoderStatus" | "decoderErrorMessage">): string | null {
  if (c.decoderStatus === "unsupported") return c.decoderErrorMessage;
  if (c.connState === "error") return c.errorMessage;
  if (c.connState === "closed") return "Disconnected";
  if (c.connState === "connecting") return "Connecting…";
  return null;
}

export function ViewerStateOverlay({ message, canReconnect, onReconnect }: {
  message: string;
  canReconnect: boolean;
  onReconnect: () => void;
}) {
  return (
    <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-black/70 text-sm text-white">
      <MonitorX className="size-6 opacity-70" />
      <span className="max-w-sm px-4 text-center">{message}</span>
      {canReconnect && (
        <button
          onClick={onReconnect}
          className="flex items-center gap-1.5 rounded-md bg-white/10 px-3 py-1.5 hover:bg-white/20"
        >
          <RotateCw className="size-3.5" /> Reconnect
        </button>
      )}
    </div>
  );
}
