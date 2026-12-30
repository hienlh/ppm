import { create } from "zustand";
import { getAuthToken } from "@/lib/api-client";
import { SETTINGS_CLIENT_ID } from "@/lib/settings-client-id";
import { SETTINGS_CLIENT_HEADER } from "../../shared/settings-events";
import type { FeatureUiPref } from "../../shared/feature-intros";
import type { PpmTheme, PpmThemeMode, PpmThemeStyle } from "@/theme/types";
import { parseQualityChoice, type QualityChoice } from "../../shared/remote-desktop-quality";
import { parseCursorSize, type RemoteDesktopCursorSize } from "../components/remote-desktop/remote-desktop-cursor-size";
import type { RemoteDesktopInputMode } from "../remote-viewer/remote-desktop-touch-gesture-tracker";
import { parseTouchInputMode, parseViewerScreenChoice, type ViewerScreenChoice } from "../remote-viewer/remote-viewer-screen-choice";
import { isUnlinkMap, updateUnlinks, type UnlinkMap } from "../../shared/linked-session-unlinks";
import {
  DEFAULT_DB_EXPLORER, DEFAULT_DB_EXPLORER_VIEW, sanitizeDbExplorer, sanitizeDbExplorerView,
  type DbExplorerPrefs, type DbExplorerView,
} from "../../shared/db-explorer-prefs";
import { sanitizeLookupDescriptions, withLookupDescription, type DbLookupDescriptions } from "../../shared/db-lookup-prefs";
import { parseTempUnit, type TempUnit } from "../lib/temperature";
import { sanitizeSeenFeatureBadges, type FeatureBadgeId } from "../lib/feature-badges";
import { sanitizeRailPlacements, withPlacement, type RailPlacement, type RailPlacements } from "../lib/rail/rail-model";
import {
  parseCpuGraphMode, parseCpuBottomGraph,
  type CpuGraphMode, type CpuBottomGraph,
} from "../lib/cpu-graph-mode";
import {
  clampCustomFps, clampCustomQualityPercent,
} from "../../shared/remote-desktop-custom-quality";
import {
  clampCustomScale, parseViewStyle, type ViewStyle,
} from "@/components/remote-desktop/remote-desktop-view-style";
import { savedVoiceEngine } from "@/lib/speech-to-text-mode";

export type GitStatusViewMode = "flat" | "tree";
/** Chat History: every chat on its own row, or AI-opened chats folded under their creator. */
export type ChatHistoryViewMode = "flat" | "tree";
export type EditorTabStyle = "default" | "boxed" | "pill";
export type AccountsView = "table" | "cards";
/** Where the panel dock sits relative to the main content (VS Code-style). Per-user pref. */
export type DockPosition = "left" | "bottom" | "right";
/**
 * How this device draws the AI's tool calls, agents, thinking and tasks: "card" is "Blocks", a line in
 * a frame of its own each; "terminal" is "Claude Code", the cards, rows and terminal blocks from before
 * (ppm/313). The key and its values are those of the old "Shell commands in chat" setting, so a device
 * that chose the terminal block starts on Claude Code.
 */
export type ShellCommandStyle = "card" | "terminal";
/** OS Explorer window chrome — "auto" follows the host `platform` (Linux → macOS look). */
export type ExplorerSkinPref = "auto" | "windows" | "macos";
/** Speech-to-text for the chat box: the browser's own recogniser, or Whisper on the PPM host. */
export type VoiceEngine = "browser" | "whisper";
/** Settings is deliberately absent: it opens as its own floating window (or a tab on mobile),
 *  never as a sidebar panel. See `settings/use-open-settings.ts`. */
export type SidebarActiveTab = "explorer" | "git" | "database" | "search" | "jira" | "ai-resources" | "history" | "tunnels" | "teams" | "designs" | "tasks" | "journal" | "specs" | `ext:${string}`;

const STORAGE_KEY = "ppm-settings";

interface SettingsState {
  /** Server startup mode, never persisted as a browser preference. */
  minimalMode: boolean;
  themeStyle: PpmThemeStyle;
  themeMode: PpmThemeMode;
  /** Id of the selected imported theme when themeStyle === "custom". */
  customThemeId?: string;
  /** Imported themes (populated in Phase 3). */
  customThemes: PpmTheme[];
  sidebarCollapsed: boolean;
  sidebarWidth: number;
  gitStatusViewMode: GitStatusViewMode;
  chatHistoryViewMode: ChatHistoryViewMode;
  /** GitLens-style annotation after the cursor's line in the code editor. */
  inlineBlame: boolean;
  /**
   * VS Code's change bars in the code editor's gutter. Off until the tour's "PPM has new
   * features" question is answered, or this switch is saved in Settings → Appearance.
   */
  gutterChanges: boolean;
  /**
   * Diffs side by side (VS Code's default) rather than inline: the diff tab, and the Review
   * changes tab, whose side by side is the whole file. A phone is always inline.
   */
  diffSideBySide: boolean;
  /**
   * Open a design in a floating window rather than a tab (desktop only; a phone always shows
   * it full screen). On by default.
   */
  designWindows: boolean;
  wordWrap: boolean;
  /** Word wrap on a phone-sized viewport. Device-local — see `persistDevicePref`. */
  mobileWordWrap: boolean;
  /**
   * Run a language server for the open file. Off until asked, and device-local:
   * one `typescript-language-server` was 854 MB resident, which is a reasonable
   * thing to spend on a desktop and never a reasonable thing for a phone to
   * turn on because a desktop did.
   */
  lspEnabled: boolean;
  /**
   * The engine this device chose for the chat mic, or null when it never chose
   * (`speech-to-text-mode.ts` then picks by what the machine has). Device-local
   * for the same reason as `lspEnabled`: it answers "what can this browser do"
   * — Firefox and Brave have no Web Speech API at all — and a phone must not be
   * switched to the browser engine because a desktop Chrome preferred it.
   */
  voiceEngine: VoiceEngine | null;
  tabWrap: boolean;
  editorTabStyle: EditorTabStyle;
  /** Settings → Accounts: one row per account, or one card (the look before the table). */
  accountsView: AccountsView;
  sidebarActiveTab: SidebarActiveTab;
  /** User-customized sidebar tab order (shared mobile↔desktop). Empty = default order. */
  sidebarTabOrder: SidebarActiveTab[];
  jiraEnabled: boolean;
  dockPosition: DockPosition;
  /** The Database sidebar's tree, server-synced: open connections, expanded nodes, empty folders. */
  dbExplorer: DbExplorerPrefs;
  /** The Database sidebar on this device: its current database, split and search settings. */
  dbExplorerView: DbExplorerView;
  /** ⋯ Lookup: the column that describes a row, per table. Server-synced: it is about the data. */
  dbLookupDescriptions: DbLookupDescriptions;
  explorerSkin: ExplorerSkinPref;
  /** Show/hide the small fps/KB-per-s/resolution overlay on the remote-desktop viewer
   *  (desktop window and mobile full-screen view both read this same flag). */
  remoteDesktopStatsVisible: boolean;
  /** System Monitor: show temperatures in °C or °F. Device-local — the unit you
   *  read in is a property of who is looking, not of the machine being watched. */
  sysmonTempUnit: TempUnit;
  /** System Monitor: draw the kernel-time line under the CPU graph (Mission
   *  Center's own default is on). Device-local for the same reason. */
  sysmonKernelTimes: boolean;
  /** System Monitor: which CPU graph the Performance page draws, top and bottom
   *  — Mission Center's two "Change ... Graph To" menus. Device-local: which
   *  view of the same machine you want is a property of who is looking. */
  sysmonCpuGraph: CpuGraphMode;
  sysmonCpuBottomGraph: CpuBottomGraph;
  /** Logs: show times in UTC (what the files hold) instead of local time. Device-local. */
  logsUtc: boolean;
  /** Logs: wrap long lines on a desktop; a phone always wraps. Device-local, like word wrap. */
  logsWrap: boolean;
  /** Logs: the red dot on the Logs button when AI finds a likely PPM bug. Device-local, and
   *  off means this device never asks for the count — which is also what starts an Auto run. */
  logsBadge: boolean;
  /** Chat: Escape stops the running turn (menus and pickers close first). Device-local: whether
   *  a device has an Escape key worth trusting is a property of that device. */
  escapeStopsTurn: boolean;
  /** Device-local, like word wrap. */
  shellCommandStyle: ShellCommandStyle;
  /** User ticked "don't show again" on the remote-desktop warning that precedes every open
   *  (`remote-desktop-warning-gate.tsx`); once true the viewer connects straight away. */
  remoteDesktopWarningDismissed: boolean;
  /** MCP servers hidden from the chat's sign-in bar. The bar comes back only for a server
   *  outside this list; a successful sign-in takes the server off it, so a later expiry
   *  is announced again. Synced like other UI prefs. */
  mcpSignInDismissed: string[];
  /** Linked sessions each chat's Sessions list hides, and when — never stopped or deleted, only
   *  not shown. Synced, because which sessions a chat still cares about is not a device's choice. */
  unlinkedSessions: UnlinkMap;
  /** Hold a screen wake lock while any chat turn is running, so a propped-up tablet does not
   *  dim mid-answer. Defaults on; see `hooks/use-wake-lock.ts`. */
  keepScreenAwake: boolean;
  /** BETA/NEW tags the user has already opened the feature behind; a seen tag is no longer drawn
   *  on the rail or the phone's icons. Synced, so opening a feature on one device clears it on all. */
  seenFeatureBadges: FeatureBadgeId[];
  /** Where the user moved rail items: on the rail, into "⋯ More", or hidden (`lib/rail/rail-model.ts`).
   *  Only departures from the default set are stored. Synced. */
  railPlacements: RailPlacements;
  /** Settings → Appearance → Classic rail: every item on the rail, as before p164. Synced. */
  railClassic: boolean;
  /**
   * Image quality rung to ask for on connect — RustDesk's three, or `"custom"`.
   *
   * It is a *ceiling*, not a pin: the session always adapts beneath it, so there is no `auto`
   * arm to choose (`video_qos.rs`: "user set image quality => update to the maximum ratio").
   *
   * Device-local, for the same reason as `lspEnabled`: it answers "what can this link afford",
   * and a desktop on a LAN must not choose "Good image quality" for a phone on mobile data.
   * What comes back out of localStorage is untrusted the same way a rung off the wire is,
   * hence `parseQualityChoice` below rather than a cast.
   */
  remoteDesktopQuality: QualityChoice;
  /**
   * How the remote screen is fitted into the viewer — RustDesk's three `ViewStyle`s.
   *
   * Device-local like the rung above, and for the same reason: `original` on a 3440×1440 host
   * is a scrollable 1:1 view on a desktop and an unusable pinhole on a phone, so a choice made
   * on one screen must not follow the user to the other.
   */
  remoteDesktopViewStyle: ViewStyle;
  /** Zoom factor for `remoteDesktopViewStyle === "custom"` (RustDesk's 5%–1000%). */
  remoteDesktopCustomScale: number;
  /** Bitrate percentage for `remoteDesktopQuality === "custom"`. Not the ratio: 50 means
   *  ratio 1.0 — see `remote-desktop-custom-quality.ts`. */
  remoteDesktopCustomQualityPercent: number;
  /** Frame rate for the custom rung (RustDesk's 5–120). */
  remoteDesktopCustomFps: number;
  /** RustDesk's "More" checkbox: raises the bitrate ceiling from 100% to 2000%. */
  remoteDesktopCustomQualityMore: boolean;
  /** Draw the host pointer into the captured frames. The grabber takes this at startup, so
   *  changing it respawns ffmpeg (~400ms of held picture) — see `restartCapture`. */
  remoteDesktopShowCursor: boolean;
  /** Two-way clipboard sync. Off means Ctrl+V is forwarded to the host as a plain keystroke,
   *  so the host pastes its *own* clipboard and nothing crosses the connection. */
  remoteDesktopClipboardSync: boolean;
  /** Size of the phone viewer's virtual cursor in Mouse mode. */
  remoteDesktopCursorSize: RemoteDesktopCursorSize;
  /** The touch viewer's Touch/Mouse toggle, remembered per device. */
  remoteDesktopTouchInputMode: RemoteDesktopInputMode;
  /** Touch or desktop viewer picked by hand on this device; `auto` follows the main pointer. */
  remoteDesktopViewerScreen: ViewerScreenChoice;
  /**
   * H.264 encoder to ask the host for, or null to take the host's own first choice.
   *
   * Device-local like the rest, which is also why the *server* re-checks it: this pref follows
   * the browser, not the host, so the same phone reaching a second machine arrives asking for
   * the first machine's GPU encoder.
   */
  remoteDesktopCodec: string | null;
  deviceName: string | null;
  version: string | null;
  tunnelActive: boolean;
  setRemoteDesktopQuality: (choice: QualityChoice) => void;
  setRemoteDesktopViewStyle: (style: ViewStyle) => void;
  setRemoteDesktopCustomScale: (scale: number) => void;
  setRemoteDesktopCustomQuality: (percent: number, fps: number) => void;
  setRemoteDesktopCustomQualityMore: (more: boolean) => void;
  setRemoteDesktopShowCursor: (show: boolean) => void;
  setRemoteDesktopClipboardSync: (enabled: boolean) => void;
  setRemoteDesktopCursorSize: (size: RemoteDesktopCursorSize) => void;
  setRemoteDesktopTouchInputMode: (mode: RemoteDesktopInputMode) => void;
  setRemoteDesktopViewerScreen: (choice: ViewerScreenChoice) => void;
  setRemoteDesktopCodec: (encoder: string | null) => void;
  setThemeStyle: (style: PpmThemeStyle) => void;
  setThemeMode: (mode: PpmThemeMode) => void;
  setCustomTheme: (id: string) => void;
  setThemeFromPayload: (payload: { style: string; mode: PpmThemeMode; customThemeId?: string }) => void;
  setCustomThemes: (themes: PpmTheme[]) => void;
  fetchThemes: () => Promise<void>;
  importThemeFrom: (req: { source: "json" | "url" | "vsix" | "upload"; value: string; name?: string }) => Promise<PpmTheme[]>;
  deleteCustomTheme: (id: string) => Promise<void>;
  setJiraEnabled: (enabled: boolean) => void;
  setDeviceName: (name: string) => Promise<void>;
  toggleSidebar: () => void;
  setSidebarWidth: (width: number) => void;
  setGitStatusViewMode: (mode: GitStatusViewMode) => void;
  setChatHistoryViewMode: (mode: ChatHistoryViewMode) => void;
  toggleInlineBlame: () => void;
  setGutterChanges: (on: boolean) => void;
  toggleDiffSideBySide: () => void;
  setDesignWindows: (enabled: boolean) => void;
  toggleWordWrap: () => void;
  toggleMobileWordWrap: () => void;
  setLspEnabled: (enabled: boolean) => void;
  /** `null` forgets the choice: the mic goes back to choosing by what the machine has. */
  setVoiceEngine: (engine: VoiceEngine | null) => void;
  toggleTabWrap: () => void;
  setEditorTabStyle: (style: EditorTabStyle) => void;
  setAccountsView: (view: AccountsView) => void;
  setSidebarActiveTab: (tab: SidebarActiveTab) => void;
  setSidebarTabOrder: (order: SidebarActiveTab[]) => void;
  /** Record that the feature behind a BETA/NEW tag was opened. Does nothing for an untagged one. */
  markFeatureSeen: (id: FeatureBadgeId | undefined) => void;
  /** Move one rail item; `null` puts it back where the default set has it. */
  setRailPlacement: (id: string, to: RailPlacement | null) => void;
  resetRailPlacements: () => void;
  setRailClassic: (on: boolean) => void;
  setDockPosition: (position: DockPosition) => void;
  setDbExplorer: (next: DbExplorerPrefs) => void;
  setDbExplorerView: (next: DbExplorerView) => void;
  setDbLookupDescription: (table: string, column: string) => void;
  setExplorerSkin: (pref: ExplorerSkinPref) => void;
  toggleRemoteDesktopStatsVisible: () => void;
  setSysmonTempUnit: (unit: TempUnit) => void;
  setSysmonKernelTimes: (on: boolean) => void;
  setSysmonCpuGraph: (mode: CpuGraphMode) => void;
  setSysmonCpuBottomGraph: (mode: CpuBottomGraph) => void;
  setLogsUtc: (on: boolean) => void;
  setLogsWrap: (on: boolean) => void;
  setLogsBadge: (on: boolean) => void;
  setEscapeStopsTurn: (on: boolean) => void;
  setShellCommandStyle: (style: ShellCommandStyle) => void;
  setRemoteDesktopWarningDismissed: (dismissed: boolean) => void;
  dismissMcpSignIn: (serverNames: string[]) => void;
  undismissMcpSignIn: (serverName: string) => void;
  setKeepScreenAwake: (enabled: boolean) => void;
  /** Hide linked sessions from `chatSessionId`'s list, or show them again. */
  setSessionsUnlinked: (chatSessionId: string, linkedIds: readonly string[], unlinked: boolean, at?: (id: string) => number) => void;
  fetchServerInfo: () => Promise<void>;
  /** Re-push the in-memory theme selection to the server (see the action for why). */
  syncThemeToServer: () => Promise<void>;
}

interface PersistedSettings {
  /** Legacy single-axis theme — migrated to themeStyle/themeMode on load. */
  theme?: string;
  themeStyle?: PpmThemeStyle;
  themeMode?: PpmThemeMode;
  customThemeId?: string;
  sidebarCollapsed?: boolean;
  sidebarWidth?: number;
  gitStatusViewMode?: GitStatusViewMode;
  chatHistoryViewMode?: ChatHistoryViewMode;
  inlineBlame?: boolean;
  gutterChanges?: boolean;
  diffSideBySide?: boolean;
  designWindows?: boolean;
  wordWrap?: boolean;
  mobileWordWrap?: boolean;
  lspEnabled?: boolean;
  voiceEngine?: VoiceEngine;
  tabWrap?: boolean;
  editorTabStyle?: EditorTabStyle;
  accountsView?: AccountsView;
  sidebarActiveTab?: SidebarActiveTab;
  sidebarTabOrder?: SidebarActiveTab[];
  jiraEnabled?: boolean;
  dockPosition?: DockPosition;
  dbExplorer?: DbExplorerPrefs;
  dbExplorerView?: DbExplorerView;
  dbLookupDescriptions?: DbLookupDescriptions;
  explorerSkin?: ExplorerSkinPref;
  remoteDesktopStatsVisible?: boolean;
  remoteDesktopWarningDismissed?: boolean;
  mcpSignInDismissed?: string[];
  unlinkedSessions?: UnlinkMap;
  keepScreenAwake?: boolean;
  seenFeatureBadges?: FeatureBadgeId[];
  railPlacements?: RailPlacements;
  railClassic?: boolean;
  remoteDesktopQuality?: QualityChoice;
  remoteDesktopViewStyle?: ViewStyle;
  remoteDesktopCustomScale?: number;
  remoteDesktopCustomQualityPercent?: number;
  remoteDesktopCustomFps?: number;
  remoteDesktopCustomQualityMore?: boolean;
  remoteDesktopShowCursor?: boolean;
  remoteDesktopClipboardSync?: boolean;
  remoteDesktopCursorSize?: RemoteDesktopCursorSize;
  remoteDesktopTouchInputMode?: RemoteDesktopInputMode;
  remoteDesktopViewerScreen?: ViewerScreenChoice;
  remoteDesktopCodec?: string | null;
  sysmonTempUnit?: TempUnit;
  sysmonKernelTimes?: boolean;
  sysmonCpuGraph?: CpuGraphMode;
  sysmonCpuBottomGraph?: CpuBottomGraph;
  logsUtc?: boolean;
  logsWrap?: boolean;
  logsBadge?: boolean;
  escapeStopsTurn?: boolean;
  shellCommandStyle?: ShellCommandStyle;
}

const VALID_STYLES: PpmThemeStyle[] = ["aurora", "slate", "precision", "custom"];
const VALID_MODES: PpmThemeMode[] = ["dark", "light", "system"];

function loadPersistedSettings(): PersistedSettings {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored) return JSON.parse(stored) as PersistedSettings;
  } catch {
    // ignore
  }
  return {};
}

/** Resolve the initial {style, mode} from persisted settings, migrating the legacy `theme` string. */
function initialTheme(p: PersistedSettings): { style: PpmThemeStyle; mode: PpmThemeMode; customThemeId?: string } {
  if (p.themeStyle && VALID_STYLES.includes(p.themeStyle) && p.themeMode && VALID_MODES.includes(p.themeMode)) {
    return { style: p.themeStyle, mode: p.themeMode, customThemeId: p.customThemeId };
  }
  // Legacy: "light" | "dark" | "system" → Aurora + that mode
  if (p.theme && VALID_MODES.includes(p.theme as PpmThemeMode)) {
    return { style: "aurora", mode: p.theme as PpmThemeMode };
  }
  // No stored selection: follow the OS rather than forcing dark.
  return { style: "aurora", mode: "system" };
}

function isValidSidebarTab(tab: unknown): tab is SidebarActiveTab {
  if (typeof tab !== "string") return false;
  return ["explorer", "git", "database", "search", "jira", "ai-resources", "history", "tunnels", "teams", "designs", "tasks", "journal", "specs"].includes(tab) || tab.startsWith("ext:");
}

/** Keep only valid, de-duplicated tab ids — guards against garbage in persisted/server data. */
function sanitizeTabOrder(value: unknown): SidebarActiveTab[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const out: SidebarActiveTab[] = [];
  for (const item of value) {
    if (isValidSidebarTab(item) && !seen.has(item)) {
      seen.add(item);
      out.push(item);
    }
  }
  return out;
}

/** Same bound as the server's validator for the pref. */
const MAX_NAME_LIST = 200;

/** A list of names read back from storage or the server, or null when it is not one. */
function sanitizeNameList(value: unknown): string[] | null {
  if (!Array.isArray(value)) return null;
  return value.filter((s): s is string => typeof s === "string" && s.length > 0 && s.length <= 200).slice(-MAX_NAME_LIST);
}

function persistSettings(update: Partial<PersistedSettings>) {
  const current = loadPersistedSettings();
  localStorage.setItem(STORAGE_KEY, JSON.stringify({ ...current, ...update }));
}

// UI prefs are also pushed to the server so they survive origin changes
// (localStorage is origin-scoped — switching tunnel URL gives an empty store).
// Theme has its own dedicated endpoint, so theme keys are excluded here.
let _serverPushTimer: ReturnType<typeof setTimeout> | null = null;
let _pendingServerPatch: Partial<PersistedSettings> = {};

function pushUiPrefsToServer(update: Partial<PersistedSettings>) {
  const { theme: _t, themeStyle: _ts, themeMode: _tm, customThemeId: _tc, ...rest } = update;
  if (Object.keys(rest).length === 0) return;
  Object.assign(_pendingServerPatch, rest);
  if (_serverPushTimer) clearTimeout(_serverPushTimer);
  // Debounce so rapid changes (e.g. sidebar drag) collapse into one request.
  _serverPushTimer = setTimeout(() => {
    const patch = _pendingServerPatch;
    _pendingServerPatch = {};
    _serverPushTimer = null;
    const token = getAuthToken();
    fetch("/api/settings/ui-prefs", {
      method: "PUT",
      headers: { "Content-Type": "application/json", ...(token ? { Authorization: `Bearer ${token}` } : {}) },
      body: JSON.stringify(patch),
    }).catch(() => {});
  }, 400);
}

/** Persist UI prefs both locally (instant) and to the server (debounced). */
function persistUiPref(update: Partial<PersistedSettings>) {
  persistSettings(update);
  pushUiPrefsToServer(update);
}

/**
 * Persist a pref to this device only.
 *
 * The server round-trip above exists so prefs survive an origin change, but it
 * also means the last device to write wins everywhere. That is wrong for the
 * prefs that answer "what can this screen afford": a desktop turning the
 * language server on must not start one for the phone, and unwrapping lines on
 * a 27-inch monitor must not unwrap them on a 6-inch one. Those stay local, and
 * `applyServerUiPrefs` deliberately does not read them back.
 */
function persistDevicePref(update: Partial<PersistedSettings>) {
  persistSettings(update);
}

/**
 * Push the current theme selection to the dedicated server endpoint.
 * Errors are swallowed, so callers may ignore the promise; awaiting it only
 * matters when a following request must observe the write (see
 * `syncThemeToServer`).
 */
function pushThemeToServer(
  style: PpmThemeStyle,
  mode: PpmThemeMode,
  customThemeId?: string,
): Promise<void> {
  const token = getAuthToken();
  return fetch("/api/settings/theme", {
    method: "PUT",
    headers: {
      "Content-Type": "application/json",
      // Names this page in the `settings:changed` that follows, so it does not read its own theme back.
      [SETTINGS_CLIENT_HEADER]: SETTINGS_CLIENT_ID,
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
    },
    body: JSON.stringify({ style, mode, ...(customThemeId ? { customThemeId } : {}) }),
  })
    .then(() => {})
    .catch(() => {});
}

/**
 * "Tool calls in chat" (`shellCommandStyle`) was kept on each device only until it moved to the server's UI prefs, so
 * the Assistant and every device read one value. The server's value wins; a device that chose a look before the
 * server had one carries its choice up once, so the move loses nothing.
 */
export function toolCallLookFromServer(
  server: unknown,
  local: unknown,
): { apply?: ShellCommandStyle; carryUp?: ShellCommandStyle } {
  if (server === "card" || server === "terminal") return { apply: server };
  if (local === "card" || local === "terminal") return { carryUp: local };
  return {};
}

/** Apply server-stored UI prefs to the store + localStorage (no re-push). */
function applyServerUiPrefs(data: Record<string, unknown>) {
  const patch: Partial<PersistedSettings> = {};
  if (typeof data.wordWrap === "boolean") patch.wordWrap = data.wordWrap;
  if (typeof data.inlineBlame === "boolean") patch.inlineBlame = data.inlineBlame;
  if (typeof data.gutterChanges === "boolean") patch.gutterChanges = data.gutterChanges;
  if (typeof data.diffSideBySide === "boolean") patch.diffSideBySide = data.diffSideBySide;
  if (typeof data.designWindows === "boolean") patch.designWindows = data.designWindows;
  if (typeof data.tabWrap === "boolean") patch.tabWrap = data.tabWrap;
  if (typeof data.sidebarCollapsed === "boolean") patch.sidebarCollapsed = data.sidebarCollapsed;
  if (typeof data.sidebarWidth === "number" && data.sidebarWidth >= 200 && data.sidebarWidth <= 600) {
    patch.sidebarWidth = data.sidebarWidth;
  }
  if (data.gitStatusViewMode === "flat" || data.gitStatusViewMode === "tree") {
    patch.gitStatusViewMode = data.gitStatusViewMode;
  }
  if (data.chatHistoryViewMode === "flat" || data.chatHistoryViewMode === "tree") {
    patch.chatHistoryViewMode = data.chatHistoryViewMode;
  }
  if (data.editorTabStyle === "default" || data.editorTabStyle === "boxed" || data.editorTabStyle === "pill") {
    patch.editorTabStyle = data.editorTabStyle;
  }
  if (data.accountsView === "table" || data.accountsView === "cards") patch.accountsView = data.accountsView;
  if (isValidSidebarTab(data.sidebarActiveTab)) patch.sidebarActiveTab = data.sidebarActiveTab;
  if (Array.isArray(data.sidebarTabOrder)) patch.sidebarTabOrder = sanitizeTabOrder(data.sidebarTabOrder);
  if (typeof data.jiraEnabled === "boolean") patch.jiraEnabled = data.jiraEnabled;
  if (data.dockPosition === "left" || data.dockPosition === "bottom" || data.dockPosition === "right") {
    patch.dockPosition = data.dockPosition;
  }
  if (data.explorerSkin === "auto" || data.explorerSkin === "windows" || data.explorerSkin === "macos") {
    patch.explorerSkin = data.explorerSkin;
  }
  if (typeof data.remoteDesktopStatsVisible === "boolean") patch.remoteDesktopStatsVisible = data.remoteDesktopStatsVisible;
  if (typeof data.remoteDesktopWarningDismissed === "boolean") patch.remoteDesktopWarningDismissed = data.remoteDesktopWarningDismissed;
  const mcpDismissed = sanitizeNameList(data.mcpSignInDismissed);
  if (mcpDismissed) patch.mcpSignInDismissed = mcpDismissed;
  if (isUnlinkMap(data.unlinkedSessions)) patch.unlinkedSessions = data.unlinkedSessions;
  if (typeof data.keepScreenAwake === "boolean") patch.keepScreenAwake = data.keepScreenAwake;
  const seenBadges = sanitizeSeenFeatureBadges(data.seenFeatureBadges);
  if (seenBadges) patch.seenFeatureBadges = seenBadges;
  const railPlacements = sanitizeRailPlacements(data.railPlacements);
  if (railPlacements) patch.railPlacements = railPlacements;
  if (typeof data.railClassic === "boolean") patch.railClassic = data.railClassic;
  const dbExplorer = sanitizeDbExplorer(data.dbExplorer);
  if (dbExplorer) patch.dbExplorer = dbExplorer;
  const lookupDescriptions = sanitizeLookupDescriptions(data.dbLookupDescriptions);
  if (lookupDescriptions) patch.dbLookupDescriptions = lookupDescriptions;
  const look = toolCallLookFromServer(data.shellCommandStyle, loadPersistedSettings().shellCommandStyle);
  if (look.apply) patch.shellCommandStyle = look.apply;
  if (look.carryUp) pushUiPrefsToServer({ shellCommandStyle: look.carryUp });
  if (Object.keys(patch).length === 0) return;
  persistSettings(patch);
  useSettingsStore.setState(patch as Partial<SettingsState>);
}

/**
 * An introduced feature's setting the server has already saved (the tour's answer, here or on
 * another device): shown on this page at once, and not pushed back.
 */
export function applySavedFeatureUiPref(pref: FeatureUiPref, on: boolean): void {
  persistSettings({ [pref]: on });
  useSettingsStore.setState({ [pref]: on });
}

const _initial = loadPersistedSettings();
const _initialTheme = initialTheme(_initial);

export const useSettingsStore = create<SettingsState>((set, get) => ({
  themeStyle: _initialTheme.style,
  themeMode: _initialTheme.mode,
  customThemeId: _initialTheme.customThemeId,
  customThemes: [],
  sidebarCollapsed: _initial.sidebarCollapsed ?? false,
  sidebarWidth: _initial.sidebarWidth ?? 280,
  gitStatusViewMode: _initial.gitStatusViewMode === "tree" ? "tree" : "flat",
  chatHistoryViewMode: _initial.chatHistoryViewMode === "flat" ? "flat" : "tree",
  inlineBlame: _initial.inlineBlame ?? false,
  gutterChanges: _initial.gutterChanges ?? false,
  diffSideBySide: _initial.diffSideBySide ?? true,
  minimalMode: false,
  designWindows: _initial.designWindows ?? true,
  wordWrap: _initial.wordWrap ?? false,
  remoteDesktopQuality: parseQualityChoice(_initial.remoteDesktopQuality),
  remoteDesktopViewStyle: parseViewStyle(_initial.remoteDesktopViewStyle),
  remoteDesktopCustomScale: clampCustomScale(_initial.remoteDesktopCustomScale),
  // `More` is read first: it decides the ceiling the percentage is clamped to, so clamping in
  // the other order would silently cut a stored 500% back to 100% on every reload.
  remoteDesktopCustomQualityMore: _initial.remoteDesktopCustomQualityMore ?? false,
  remoteDesktopCustomQualityPercent: clampCustomQualityPercent(
    _initial.remoteDesktopCustomQualityPercent, _initial.remoteDesktopCustomQualityMore ?? false,
  ),
  remoteDesktopCustomFps: clampCustomFps(_initial.remoteDesktopCustomFps),
  remoteDesktopShowCursor: _initial.remoteDesktopShowCursor ?? true,
  remoteDesktopClipboardSync: _initial.remoteDesktopClipboardSync ?? true,
  remoteDesktopCursorSize: parseCursorSize(_initial.remoteDesktopCursorSize),
  remoteDesktopTouchInputMode: parseTouchInputMode(_initial.remoteDesktopTouchInputMode),
  remoteDesktopViewerScreen: parseViewerScreenChoice(_initial.remoteDesktopViewerScreen),
  remoteDesktopCodec: typeof _initial.remoteDesktopCodec === "string" ? _initial.remoteDesktopCodec : null,
  mobileWordWrap: _initial.mobileWordWrap ?? true,
  lspEnabled: _initial.lspEnabled ?? false,
  voiceEngine: savedVoiceEngine(_initial.voiceEngine),
  tabWrap: _initial.tabWrap ?? false,
  editorTabStyle: (_initial.editorTabStyle === "boxed" || _initial.editorTabStyle === "pill") ? _initial.editorTabStyle : "default",
  accountsView: _initial.accountsView === "cards" ? "cards" : "table",
  sidebarActiveTab: isValidSidebarTab(_initial.sidebarActiveTab) ? _initial.sidebarActiveTab : "history",
  sidebarTabOrder: sanitizeTabOrder(_initial.sidebarTabOrder),
  jiraEnabled: _initial.jiraEnabled ?? false,
  dockPosition: (_initial.dockPosition === "left" || _initial.dockPosition === "right") ? _initial.dockPosition : "bottom",
  dbExplorer: sanitizeDbExplorer(_initial.dbExplorer) ?? DEFAULT_DB_EXPLORER,
  dbExplorerView: sanitizeDbExplorerView(_initial.dbExplorerView) ?? DEFAULT_DB_EXPLORER_VIEW,
  dbLookupDescriptions: sanitizeLookupDescriptions(_initial.dbLookupDescriptions) ?? {},
  explorerSkin: (_initial.explorerSkin === "windows" || _initial.explorerSkin === "macos") ? _initial.explorerSkin : "auto",
  remoteDesktopStatsVisible: _initial.remoteDesktopStatsVisible ?? false,
  sysmonTempUnit: parseTempUnit(_initial.sysmonTempUnit),
  sysmonKernelTimes: _initial.sysmonKernelTimes ?? true,
  sysmonCpuGraph: parseCpuGraphMode(_initial.sysmonCpuGraph),
  sysmonCpuBottomGraph: parseCpuBottomGraph(_initial.sysmonCpuBottomGraph),
  logsUtc: _initial.logsUtc === true,
  logsWrap: _initial.logsWrap === true,
  logsBadge: _initial.logsBadge !== false,
  escapeStopsTurn: _initial.escapeStopsTurn !== false,
  shellCommandStyle: _initial.shellCommandStyle === "terminal" ? "terminal" : "card",
  remoteDesktopWarningDismissed: _initial.remoteDesktopWarningDismissed ?? false,
  mcpSignInDismissed: sanitizeNameList(_initial.mcpSignInDismissed) ?? [],
  unlinkedSessions: isUnlinkMap(_initial.unlinkedSessions) ? _initial.unlinkedSessions : {},
  keepScreenAwake: _initial.keepScreenAwake ?? true,
  seenFeatureBadges: sanitizeSeenFeatureBadges(_initial.seenFeatureBadges) ?? [],
  railPlacements: sanitizeRailPlacements(_initial.railPlacements) ?? {},
  railClassic: _initial.railClassic === true,
  deviceName: null,
  version: null,
  tunnelActive: false,

  setThemeStyle: (style) => {
    const mode = get().themeMode;
    const customThemeId = style === "custom" ? get().customThemeId : undefined;
    persistSettings({ themeStyle: style, customThemeId });
    set({ themeStyle: style, customThemeId });
    pushThemeToServer(style, mode, customThemeId);
  },

  setThemeMode: (mode) => {
    persistSettings({ themeMode: mode });
    set({ themeMode: mode });
    pushThemeToServer(get().themeStyle, mode, get().customThemeId);
  },

  setCustomTheme: (id) => {
    persistSettings({ themeStyle: "custom", customThemeId: id });
    set({ themeStyle: "custom", customThemeId: id });
    pushThemeToServer("custom", get().themeMode, id);
  },

  setThemeFromPayload: ({ style, mode, customThemeId }) => {
    const resolvedStyle = VALID_STYLES.includes(style as PpmThemeStyle) ? (style as PpmThemeStyle) : "aurora";
    const resolvedMode = VALID_MODES.includes(mode) ? mode : "system";
    persistSettings({ themeStyle: resolvedStyle, themeMode: resolvedMode, customThemeId });
    set({ themeStyle: resolvedStyle, themeMode: resolvedMode, customThemeId });
  },

  setCustomThemes: (themes) => set({ customThemes: themes }),

  fetchThemes: async () => {
    try {
      const { fetchImportedThemes } = await import("@/lib/api-themes");
      set({ customThemes: await fetchImportedThemes() });
    } catch {}
  },

  importThemeFrom: async (req) => {
    const { importTheme } = await import("@/lib/api-themes");
    const created = await importTheme(req);
    await get().fetchThemes();
    return created;
  },

  deleteCustomTheme: async (id) => {
    const { deleteImportedTheme } = await import("@/lib/api-themes");
    await deleteImportedTheme(id);
    await get().fetchThemes();
    // If the deleted theme was active, fall back to Aurora Dark.
    if (get().themeStyle === "custom" && get().customThemeId === id) {
      persistSettings({ themeStyle: "aurora", themeMode: get().themeMode, customThemeId: undefined });
      set({ themeStyle: "aurora", customThemeId: undefined });
      pushThemeToServer("aurora", get().themeMode);
    }
  },

  setDeviceName: async (name) => {
    const trimmed = name.trim();
    set({ deviceName: trimmed || null });
    if (trimmed) {
      document.title = `PPM — ${trimmed}`;
    } else {
      document.title = "PPM";
    }
    try {
      const { updateDeviceName } = await import("@/lib/api-settings");
      await updateDeviceName(trimmed);
    } catch {}
  },

  setJiraEnabled: (enabled) => {
    persistUiPref({ jiraEnabled: enabled });
    set({ jiraEnabled: enabled });
    // If disabling and currently on jira tab, switch to explorer
    if (!enabled && get().sidebarActiveTab === "jira") {
      const tab: SidebarActiveTab = "explorer";
      persistUiPref({ sidebarActiveTab: tab });
      set({ sidebarActiveTab: tab });
    }
  },

  toggleSidebar: () => {
    const next = !get().sidebarCollapsed;
    persistUiPref({ sidebarCollapsed: next });
    set({ sidebarCollapsed: next });
  },

  setSidebarWidth: (width) => {
    const clamped = Math.max(200, Math.min(600, width));
    persistUiPref({ sidebarWidth: clamped });
    set({ sidebarWidth: clamped });
  },

  setGitStatusViewMode: (mode) => {
    persistUiPref({ gitStatusViewMode: mode });
    set({ gitStatusViewMode: mode });
  },

  setChatHistoryViewMode: (mode) => {
    persistUiPref({ chatHistoryViewMode: mode });
    set({ chatHistoryViewMode: mode });
  },

  toggleInlineBlame: () => {
    const next = !get().inlineBlame;
    persistUiPref({ inlineBlame: next });
    set({ inlineBlame: next });
  },

  setGutterChanges: (on) => {
    persistUiPref({ gutterChanges: on });
    set({ gutterChanges: on });
  },

  toggleDiffSideBySide: () => {
    const next = !get().diffSideBySide;
    persistUiPref({ diffSideBySide: next });
    set({ diffSideBySide: next });
  },

  setDesignWindows: (enabled) => {
    persistUiPref({ designWindows: enabled });
    set({ designWindows: enabled });
  },

  toggleWordWrap: () => {
    const next = !get().wordWrap;
    persistUiPref({ wordWrap: next });
    set({ wordWrap: next });
  },

  toggleMobileWordWrap: () => {
    const next = !get().mobileWordWrap;
    persistDevicePref({ mobileWordWrap: next });
    set({ mobileWordWrap: next });
  },

  setLspEnabled: (enabled) => {
    persistDevicePref({ lspEnabled: enabled });
    set({ lspEnabled: enabled });
  },

  setVoiceEngine: (engine) => {
    // An undefined value drops the key when the preferences are written out, which is "never chose".
    persistDevicePref({ voiceEngine: engine ?? undefined });
    set({ voiceEngine: engine });
  },

  setRemoteDesktopQuality: (choice) => {
    persistDevicePref({ remoteDesktopQuality: choice });
    set({ remoteDesktopQuality: choice });
  },

  setRemoteDesktopViewStyle: (style) => {
    persistDevicePref({ remoteDesktopViewStyle: style });
    set({ remoteDesktopViewStyle: style });
  },

  setRemoteDesktopCustomScale: (scale) => {
    const next = clampCustomScale(scale);
    persistDevicePref({ remoteDesktopCustomScale: next });
    set({ remoteDesktopCustomScale: next });
  },

  setRemoteDesktopCustomQuality: (percent, fps) => {
    const next = {
      remoteDesktopCustomQualityPercent: clampCustomQualityPercent(percent, get().remoteDesktopCustomQualityMore),
      remoteDesktopCustomFps: clampCustomFps(fps),
    };
    persistDevicePref(next);
    set(next);
  },

  setRemoteDesktopCustomQualityMore: (more) => {
    // Turning it off has to re-clamp: a 500% left over from when it was on is out of range.
    const percent = clampCustomQualityPercent(get().remoteDesktopCustomQualityPercent, more);
    const next = { remoteDesktopCustomQualityMore: more, remoteDesktopCustomQualityPercent: percent };
    persistDevicePref(next);
    set(next);
  },

  setRemoteDesktopShowCursor: (show) => {
    persistDevicePref({ remoteDesktopShowCursor: show });
    set({ remoteDesktopShowCursor: show });
  },

  setRemoteDesktopClipboardSync: (enabled) => {
    persistDevicePref({ remoteDesktopClipboardSync: enabled });
    set({ remoteDesktopClipboardSync: enabled });
  },

  setRemoteDesktopCursorSize: (size) => {
    persistDevicePref({ remoteDesktopCursorSize: size });
    set({ remoteDesktopCursorSize: size });
  },

  setRemoteDesktopTouchInputMode: (mode) => {
    persistDevicePref({ remoteDesktopTouchInputMode: mode });
    set({ remoteDesktopTouchInputMode: mode });
  },

  setRemoteDesktopViewerScreen: (choice) => {
    persistDevicePref({ remoteDesktopViewerScreen: choice });
    set({ remoteDesktopViewerScreen: choice });
  },

  setRemoteDesktopCodec: (encoder) => {
    persistDevicePref({ remoteDesktopCodec: encoder });
    set({ remoteDesktopCodec: encoder });
  },

  toggleTabWrap: () => {
    const next = !get().tabWrap;
    persistUiPref({ tabWrap: next });
    set({ tabWrap: next });
  },

  toggleRemoteDesktopStatsVisible: () => {
    const next = !get().remoteDesktopStatsVisible;
    persistUiPref({ remoteDesktopStatsVisible: next });
    set({ remoteDesktopStatsVisible: next });
  },

  setSysmonTempUnit: (unit) => {
    persistDevicePref({ sysmonTempUnit: unit });
    set({ sysmonTempUnit: unit });
  },

  setSysmonKernelTimes: (on) => {
    persistDevicePref({ sysmonKernelTimes: on });
    set({ sysmonKernelTimes: on });
  },

  setSysmonCpuGraph: (mode) => {
    persistDevicePref({ sysmonCpuGraph: mode });
    set({ sysmonCpuGraph: mode });
  },

  setSysmonCpuBottomGraph: (mode) => {
    persistDevicePref({ sysmonCpuBottomGraph: mode });
    set({ sysmonCpuBottomGraph: mode });
  },

  setLogsUtc: (on) => {
    persistDevicePref({ logsUtc: on });
    set({ logsUtc: on });
  },

  setLogsWrap: (on) => {
    persistDevicePref({ logsWrap: on });
    set({ logsWrap: on });
  },

  setShellCommandStyle: (style) => {
    persistUiPref({ shellCommandStyle: style });
    set({ shellCommandStyle: style });
  },
  setEscapeStopsTurn: (on) => {
    persistDevicePref({ escapeStopsTurn: on });
    set({ escapeStopsTurn: on });
  },


  setLogsBadge: (on) => {
    persistDevicePref({ logsBadge: on });
    set({ logsBadge: on });
  },

  setRemoteDesktopWarningDismissed: (dismissed) => {
    persistUiPref({ remoteDesktopWarningDismissed: dismissed });
    set({ remoteDesktopWarningDismissed: dismissed });
  },

  dismissMcpSignIn: (serverNames) => {
    const current = get().mcpSignInDismissed;
    const next = [...current, ...serverNames.filter((n) => !current.includes(n))].slice(-MAX_NAME_LIST);
    persistUiPref({ mcpSignInDismissed: next });
    set({ mcpSignInDismissed: next });
  },

  undismissMcpSignIn: (serverName) => {
    const current = get().mcpSignInDismissed;
    if (!current.includes(serverName)) return;
    const next = current.filter((n) => n !== serverName);
    persistUiPref({ mcpSignInDismissed: next });
    set({ mcpSignInDismissed: next });
  },

  setSessionsUnlinked: (chatSessionId, linkedIds, unlinked, at) => {
    if (!chatSessionId || linkedIds.length === 0) return;
    const next = updateUnlinks(get().unlinkedSessions, chatSessionId, linkedIds, unlinked, at);
    persistUiPref({ unlinkedSessions: next });
    set({ unlinkedSessions: next });
  },

  setKeepScreenAwake: (enabled) => {
    persistUiPref({ keepScreenAwake: enabled });
    set({ keepScreenAwake: enabled });
  },

  setEditorTabStyle: (style) => {
    persistUiPref({ editorTabStyle: style });
    set({ editorTabStyle: style });
  },

  setAccountsView: (view) => {
    persistUiPref({ accountsView: view });
    set({ accountsView: view });
  },

  setSidebarActiveTab: (tab) => {
    persistUiPref({ sidebarActiveTab: tab });
    set({ sidebarActiveTab: tab });
  },

  setSidebarTabOrder: (order) => {
    const clean = sanitizeTabOrder(order);
    persistUiPref({ sidebarTabOrder: clean });
    set({ sidebarTabOrder: clean });
  },

  markFeatureSeen: (id) => {
    if (!id || get().seenFeatureBadges.includes(id)) return;
    const next = [...get().seenFeatureBadges, id];
    persistUiPref({ seenFeatureBadges: next });
    set({ seenFeatureBadges: next });
  },

  setRailPlacement: (id, to) => {
    const next = withPlacement(get().railPlacements, id, to);
    persistUiPref({ railPlacements: next });
    set({ railPlacements: next });
  },

  resetRailPlacements: () => {
    persistUiPref({ railPlacements: {} });
    set({ railPlacements: {} });
  },

  setRailClassic: (on) => {
    persistUiPref({ railClassic: on });
    set({ railClassic: on });
  },

  setDockPosition: (position) => {
    persistUiPref({ dockPosition: position });
    set({ dockPosition: position });
  },

  setDbExplorer: (next) => {
    const clean = sanitizeDbExplorer(next) ?? DEFAULT_DB_EXPLORER;
    persistUiPref({ dbExplorer: clean });
    set({ dbExplorer: clean });
  },
  // Device-local, as `persistDevicePref` explains: this browser's tabs decide the current database.
  setDbExplorerView: (next) => {
    const clean = sanitizeDbExplorerView(next) ?? DEFAULT_DB_EXPLORER_VIEW;
    persistDevicePref({ dbExplorerView: clean });
    set({ dbExplorerView: clean });
  },

  setDbLookupDescription: (table, column) => {
    const next = withLookupDescription(get().dbLookupDescriptions, table, column);
    persistUiPref({ dbLookupDescriptions: next });
    set({ dbLookupDescriptions: next });
  },

  setExplorerSkin: (pref) => {
    persistUiPref({ explorerSkin: pref });
    set({ explorerSkin: pref });
  },

  fetchServerInfo: async () => {
    try {
      const token = getAuthToken();
      const authInit = token ? { headers: { Authorization: `Bearer ${token}` } } : {};
      const [infoRes, themeRes, uiPrefsRes] = await Promise.all([
        fetch("/api/info", authInit),
        fetch("/api/settings/theme", authInit),
        fetch("/api/settings/ui-prefs", authInit),
      ]);
      const infoJson = await infoRes.json();
      if (infoJson.ok) {
        const { device_name, version, tunnel_active, minimal_mode } = infoJson.data;
        set({ minimalMode: minimal_mode === true, deviceName: device_name || null, version: version || null, tunnelActive: !!tunnel_active });
        if (device_name) {
          document.title = `PPM — ${device_name}`;
        }
      }
      const themeJson = await themeRes.json();
      const serverTheme = themeJson.ok ? themeJson.data?.theme : null;
      if (serverTheme && typeof serverTheme === "object" && typeof serverTheme.style === "string") {
        // Server theme takes precedence — sync to local without re-pushing.
        get().setThemeFromPayload({
          style: serverTheme.style,
          mode: serverTheme.mode,
          customThemeId: serverTheme.customThemeId,
        });
      }
      const uiPrefsJson = await uiPrefsRes.json();
      if (uiPrefsJson.ok && uiPrefsJson.data) {
        applyServerUiPrefs(uiPrefsJson.data as Record<string, unknown>);
      }
      // Load imported themes (auth-gated; safe to call when authenticated).
      void get().fetchThemes();
    } catch {}
  },

  // A theme picked before authenticating cannot reach the server: the endpoint
  // is auth-gated, so that PUT 401s and is dropped. `fetchServerInfo` then lets
  // the *server* theme win and re-runs the moment auth state flips, which would
  // discard the pre-auth choice. Callers that have just obtained a valid token
  // await this first so the PUT lands before that GET reads it back.
  syncThemeToServer: async () => {
    await pushThemeToServer(get().themeStyle, get().themeMode, get().customThemeId);
  },
}));
