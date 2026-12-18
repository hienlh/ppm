/**
 * The three things a viewer screen is handed, so the same screens serve PPM's own Remote Desktop
 * and the console host's page:
 *
 * - a **connection**: whatever carries picture and input (PPM's WebSocket with its nonce, or the
 *   console host's sealed channel). The screens only ever call `sendMessage` with the input
 *   messages `use-remote-input-capture.ts` and the touch engine build; a connection that speaks
 *   another protocol translates them.
 * - **settings**: the viewer's own device preferences and their setters. Passed in rather than
 *   read here, because this package is built into a page that has no PPM settings store, and
 *   PPM's store reads `localStorage` the moment it is imported.
 * - the **host**: what is known about the machine being shown (displays, encoders, why audio
 *   or privacy mode cannot work). PPM learns it from `/capabilities`, the console host from its
 *   `session` message.
 */
import type { ReactNode } from "react";
import type { QualityChoice, QualityPresetId } from "../../shared/remote-desktop-quality";
import type { DecoderStatus } from "./use-h264-canvas-decoder";
import type { InputBlocked } from "./remote-desktop-input-blocked-bar";
import type { ViewStyle } from "./remote-desktop-view-style";
import type { RemoteDesktopCursorSize } from "./remote-desktop-cursor-size";
import type { HostFixCommand, HostMode, RemoteDisplay } from "./remote-viewer-host-types";
import type { RemoteDesktopInputMode } from "./remote-desktop-touch-gesture-tracker";
import type { ViewerScreenChoice } from "./remote-viewer-screen-choice";

export type RemoteViewerConnState = "connecting" | "streaming" | "error" | "closed";

export interface RemoteViewerConnection {
  connState: RemoteViewerConnState;
  errorMessage: string | null;
  decoderStatus: DecoderStatus;
  decoderErrorMessage: string | null;
  sendMessage: (msg: Record<string, unknown>) => void;
  reconnect: () => void;
  /** Ref-backed counters: poll them, never render on them. */
  getTotalBytes: () => number;
  getFrameCount: () => number;
  /** 0×0 until the first frame. */
  frameSize: { width: number; height: number };
  /** The rung the host is actually streaming at; `held` is the share of its bitrate the link allows. */
  quality: { preset: QualityPresetId; held: number };
  setQuality: (preset: QualityChoice) => void;
  setCustomQuality: (percent: number, fps: number) => void;
  showCursor: boolean;
  setShowCursor: (show: boolean) => void;
  /** The encoder the host runs, or null while it is on its own first choice. */
  codec: string | null;
  setCodec: (encoder: string | null) => void;
  audioOn: boolean;
  /** Must be called from a real click: starting audio resumes an `AudioContext`. */
  setAudioOn: (on: boolean) => void;
  getAudioTracks: () => MediaStreamTrack[];
  privacyOn: boolean;
  privacyError: string | null;
  setPrivacyOn: (on: boolean) => void;
  hostModeId: string | null;
  hostOriginalModeId: string | null;
  resolutionError: string | null;
  setHostMode: (modeId: string) => void;
  inputBlocked: InputBlocked | null;
  /** Why the host could not show the desktop when asked, or null (PPM's own path only). */
  showDesktopError: string | null;
  /** The PC shows a secure screen this connection cannot capture (PPM's own path only); the
   *  picture comes back by itself when it closes. */
  secureScreen: boolean;
  /** Host text that needs a real click to reach this device's clipboard. */
  pendingHostClipboard: string | null;
  clearHostClipboard: () => void;
  sendClipboard: (text: string, paste: boolean, shift?: boolean) => void;
  requestHostClipboard: () => void;
}

export interface RemoteViewerSettings {
  statsVisible: boolean;
  toggleStats: () => void;
  viewStyle: ViewStyle;
  setViewStyle: (style: ViewStyle) => void;
  customScale: number;
  setCustomScale: (percent: number) => void;
  clipboardSync: boolean;
  setClipboardSync: (on: boolean) => void;
  /** The rung this device chose; what the menus tick before the host confirms one. */
  qualityChoice: QualityChoice;
  customQualityPercent: number;
  customFps: number;
  customQualityMore: boolean;
  setCustomQualityMore: (more: boolean) => void;
  cursorSize: RemoteDesktopCursorSize;
  setCursorSize: (size: RemoteDesktopCursorSize) => void;
  /** The touch screen's toggle: Touch taps where the finger is, Mouse moves a pointer like a
   *  trackpad. Remembered per device. */
  touchInputMode: RemoteDesktopInputMode;
  setTouchInputMode: (mode: RemoteDesktopInputMode) => void;
  /** Touch or desktop screen picked by hand on this device; `auto` follows the main pointer
   *  (`remote-viewer-screen-choice.ts`). */
  viewerScreen: ViewerScreenChoice;
  setViewerScreen: (choice: ViewerScreenChoice) => void;
}

export interface RemoteViewerDisplayChoice {
  displays: RemoteDisplay[];
  current: RemoteDisplay | undefined;
  select: (id: string) => void;
  next: () => void;
}

export interface RemoteViewerHost {
  display: RemoteViewerDisplayChoice;
  /** H.264 encoders the host can run, preference order. Empty hides the encoder menu. */
  codecs: string[];
  hostModes: HostMode[];
  canResizeHost: boolean;
  /** Why the host cannot stream its audio, or null when it can (or it is not known yet). */
  audioReason: string | null;
  /** Why the host cannot block its local input, or null. */
  privacyReason: string | null;
  privacyCanBlank: boolean;
  /** Whether the host's pointer can be switched on and off; false hides the toggle. Absent = yes. */
  cursorToggle?: boolean;
  /** A second line for the stats box: what the host itself reports. Absent = none. */
  statsExtra?: RemoteViewerStatsExtra | null;
  /** A tap on privacy mode while it is unavailable (`privacyReason`): the host explains where it
   *  can be had. Absent = the switch is simply disabled. */
  onPrivacyUnavailable?: () => void;
  /** A line of information at the end of the settings menu and the More panel, e.g. which
   *  passkey this device signed in with. */
  menuNote?: string | null;
  /** Extra items at the end of the settings menu (desktop) and the More panel (phone). */
  menuActions?: RemoteViewerMenuAction[];
  /** What fixes a host that has no clipboard tool; null when clipboard sync works. */
  clipboardFix: HostFixCommand | null;
  /** Runs a fix command on the host. Only PPM's viewer has a terminal to do it in. */
  onRunCommand?: (command: string) => void;
  /** The host can minimise every window on request (`showDesktop` message): the way out of the
   *  "Windows is ignoring input" banner when an administrator window is in front. Given only by
   *  PPM's viewer, from `/capabilities`; absent or false hides the button (Linux, macOS, the
   *  console host's page). */
  canShowDesktop?: boolean;
  /** Opens the admin door (the Console Host's paths) for the UAC, lock and sign-in screens and
   *  Ctrl+Alt+Del, which this connection cannot reach. Given only by PPM's viewer, and only when
   *  the service is on; absent everywhere else, and then nothing offers it. */
  onUnlockAdmin?: () => void;
}

/** What the host reports about its own stream, shown under the viewer's own figures. */
export interface RemoteViewerStatsExtra {
  line: string;
  /** Written as `data-*` attributes on the box, so a test or a screenshot script can read them. */
  data: Record<string, string | number>;
}

/** One action a host adds to the viewer's menus, e.g. the console host's relay code. */
export interface RemoteViewerMenuAction {
  id: string;
  label: string;
  icon: ReactNode;
  onSelect: () => void;
}
