/**
 * `list_tabs` and `close_tabs` (ppm-rs only): the AI reads the PPM tabs open on each device
 * showing its chat, and closes some of them. Like `tab_open` (`tab-open-protocol.ts`) the
 * request travels down the chat's WebSocket, but to every device showing the chat, and each
 * device answers for its own tabs with `tabs_result` on the same socket
 * (`ppm-server/src/tab_tools/tabs.rs`). Neither message is buffered for replay.
 */

export const LIST_TABS_TOOL = "list_tabs";
export const CLOSE_TABS_TOOL = "close_tabs";

/** Read the device's tabs. */
export interface TabsListRequest {
  type: "tabs_request";
  requestId: string;
  op: "list";
}

/** Close the tabs `tabIds` names, keeping open any that would lose something. */
export interface TabsCloseRequest {
  type: "tabs_request";
  requestId: string;
  op: "close";
  tabIds: string[];
  /** The server's terminals whose shell is running a command right now. */
  busyTerminals: string[];
  /** Chat sessions (and `__new__:<tabId>` drafts) whose draft is stored with something in it. */
  drafts: string[];
}

export type TabsRequest = TabsListRequest | TabsCloseRequest;

/** One tab as `list_tabs` shows it. */
export interface ListedTab {
  id: string;
  type: string;
  title: string;
  project: string | null;
  /** The tab shown in its panel. */
  active: boolean;
  /** The active tab of the focused panel. */
  focused: boolean;
  area: "grid" | "dock" | "window";
  path?: string;
  sessionId?: string;
  url?: string;
  /** The chat that asked. */
  thisChat?: true;
}

export type CloseOutcome = "closed" | "skipped" | "not_found";

export interface TabCloseResult {
  tabId: string;
  outcome: CloseOutcome;
  /** Why a skipped tab stayed open. */
  reason?: string;
}

export interface TabsDevice {
  /** "Chrome on Linux", "PPM app on Android". */
  label: string;
  layout: "phone" | "desktop";
}

export type TabsResult =
  | { type: "tabs_result"; requestId: string; ok: true; device: TabsDevice; currentProject: string | null; tabs: ListedTab[]; truncated?: string }
  | { type: "tabs_result"; requestId: string; ok: true; device: TabsDevice; results: TabCloseResult[] }
  | { type: "tabs_result"; requestId: string; ok: false; error: string };

const isStrings = (v: unknown): v is string[] => Array.isArray(v) && v.every((x) => typeof x === "string");

/** The server's request, checked; null for anything else. */
export function parseTabsRequest(raw: unknown): TabsRequest | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (r.type !== "tabs_request" || typeof r.requestId !== "string" || !r.requestId) return null;
  if (r.op === "list") return { type: "tabs_request", requestId: r.requestId, op: "list" };
  if (r.op === "close" && isStrings(r.tabIds)) {
    return {
      type: "tabs_request", requestId: r.requestId, op: "close", tabIds: r.tabIds,
      busyTerminals: isStrings(r.busyTerminals) ? r.busyTerminals : [],
      drafts: isStrings(r.drafts) ? r.drafts : [],
    };
  }
  return null;
}
