/**
 * The phone viewer screen: canvas on a pinch-zoom/pan stage, the touch gesture engine
 * (`use-remote-desktop-touch`), the virtual keyboard, the key bar and the bottom toolbar.
 * Shared by PPM's full-screen sheet and the console host's page; it is handed a connection,
 * settings and host knowledge (`remote-viewer-contract.ts`) and owns presentation and input
 * wiring only.
 *
 * The stage (the picture) is fitted between the host's control strip at the top and the bottom
 * bar, never under them: a control drawn over the picture hides the host's own (the Windows Start
 * button and taskbar at the bottom, a window's buttons in the top corners) and takes the tap meant
 * for them. Panels that open on demand (More, the key bar's extras) still lie over it.
 */
import { useRef, useState, useCallback, type ReactNode } from "react";
import { useVisualViewport } from "@/hooks/use-visual-viewport";
import { useElementHeight } from "@/hooks/use-element-height";
import { useRemoteDesktopTouch, type RemoteDesktopInputMode } from "./use-remote-desktop-touch";
import { useRemoteDesktopVirtualKeyboard } from "./use-remote-desktop-virtual-keyboard";
import { RemoteDesktopMobileToolbar } from "./remote-desktop-mobile-toolbar";
import { nextQualityChoice, shortQualityLabel } from "../../shared/remote-desktop-quality";
import { RemoteDesktopMobileKeyBar } from "./remote-desktop-mobile-key-bar";
import { RemoteDesktopMobileSettings } from "./remote-desktop-mobile-settings";
import { useRemoteDesktopRecorder } from "./use-remote-desktop-recorder";
import { saveCanvasScreenshot } from "./remote-desktop-recording";
import { RemoteDesktopInputBlockedBar } from "./remote-desktop-input-blocked-bar";
import { RemoteDesktopSecureScreenPanel } from "./remote-desktop-secure-screen-panel";
import { UnlockAdminCadPrompt } from "./remote-desktop-unlock-admin";
import { RemoteDesktopStatsOverlay } from "./remote-desktop-stats-overlay";
import { letterboxedContentRect } from "./remote-desktop-coords";
import { CURSOR_SIZE_PX } from "./remote-desktop-cursor-size";
import { RemoteDesktopClipboardNotice } from "./remote-desktop-clipboard-notice";
import { ViewerStateOverlay, viewerOverlayMessage } from "./remote-viewer-desktop";
import { MousePointer2 } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { RemoteViewerConnection, RemoteViewerHost, RemoteViewerSettings } from "./remote-viewer-contract";

export interface RemoteViewerMobileProps {
  canvasRef: React.RefObject<HTMLCanvasElement | null>;
  connection: RemoteViewerConnection;
  settings: RemoteViewerSettings;
  host: RemoteViewerHost;
  onClose: () => void;
  /** False keeps the picture and zoom but sends no tap or key: a view-only session. */
  inputEnabled?: boolean;
  /** A real Ctrl+Alt+Del: given by the console host, whose service can raise one. */
  onSas?: () => void;
  /** Rendered over the stage, under the toolbar: things that come and go (notices, prompts). */
  overlays?: ReactNode;
  /** The host's own controls, in a strip above the stage. */
  controlsTop?: ReactNode;
  /** The strip is at the top of the screen and pads for the notch. False when the page puts a
   *  bar of its own above the viewer that already does (PPM's relay view). */
  controlsTopSafeArea?: boolean;
  /** Switches this device to the desktop screen; offered in More when given
   *  (`useViewerScreenSwitch` gives it only where that screen fits). */
  onUseDesktopControls?: () => void;
}

export function RemoteViewerMobile({
  canvasRef, connection, settings, host, onClose, inputEnabled = true, onSas, overlays, controlsTop, controlsTopSafeArea = true, onUseDesktopControls,
}: RemoteViewerMobileProps) {
  // The strip above and the bar below take their own room: the stage ends where they begin.
  const [topStripRef, topStripHeight] = useElementHeight<HTMLDivElement>();
  const [bottomBarRef, bottomBarHeight] = useElementHeight<HTMLDivElement>();
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mode: RemoteDesktopInputMode = settings.touchInputMode;
  const { setTouchInputMode } = settings;
  const [keyBarOpen, setKeyBarOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const display = host.display;
  // Without a real Ctrl+Alt+Del (`onSas`), the key offers the way to one when the host has it.
  const { onUnlockAdmin } = host;
  const [cadPromptOpen, setCadPromptOpen] = useState(false);
  const keyBarSas = onSas ?? (onUnlockAdmin ? () => setCadPromptOpen(true) : undefined);

  const {
    connState, decoderStatus, sendMessage, reconnect,
    getTotalBytes, getFrameCount, setQuality, showCursor, setShowCursor,
    audioOn, setAudioOn, getAudioTracks, privacyOn, privacyError, setPrivacyOn,
    hostModeId, hostOriginalModeId, resolutionError, setHostMode, inputBlocked, showDesktopError, secureScreen,
    pendingHostClipboard, clearHostClipboard, sendClipboard, requestHostClipboard,
  } = connection;
  const { clipboardSync, qualityChoice, cursorSize } = settings;
  const cursorPx = CURSOR_SIZE_PX[cursorSize];
  const streaming = connState === "streaming";
  const inputLive = streaming && inputEnabled;

  // The toolbar's Right click button: on until the next one-finger tap uses it.
  const [rightClickArmed, setRightClickArmed] = useState(false);
  const disarmRightClick = useCallback(() => setRightClickArmed(false), []);
  const { transform, virtualCursor, clickFeedback, resetZoom } = useRemoteDesktopTouch({
    containerRef,
    canvasRef,
    mode,
    sendMessage,
    enabled: inputLive,
    rightClickArmed,
    onRightClickUsed: disarmRightClick,
  });
  // A phone paste goes through the *host clipboard* rather than being typed character by
  // character: typing is subject to the host's IME (a Telex host rewrites "World" as "ửold"),
  // and a pasted URL or token is exactly the text that must survive verbatim. The server falls
  // back to typing by itself when the host has no clipboard tool.
  const [pasteAttempted, setPasteAttempted] = useState(false);
  // Undefined with sync off, which is how the toggle is implemented on this surface: the
  // virtual keyboard then lets the `paste` event's own default action stand (i.e. nothing
  // leaves the device), and the key bar's Ctrl+V button still pastes the *host's* clipboard.
  const onPasteText = useCallback((text: string) => {
    setPasteAttempted(true);
    sendClipboard(text, true);
  }, [sendClipboard]);
  const recorder = useRemoteDesktopRecorder(canvasRef, getAudioTracks);
  // The key bar's sticky Ctrl/Alt/Win: while one is down, a letter typed on the soft keyboard
  // is sent as its key code so the host sees a shortcut, not a typed character.
  const stickyHeldRef = useRef<ReadonlySet<string>>(new Set());
  const onStickyHeldChange = useCallback((held: ReadonlySet<string>) => { stickyHeldRef.current = held; }, []);
  const comboHeld = useCallback(() => [...stickyHeldRef.current].some((code) => code !== "ShiftLeft"), []);
  const { inputRef: keyboardInputRef, show: showKeyboard } =
    useRemoteDesktopVirtualKeyboard(sendMessage, inputLive, clipboardSync ? onPasteText : undefined, comboHeld);

  // Lifts the toolbar/key-bar row above the on-screen keyboard instead of the whole sheet
  // shrinking to make room for it (see remote-desktop-mobile-sheet.tsx's header comment).
  const viewportInsets = useVisualViewport(true);
  const keyboardInset = viewportInsets?.keyboardInset ?? 0;

  const toggleMode = useCallback(() => setTouchInputMode(mode === "mouse" ? "touch" : "mouse"), [mode, setTouchInputMode]);
  // The host's own items, then the switch to the desktop screen (last: it leaves this screen).
  const menuActions = [
    ...(host.menuActions ?? []),
    ...(onUseDesktopControls
      ? [{ id: "desktop-controls", label: "Use desktop controls", icon: <MousePointer2 className="size-3.5" />, onSelect: onUseDesktopControls }]
      : []),
  ];
  const openKeyboard = useCallback(() => { showKeyboard(); setKeyBarOpen(true); }, [showKeyboard]);

  const overlayMessage = viewerOverlayMessage(connection);

  const stageStyle = { transform: `translate(${transform.panX}px, ${transform.panY}px) scale(${transform.scale})` };

  // Positions the virtual-cursor marker (mouse mode) at the video's actual displayed pixel,
  // not a raw percentage of the stage — the canvas is letterboxed (object-contain) inside the
  // stage whenever the capture's aspect ratio doesn't match the phone's, so a naive `left:
  // xFrac*100%` would land inside the letterbox bars instead of on the video. Mirrors exactly
  // what the gesture engine does for hit-testing (`letterboxedContentRect`), just forward
  // instead of inverse. Reading layout here (not in an effect) is fine: it only feeds a cosmetic
  // overlay position, recomputed on every render the cursor itself changes, which already
  // happens on every drag frame. The right-click ring is placed the same way.
  const stagePosition = (frac: { xFrac: number; yFrac: number }) => {
    const canvas = canvasRef.current;
    if (!containerRef.current || !canvas?.width || !canvas.height) {
      return { left: `${frac.xFrac * 100}%`, top: `${frac.yFrac * 100}%` };
    }
    const box = containerRef.current.getBoundingClientRect();
    const videoRect = letterboxedContentRect({ left: 0, top: 0, width: box.width, height: box.height }, canvas.width, canvas.height);
    return { left: `${videoRect.left + frac.xFrac * videoRect.width}px`, top: `${videoRect.top + frac.yFrac * videoRect.height}px` };
  };
  const { left: cursorLeft, top: cursorTop } = stagePosition(virtualCursor ?? { xFrac: 0.5, yFrac: 0.5 });

  return (
    <div className="relative h-full w-full bg-black" data-testid="remote-desktop-mobile-view" data-conn-state={connState} data-keyboard-owner="remote-viewer">
      {/* Shrinks to the space above the on-screen keyboard (`bottom: keyboardInset`) so the
          whole desktop stays visible, just smaller — `object-contain` on the canvas then
          refits the video into whatever's left. `top:0` + explicit `bottom` (not `inset-0`) is
          what lets `bottom` do that shrinking; gesture hit-testing reads this element's own
          `getBoundingClientRect()` fresh per gesture, so it stays correct as the box resizes. */}
      {controlsTop && (
        <div
          ref={topStripRef}
          className={cn(
            "absolute inset-x-0 top-0 z-40 flex flex-wrap items-center gap-1.5 bg-neutral-900 px-2 pb-1.5",
            controlsTopSafeArea ? "pt-[calc(env(safe-area-inset-top,0px)+0.375rem)]" : "pt-1.5",
          )}
          data-testid="remote-desktop-mobile-controls-strip"
        >
          {controlsTop}
        </div>
      )}
      <div
        ref={containerRef}
        className="absolute inset-x-0 flex items-center justify-center overflow-hidden"
        style={{ touchAction: "none", top: controlsTop ? topStripHeight : 0, bottom: keyboardInset + bottomBarHeight }}
        data-testid="remote-desktop-mobile-stage-container"
      >
        {/* `h-full w-full` on both this stage and the canvas below is load-bearing: it gives
            the canvas a definite box to be letterboxed within (`object-contain` needs one), and
            keeps the CSS transform's default `transform-origin: 50% 50%` exactly at this
            container's center — the same point `fractionFromZoomedPoint` assumes. `min-h-0
            min-w-0` on the canvas defeats the flex-item automatic-minimum-size floor: without
            it, a flex item's implicit `min-height/width: auto` can hold the canvas at its
            intrinsic capture resolution despite `height/width: 100%`. */}
        <div className="relative flex h-full w-full items-center justify-center" style={stageStyle}>
          <canvas
            ref={canvasRef}
            data-testid="remote-desktop-canvas"
            className="block h-full w-full min-h-0 min-w-0 object-contain outline-none"
          />
          {mode === "mouse" && virtualCursor && streaming && (
            <div
              className="pointer-events-none absolute rounded-full border-2 border-white bg-primary shadow-[0_0_0_1px_rgba(0,0,0,0.6)]"
              style={{
                left: cursorLeft,
                top: cursorTop,
                width: cursorPx,
                height: cursorPx,
                // Counter-scale by 1/zoom: this marker lives inside the zoomed stage, so
                // without this it would grow right along with the video when zoomed in.
                transform: `translate(-50%, -50%) scale(${1 / transform.scale})`,
              }}
              data-testid="remote-desktop-virtual-cursor"
            />
          )}
          {clickFeedback && (
            // Where a right click landed: confirms a long press registered, and shows where a
            // two-finger tap or the armed button actually clicked.
            <div
              key={clickFeedback.id}
              className="remote-desktop-click-ring pointer-events-none absolute size-9 rounded-full border-2 border-primary bg-primary/20"
              style={{ ...stagePosition(clickFeedback.at), "--ring-scale": 1 / transform.scale } as React.CSSProperties}
              data-testid="remote-desktop-click-feedback"
            />
          )}
        </div>

        {overlayMessage && (
          <ViewerStateOverlay
            message={overlayMessage}
            canReconnect={(connState === "error" || connState === "closed") && decoderStatus !== "unsupported"}
            onReconnect={reconnect}
          />
        )}

        {/* Top of the stage: the bottom belongs to the toolbar and the on-screen keyboard. */}
        <RemoteDesktopInputBlockedBar
          blocked={inputBlocked}
          onShowDesktop={host.canShowDesktop ? () => sendMessage({ type: "showDesktop" }) : undefined}
          showDesktopError={showDesktopError}
          onUnlockAdmin={onUnlockAdmin}
        />
        {/* Low on the stage on a phone: the thumb zone, just above the key bar. */}
        <RemoteDesktopSecureScreenPanel active={secureScreen} onUnlockAdmin={onUnlockAdmin} className={onUnlockAdmin ? "items-end pb-3" : undefined} />
        <UnlockAdminCadPrompt
          open={cadPromptOpen && !!onUnlockAdmin}
          onUnlock={() => { setCadPromptOpen(false); onUnlockAdmin?.(); }}
          onDismiss={() => setCadPromptOpen(false)}
        />

        {/* Hidden input the toolbar's Keyboard button focuses to bring up the soft keyboard —
            kept in normal layout flow (not display:none) since a hidden element cannot receive
            focus, just visually collapsed to nothing. */}
        <input
          ref={keyboardInputRef}
          type="text"
          autoComplete="off"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          // Enter as a key, not "Go"/"Done", which some Android keyboards turn into an editor
          // action that never reaches the page as a keydown.
          enterKeyHint="enter"
          // 16px: iOS zooms the whole page into any focused field with a smaller font.
          className="absolute size-px text-base opacity-0"
          aria-hidden="true"
          tabIndex={-1}
          onBlur={() => setKeyBarOpen(false)}
          data-testid="remote-desktop-virtual-keyboard-input"
        />
      </div>

      {/* Outside the stage container: the touch engine takes every touch inside it (its touchstart
          calls preventDefault), so a button in there would never get its click on a phone. */}
      {overlays}

      {/* Floats above the on-screen keyboard via `keyboardInset` instead of the sheet shrinking
          to make room — `translateY` rather than `bottom` so it animates smoothly and needs no
          extra reflow. Sits at the true bottom (translateY(0)) once the keyboard is closed. */}
      <div
        className="absolute inset-x-0 bottom-0"
        style={keyboardInset > 0 ? { transform: `translateY(-${keyboardInset}px)` } : undefined}
        data-testid="remote-desktop-mobile-bottom-bar"
      >
        {/* In flow above the key bar so it rides the same `keyboardInset` lift and is never
            hidden behind the toolbar. */}
        <RemoteDesktopClipboardNotice
          pendingText={pendingHostClipboard}
          onDismiss={clearHostClipboard}
          missingToolAction={pasteAttempted ? host.clipboardFix : null}
          onRunCommand={host.onRunCommand}
          onDismissMissingTool={() => setPasteAttempted(false)}
          positionClassName="mx-2 mb-1 max-w-[calc(100%-1rem)]"
        />
        {settingsOpen && (
          <RemoteDesktopMobileSettings
            statsVisible={settings.statsVisible}
            onToggleStats={settings.toggleStats}
            showCursor={showCursor}
            onSetShowCursor={setShowCursor}
            cursorToggle={host.cursorToggle !== false}
            // An action opens something of its own (a dialog), which the panel would sit under.
            menuNote={host.menuNote}
            onPrivacyUnavailable={host.onPrivacyUnavailable && (() => { setSettingsOpen(false); host.onPrivacyUnavailable!(); })}
            menuActions={menuActions.map((a) => ({ ...a, onSelect: () => { setSettingsOpen(false); a.onSelect(); } }))}
            cursorSize={cursorSize}
            onSetCursorSize={settings.setCursorSize}
            clipboardEnabled={clipboardSync}
            onSetClipboardEnabled={settings.setClipboardSync}
            audioOn={audioOn}
            audioReason={host.audioReason}
            onSetAudioOn={setAudioOn}
            privacyOn={privacyOn}
            privacyReason={privacyError ?? host.privacyReason}
            hostModes={host.hostModes}
            hostModeId={hostModeId}
            hostOriginalModeId={hostOriginalModeId}
            onSetHostMode={setHostMode}
            canResizeHost={host.canResizeHost}
            resolutionError={resolutionError}
            onSetPrivacyOn={setPrivacyOn}
            recording={recorder.recording}
            recordingSupported={recorder.supported}
            onToggleRecording={recorder.toggle}
            onScreenshot={() => void saveCanvasScreenshot(canvasRef.current)}
          />
        )}
        {/* Measured: the stage ends above the key bar and the toolbar. The panels above (More,
            the clipboard notice) open over the picture on demand and are not counted. */}
        <div ref={bottomBarRef}>
        {keyBarOpen && (
          <RemoteDesktopMobileKeyBar
            sendMessage={sendMessage}
            onCopyCombo={clipboardSync ? requestHostClipboard : undefined}
            onHeldChange={onStickyHeldChange}
            onSas={keyBarSas}
          />
        )}
        <RemoteDesktopMobileToolbar
          displayLabel={display.displays.length > 1 ? display.current?.label ?? null : null}
          onNextDisplay={display.next}
          qualityLabel={shortQualityLabel(qualityChoice)}
          onNextQuality={() => setQuality(nextQualityChoice(qualityChoice))}
          mode={mode}
          onToggleMode={toggleMode}
          rightClickArmed={rightClickArmed}
          onToggleRightClick={() => setRightClickArmed((armed) => !armed)}
          onOpenKeyboard={openKeyboard}
          onResetZoom={resetZoom}
          settingsOpen={settingsOpen}
          onToggleSettings={() => setSettingsOpen((open) => !open)}
          onClose={onClose}
        />
        </div>
      </div>

      {/* With a strip above the stage the stats start just under it, however many rows it wraps
          to; without one they are pushed below the app's top-left device-name pill + the notch
          safe-area (they overlap a plain top-1 position on the phone). */}
      {controlsTop ? (
        <div className="pointer-events-none absolute inset-x-0 h-0" style={{ top: topStripHeight }}>
          <RemoteDesktopStatsOverlay
            visible={settings.statsVisible}
            canvasRef={canvasRef}
            getFrameCount={getFrameCount}
            getTotalBytes={getTotalBytes}
            extra={host.statsExtra}
            positionClassName="left-1 top-1"
          />
        </div>
      ) : (
        <RemoteDesktopStatsOverlay
          visible={settings.statsVisible}
          canvasRef={canvasRef}
          getFrameCount={getFrameCount}
          getTotalBytes={getTotalBytes}
          extra={host.statsExtra}
          positionClassName="left-1 top-[calc(env(safe-area-inset-top,0px)+2.75rem)]"
        />
      )}
    </div>
  );
}
