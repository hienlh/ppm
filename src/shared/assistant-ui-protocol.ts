/**
 * How the PPM Assistant's UI tools reach the user's device: over the chat WebSocket, the
 * server sends `assistant_ui` to the one device that sent the Assistant session's latest
 * message — never to every device, because an operation such as switching project or running
 * a command must happen on the screen the user is talking from — and that device answers with
 * `assistant_ui_result` on the same socket. Neither message is buffered for replay.
 *
 * A browser answers only for an Assistant session; any other chat refuses.
 *
 * Every operation the protocol may ever carry is named here so the wire format is fixed; a
 * device answers "unsupported" for one it has no handler for.
 */

export const ASSISTANT_UI_OPS = [
  "get_state",
  "open_tab",
  "open_waiting",
  "focus_tab",
  "close_tab",
  "move_tab",
  "switch_project",
  "reveal_path",
  "open_file_browser",
  "describe_tab",
  "list_commands",
  "run_command",
] as const;
export type AssistantUiOp = (typeof ASSISTANT_UI_OPS)[number];

export const isAssistantUiOp = (value: unknown): value is AssistantUiOp =>
  typeof value === "string" && (ASSISTANT_UI_OPS as readonly string[]).includes(value);

export interface AssistantUiRequest {
  type: "assistant_ui";
  requestId: string;
  op: AssistantUiOp;
  args: Record<string, unknown>;
}

export type AssistantUiResult =
  | { type: "assistant_ui_result"; requestId: string; ok: true; data: unknown }
  | { type: "assistant_ui_result"; requestId: string; ok: false; error: string };

/** The broker's own request ids: 12 random bytes, base64url. */
const REQUEST_ID_RE = /^[A-Za-z0-9_-]{16}$/;
export const MAX_ASSISTANT_UI_ERROR_CHARS = 500;
/**
 * Largest `data` a device may answer with, as JSON characters. A snapshot is capped well
 * below this on the device; anything bigger is a device that is not ours.
 */
export const MAX_ASSISTANT_UI_DATA_CHARS = 256 * 1024;

/**
 * A device's answer, validated. `data` is passed on as JSON the tool then shapes; its size is
 * bounded here so one answer cannot fill the agent's context or the server's memory.
 */
export function parseAssistantUiResult(raw: unknown): AssistantUiResult | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (r.type !== "assistant_ui_result" || typeof r.requestId !== "string" || !REQUEST_ID_RE.test(r.requestId)) return null;
  if (r.ok === false) {
    const error = typeof r.error === "string" && r.error.trim() ? r.error.slice(0, MAX_ASSISTANT_UI_ERROR_CHARS) : "The device could not do this.";
    return { type: "assistant_ui_result", requestId: r.requestId, ok: false, error };
  }
  if (r.ok !== true || r.data === undefined) return null;
  let size: number;
  try {
    size = JSON.stringify(r.data).length;
  } catch {
    return null;
  }
  if (size > MAX_ASSISTANT_UI_DATA_CHARS) return null;
  return { type: "assistant_ui_result", requestId: r.requestId, ok: true, data: r.data };
}

/**
 * What `ui_open_tab` may open: a closed set, so no request names an arbitrary component. The
 * server validates `project` and the target against what PPM has registered and sends the
 * device the normalised {@link AssistantOpenTabTarget}; the device checks the project again.
 */
export const ASSISTANT_TAB_KINDS = ["chat", "terminal", "database", "file", "git", "settings"] as const;
export type AssistantTabKind = (typeof ASSISTANT_TAB_KINDS)[number];

export const isAssistantTabKind = (value: unknown): value is AssistantTabKind =>
  typeof value === "string" && (ASSISTANT_TAB_KINDS as readonly string[]).includes(value);

export type AssistantOpenTabTarget =
  /** An existing session (proven to be the project's), or a new chat when `sessionId` is absent. */
  | { kind: "chat"; sessionId?: string; providerId?: "claude" | "codex"; title?: string }
  /** A new terminal in the project's folder. */
  | { kind: "terminal" }
  /** A table's data, or a new Query tab on the connection when `table` is absent. */
  | {
    kind: "database"; connectionId: number; connectionName: string; dbType: string; color?: string;
    database?: string; schema?: string; table?: string;
  }
  /** Relative to the project's folder, or absolute when the file is outside it (`projectName` null). */
  | { kind: "file"; filePath: string; projectName: string | null; line?: number }
  | { kind: "git"; view: "review" | "log" }
  /** `field`: one setting to scroll to and ring (`data-settings-field`). */
  | { kind: "settings"; section?: string; field?: string };

export interface AssistantOpenTabArgs {
  project: string;
  target: AssistantOpenTabTarget;
}

/**
 * What every navigation answers with: the tab it acted on and the project shown before and
 * after, so the agent can put the screen back (`ui_switch_project` to `previousProject`).
 * `window` names a floating window opened instead of a tab (Settings on a desktop).
 */
export interface AssistantNavResult {
  tabId: string | null;
  project: string | null;
  previousProject: string | null;
  window?: string;
}

/**
 * `reveal_path`: the project's own file tree (the sidebar's Explorer, the navigation drawer on a
 * phone), not the OS File Explorer window. `path` is relative to the project's folder, `""` for
 * the folder itself; the server proved it lies inside the project and that PPM's read rules allow it.
 */
export interface AssistantRevealPathArgs {
  project: string;
  path: string;
  kind: "file" | "folder";
}

/** Where the tree now shows: the path revealed, and the project shown before and after. */
export interface AssistantRevealPathResult {
  path: string;
  kind: "file" | "folder";
  project: string | null;
  previousProject: string | null;
}

/**
 * `open_file_browser`: the OS file browser (the File Explorer window on a desktop, the full-screen
 * sheet on a phone), which browses the whole disk. The server resolved the path and proved PPM may
 * show it: `dir` is the folder to open, `select` a file in it to select, or null for the folder.
 */
export interface AssistantOpenFileBrowserArgs {
  dir: string;
  select: string | null;
}

/** What the device opened: the folder, the file selected in it, and where it shows. */
export interface AssistantOpenFileBrowserResult {
  dir: string;
  select: string | null;
  /** A floating window on a desktop, the full-screen sheet on a phone. */
  surface: "window" | "sheet";
}

/** The tab a close took away, enough to open it again. */
export interface AssistantClosedTab {
  type: string;
  title: string;
  project: string | null;
  details?: Record<string, string | number | boolean>;
}

/**
 * `close_tab`'s answer. A tab whose close would lose something nothing else keeps is not
 * closed; `needsApproval` says why and which tab, so the server can ask the user, then ask the
 * device again with `discardUnsaved: true` — an argument only the server adds, and only after
 * the user approved.
 */
export type AssistantCloseTabResult =
  | { closed: true; tabId: string; closedTab: AssistantClosedTab; project: string | null }
  | { closed: false; tabId: string; needsApproval: { reason: string; tab?: Pick<AssistantClosedTab, "type" | "title" | "project"> } };

/**
 * `move_tab`: where to put an open tab, the way the user's own drag and drop does it. `panel` moves
 * it into an open panel (a grid panel, or the dock for a tab the dock takes) at `index`, or at the
 * end; `split` opens a new panel beside `panelId` — the tab's own panel when absent — to the right
 * or below; `window` detaches it into a new floating window. A desktop only: a phone shows one
 * panel and no windows, and refuses.
 */
export const ASSISTANT_MOVE_TAB_DESTINATIONS = ["panel", "split", "window"] as const;
export type AssistantMoveTabDestination = (typeof ASSISTANT_MOVE_TAB_DESTINATIONS)[number];
export const ASSISTANT_SPLIT_DIRECTIONS = ["right", "down"] as const;
export type AssistantSplitDirection = (typeof ASSISTANT_SPLIT_DIRECTIONS)[number];

export interface AssistantMoveTabArgs {
  tabId: string;
  to: AssistantMoveTabDestination;
  panelId?: string;
  direction?: AssistantSplitDirection;
  index?: number;
}

/** Where a tab sat, or sits now: enough to move it back. */
export interface AssistantTabPlace {
  panelId: string;
  area: "grid" | "dock" | "window";
  /** Its position among that panel's tabs. */
  index: number;
  /** Row and column in the grid; grid panels only. */
  position?: { row: number; col: number };
}

/**
 * `move_tab`'s answer. `previous` is where the tab was; when moving it emptied that panel, the
 * panel is gone (`previousPanelClosed`) and moving back means a split beside a neighbour, or a new
 * window for a tab that was in one.
 */
export interface AssistantMoveTabResult {
  tabId: string;
  project: string | null;
  now: AssistantTabPlace;
  previous: AssistantTabPlace;
  previousPanelClosed: boolean;
  /** The floating window the tab moved into. */
  window?: string;
}

/**
 * One of PPM's commands as the device lists it for `list_commands`: the id `run_command` takes,
 * the label the palette shows, and whether running it changes data — what the server decides
 * the approval by, before it asks the device to run anything.
 */
export interface AssistantCommandEntry {
  id: string;
  label: string;
  hint?: string;
  shortcut?: string;
  changesData: boolean;
}

/** `list_commands`: every command matching `query`, or only the one named `id`. */
export interface AssistantListCommandsArgs {
  query?: string;
  id?: string;
}

export interface AssistantListCommandsResult {
  /** The project the device shows, which a command acts in. */
  project: string | null;
  commands: AssistantCommandEntry[];
  /** How many matched, when more than `commands` holds. */
  total: number;
}

/** Most commands one `list_commands` answer carries. */
export const MAX_ASSISTANT_COMMANDS_LISTED = 200;
/** Longest command id either side accepts. */
export const MAX_ASSISTANT_COMMAND_ID_CHARS = 200;

/**
 * `run_command`. A command that changes data runs only with `approved: true` and the label the
 * user approved — arguments only the server adds, and only once the user approved the card it
 * built from the device's own `list_commands` entry. The device refuses such a command without
 * them, and refuses one whose label no longer matches (it is not the command that was approved).
 */
export interface AssistantRunCommandArgs {
  id: string;
  approved?: true;
  approvedLabel?: string;
}

export interface AssistantRunCommandResult {
  ran: true;
  id: string;
  label: string;
  project: string | null;
}

/**
 * The short picture of the device's screen an Assistant message carries, so the agent knows
 * what the user is looking at without a tool call. Built by the browser, validated and turned
 * into text by the server (`assistant-ui-summary.ts`); titles in it are names users and other
 * AIs gave, so the server treats every string as untrusted.
 */
export interface UiSummaryTab {
  type: string;
  title: string;
  active?: boolean;
}

/** A floating window is listed under `windows` instead, under the title of the tab it hosts. */
export interface UiSummaryPanel {
  area: "grid" | "dock";
  focused?: boolean;
  tabs: UiSummaryTab[];
  /** Tabs left out to keep the summary short. */
  more?: number;
}

export interface UiSummaryWindow {
  kind: string;
  title: string;
  state: string;
}

export interface UiSummary {
  project: string | null;
  layout: "phone" | "desktop";
  panels: UiSummaryPanel[];
  windows: UiSummaryWindow[];
}
