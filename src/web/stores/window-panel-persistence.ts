/**
 * localStorage persistence for the off-grid panels that host detached tabs.
 *
 * Deliberately its own global key instead of a field inside `PanelLayout`: floating
 * windows are global (one `ppm-windows` blob for the whole app) while a PanelLayout is
 * per project. Folding a global panel into a per-project blob is what forced the
 * merge/union machinery the dock needs on every project switch. Consequence, accepted:
 * window panels are not synced to the server workspace — the same limitation the window
 * geometry already has.
 */
import type { Panel } from "./panel-utils";
import { isWindowPanelId, upgradePanelTabs } from "./panel-utils";
import type { Tab, TabType } from "./tab-store";

const STORAGE_KEY = "ppm-window-panels";

/**
 * Tab types a persisted window panel may bring back. Written as an exhaustive record so
 * adding a TabType is a compile error here rather than a silent gap. `system-monitor` and
 * `settings` are false because they can never be popped out (each owns a window kind of its
 * own); everything else a crafted blob names is rejected, so it cannot mount an arbitrary
 * component in the privileged window slot.
 *
 * Kept as its own record rather than derived from `NON_POPPABLE_TAB_TYPES`: this one guards
 * untrusted localStorage input and must stay exhaustive over `TabType`, so a new tab type
 * fails the build here instead of defaulting to "restorable".
 */
const POPPABLE_TAB_TYPES: Record<TabType, boolean> = {
  waiting: true,
  terminal: true,
  chat: true,
  editor: true,
  database: true,
  "db-structure": true,
  "db-sql": true,
  "db-query": true,
  "db-impexp": true,
  "db-connection": true,
  sqlite: true,
  "git-diff": true,
  "branch-review": true,
  "session-review": true,
  "git-review": true,
  settings: false,
  extension: true,
  "extension-webview": true,
  "conflict-editor": true,
  "system-monitor": false,
  "git-log": true,
  "ai-resource": true,
  group: true,
  problems: false,
  // A design opens in a window on a desktop, and comes back in one after a reload.
  design: true,
  // A viewer in a floating window is an ordinary tab move: `ReparentingTab` keeps one mount,
  // so it is still one WS session and one controller lease.
  android: true,
  "web-preview": true,
  // The browser owns a window kind of its own on a desktop; its phone tab never pops out.
  "web-browser": false,
  logs: false,
  schedules: false,
  "org-chart": false,
  // The Assistant lives in a floating window on a desktop and comes back in one after a reload.
  assistant: true,
  // A task is a page of fields: it reads as well in a window as in the grid.
  task: true,
  // The Rules screen is a page of text and forms: it reads as well in a window as in the grid.
  "org-rules": true,
  // A journal is a list of days and a page: it reads as well in a window as in the grid.
  journal: true,
  // A card file is one read-only page: it reads as well in a window as in the grid.
  "card-file": true,
};

export function isPoppableTabType(type: unknown): type is TabType {
  return typeof type === "string" && POPPABLE_TAB_TYPES[type as TabType] === true;
}

function isValidTab(value: unknown): value is Tab {
  if (!value || typeof value !== "object") return false;
  const t = value as Record<string, unknown>;
  return typeof t.id === "string" && !!t.id && typeof t.title === "string" && isPoppableTabType(t.type);
}

/** Keep only the window panels out of the full panels map, dropping empty ones. */
function selectWindowPanels(panels: Record<string, Panel>): Record<string, Panel> {
  const out: Record<string, Panel> = {};
  for (const [id, panel] of Object.entries(panels)) {
    if (!isWindowPanelId(id) || panel.tabs.length === 0) continue;
    out[id] = panel;
  }
  return out;
}

export function saveWindowPanels(panels: Record<string, Panel>): void {
  try {
    const windowPanels = selectWindowPanels(panels);
    if (Object.keys(windowPanels).length === 0) localStorage.removeItem(STORAGE_KEY);
    else localStorage.setItem(STORAGE_KEY, JSON.stringify(windowPanels));
  } catch {
    /* quota exceeded or storage disabled — never block a tab move over persistence */
  }
}

/** Read persisted window panels, dropping anything malformed or not allowed in a window. */
export function loadWindowPanels(): Record<string, Panel> {
  let raw: string | null = null;
  try {
    raw = localStorage.getItem(STORAGE_KEY);
  } catch {
    return {};
  }
  if (!raw) return {};

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {};
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};

  const out: Record<string, Panel> = {};
  for (const [id, value] of Object.entries(parsed as Record<string, unknown>)) {
    if (!isWindowPanelId(id) || !value || typeof value !== "object") continue;
    const panel = value as Record<string, unknown>;
    if (!Array.isArray(panel.tabs)) continue;
    // A database tab saved by an older version is upgraded before it is checked: an old
    // Postgres viewer's tab would fail the check, and one that can still open should.
    const upgraded = upgradePanelTabs({
      id,
      tabs: panel.tabs.filter((t): t is Tab => !!t && typeof t === "object" && typeof (t as Tab).id === "string"),
      activeTabId: typeof panel.activeTabId === "string" ? panel.activeTabId : null,
      tabHistory: Array.isArray(panel.tabHistory) ? panel.tabHistory.filter((h): h is string => typeof h === "string") : [],
    });
    const tabs = upgraded.tabs.filter(isValidTab);
    if (tabs.length === 0) continue;
    const ids = new Set(tabs.map((t) => t.id));
    const tabHistory = upgraded.tabHistory.filter((h) => ids.has(h));
    const activeTabId = upgraded.activeTabId && ids.has(upgraded.activeTabId)
      ? upgraded.activeTabId
      : (tabHistory[tabHistory.length - 1] ?? tabs[tabs.length - 1]!.id);
    out[id] = { id, tabs, activeTabId, tabHistory };
  }
  return out;
}

export function clearWindowPanels(): void {
  try {
    localStorage.removeItem(STORAGE_KEY);
  } catch {
    /* storage disabled */
  }
}
