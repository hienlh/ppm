import { isMinimalTab } from "@/lib/minimal-mode";
import { randomId } from "@/lib/utils";
import { dbTabId, upgradeDbTab } from "@/lib/db-tabs";
import { isAssistantProject } from "../../shared/assistant-project";
import type { Tab, TabType } from "./tab-store";

/**
 * A layout key with no server-side workspace behind it: the `__global__` sentinel used when
 * no project is open, and the Assistant's virtual project, which the server refuses on every
 * route but chat. Neither may be synced to or fetched from `/workspace`.
 */
export function isVirtualWorkspaceName(projectName: string): boolean {
  return projectName === "__global__" || isAssistantProject(projectName);
}

// ---------------------------------------------------------------------------
// Panel types
// ---------------------------------------------------------------------------
export interface Panel {
  id: string;
  tabs: Tab[];
  activeTabId: string | null;
  tabHistory: string[];
}

// ---------------------------------------------------------------------------
// Dock constants and types
// ---------------------------------------------------------------------------

/**
 * Reserved panel ID for the bottom dock.
 * This panel lives in the `panels` map but is intentionally excluded from `grid`
 * so all grid math (MAX_ROWS, split, column count) ignores it.
 */
export const DOCK_PANEL_ID = "__dock__";

/**
 * Tab types permitted inside the dock panel.
 * Enforced at load-time to prevent a crafted persisted blob from placing
 * arbitrary tab types in the privileged dock slot.
 */
export const DOCK_ALLOWED_TAB_TYPES = new Set<TabType>(["terminal", "system-monitor", "problems"]);

// ---------------------------------------------------------------------------
// Floating-window panels
// ---------------------------------------------------------------------------

/**
 * Tab types that never detach into a floating window, because each already owns a window
 * kind of its own — detaching would open a second, duplicate presentation of the same thing
 * with its own separate geometry to keep in sync.
 *
 * Single source for both enforcement points: the action that performs the detach, and the
 * context-menu item that offers it. Split across two files, adding a window kind meant
 * remembering both, and one of them was always the one that got forgotten.
 */
export const NON_POPPABLE_TAB_TYPES = new Set<TabType>(["system-monitor", "settings", "problems", "logs", "schedules", "learning", "org-chart"]);

/**
 * Tab types that may float in a window but never move into picture-in-picture.
 *
 * A design canvas accepts bridge messages only from an iframe whose parent is the main
 * window. A floating window keeps it in the main document; picture-in-picture would make the
 * iframe's parent the PiP window instead.
 */
export const NON_PIP_TAB_TYPES = new Set<TabType>(["design"]);

/**
 * Prefix of the reserved panel IDs that host tabs detached into a floating window.
 * Like the dock, such a panel lives in the `panels` map but is intentionally excluded
 * from `grid`, so all grid math (MAX_ROWS, split, column count) ignores it. The
 * window id is the suffix, which is what ties the panel to its window.
 */
export const WINDOW_PANEL_PREFIX = "__win__:";

/** Panel ID hosting the tabs of the floating window `windowId`. */
export function windowPanelId(windowId: string): string {
  return `${WINDOW_PANEL_PREFIX}${windowId}`;
}

export function isWindowPanelId(panelId: string): boolean {
  return panelId.startsWith(WINDOW_PANEL_PREFIX);
}

/** The window a panel belongs to, or null when it is not a window panel. */
export function windowIdFromPanelId(panelId: string): string | null {
  return isWindowPanelId(panelId) ? panelId.slice(WINDOW_PANEL_PREFIX.length) || null : null;
}

/** Create the off-grid panel for a floating window, with an empty tab list. */
export function createWindowPanel(windowId: string): Panel {
  return {
    id: windowPanelId(windowId),
    tabs: [],
    activeTabId: null,
    tabHistory: [],
  };
}

/** Visible/height state for the dock — stored per-project via projectDock map. */
export interface DockState {
  visible: boolean;
  /** Height as a percentage of the viewport, clamped to [15, 85]. */
  height: number;
}

export interface PanelLayout {
  panels: Record<string, Panel>;
  /** grid[row][col] = panelId */
  grid: string[][];
  focusedPanelId: string;
  /** Dock visibility + height for this project (optional for back-compat with old blobs). */
  dock?: DockState;
  /** The __dock__ panel's tab state for this project (optional for back-compat). */
  dockPanel?: Panel;
}

/**
 * Create the reserved dock panel with an empty tab list.
 * Always uses DOCK_PANEL_ID so there is only ever one dock panel per store instance.
 */
export function createDockPanel(): Panel {
  return {
    id: DOCK_PANEL_ID,
    tabs: [],
    activeTabId: null,
    tabHistory: [],
  };
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------
export function generatePanelId(): string {
  return `panel-${randomId()}`;
}

export function createPanel(tabs: Tab[] = [], activeTabId: string | null = null): Panel {
  return {
    id: generatePanelId(),
    tabs,
    activeTabId,
    tabHistory: activeTabId ? [activeTabId] : [],
  };
}

/** Max columns: 3 desktop, 1 mobile */
export function maxColumns(isMobile: boolean): number {
  return isMobile ? 1 : 3;
}

/** Max rows in the grid */
export const MAX_ROWS = 3;

// ---------------------------------------------------------------------------
// Grid manipulation
// ---------------------------------------------------------------------------
/** Add a new row to the grid (outer array) */
export function gridAddRow(grid: string[][], panelId: string): string[][] {
  return [...grid, [panelId]];
}

/** Add a column within an existing row (inner array) */
export function gridAddColumn(grid: string[][], rowIndex: number, panelId: string): string[][] {
  return grid.map((row, i) => (i === rowIndex ? [...row, panelId] : row));
}

export function gridRemovePanel(grid: string[][], panelId: string): string[][] {
  return grid
    .map((col) => col.filter((id) => id !== panelId))
    .filter((col) => col.length > 0);
}

/**
 * The subset of `tabs` that the given project is allowed to see.
 *
 * A grid panel can end up holding another project's tab (a race in openTab during
 * a project switch, or a tab stamped with a project name that does not exist). The
 * tab bar hides those, so every other "is this panel empty?" check must agree —
 * otherwise the panel renders neither tabs nor the empty state, and since it has no
 * closable tab, the auto-close in closeTab can never fire and the panel is stuck.
 *
 * Callers spell "no active project" two ways: TabBar passes null, while the
 * per-project layout key is the "__global__" sentinel. Both mean unfiltered, so
 * they are normalized here — a split between them would resurrect the exact
 * disagreement this helper exists to prevent.
 */
export function visibleTabs(tabs: Tab[], projectName: string | null, minimalMode = false): Tab[] {
  if (minimalMode) tabs = tabs.filter((tab) => isMinimalTab(tab.type));
  if (!projectName || projectName === "__global__") return tabs;
  return tabs.filter((t) => !t.projectId || t.projectId === projectName);
}

export function findPanelPosition(grid: string[][], panelId: string): { row: number; col: number } | null {
  for (let r = 0; r < grid.length; r++) {
    const c = grid[r]!.indexOf(panelId);
    if (c !== -1) return { row: r, col: c };
  }
  return null;
}

// ---------------------------------------------------------------------------
// Deterministic tab IDs
// ---------------------------------------------------------------------------

/** Get next untitled number by scanning all panels */
export function getNextUntitledNumber(panels: Record<string, Panel>): number {
  let max = 0;
  for (const panel of Object.values(panels)) {
    for (const tab of panel.tabs) {
      const match = tab.id.match(/^editor:untitled-(\d+)$/);
      if (match) max = Math.max(max, Number(match[1]));
    }
  }
  return max + 1;
}

/** Derive deterministic tab ID from type + metadata */
export function deriveTabId(type: TabType, metadata?: Record<string, unknown>): string {
  switch (type) {
    case "editor":
      if (metadata?.viewerKey) return `editor:viewer:${metadata.viewerKey}`;
      if (metadata?.isUntitled) return `editor:untitled-${metadata.untitledNumber ?? 1}`;
      return `editor:${metadata?.filePath ?? "untitled"}`;
    case "chat": {
      const provider = metadata?.providerId ?? "default";
      return `chat:${provider}/${metadata?.sessionId ?? randomId()}`;
    }
    case "terminal":
      return `terminal:${metadata?.terminalIndex ?? 1}`;
    // One tab per table's data, structure and object SQL, as DBGate keys them; a query tab each.
    case "database":
    case "db-structure":
    case "db-sql":
    case "db-query":
      return dbTabId(type, metadata);
    // Every Import/Export is a tab of its own, as in DBGate.
    case "db-impexp":
      return `db-impexp:${typeof metadata?.impexpId === "string" && metadata.impexpId ? metadata.impexpId : randomId()}`;
    // One edit tab per saved connection; every "New connection" is a tab of its own, as in DBGate.
    case "db-connection":
      return `db-connection:${metadata?.connectionId ?? `new-${randomId()}`}`;
    case "sqlite":
      return `sqlite:${metadata?.filePath ?? "default"}`;
    case "extension": {
      const vt = String(metadata?.viewType ?? "unknown").replace(/\.view$/, "");
      return `extension:${vt}`;
    }
    case "git-diff":
      return `git-diff:${metadata?.filePath ?? "unknown"}`;
    // Each tab is a comparison of its own, named by `reviewId` rather than by the ref pair,
    // which its pickers change. A tab saved before there were several has none and keeps its id.
    case "branch-review":
      return `branch-review:${metadata?.projectName ?? "unknown"}${metadata?.reviewId ? `:${metadata.reviewId}` : ""}`;
    // One review per chat session: reopening it from the changes bar focuses it.
    case "session-review":
      return `session-review:${metadata?.projectName ?? "unknown"}:${metadata?.sessionId ?? "unknown"}`;
    // One per project: it follows the repository Source Control has chosen.
    case "git-review":
      return `git-review:${metadata?.projectName ?? "unknown"}`;
    case "conflict-editor":
      return `conflict-editor:${metadata?.filePath ?? "unknown"}`;
    case "settings":
      return "settings";
    // One list of every problem, so a second open focuses the first.
    case "problems":
      return "problems";
    // One machine to watch: on a phone a second open focuses the first, as the desktop window does.
    case "system-monitor":
      return "system-monitor";
    // One set of logs: on a phone a second open focuses the first, as the desktop window does.
    case "logs":
      return "logs";
    // One list of every schedule: on a phone a second open focuses the first.
    case "schedules":
      return "schedules";
    // One Learning view: on a phone a second open focuses the first.
    case "learning":
      return "learning";
    // One team chart: on a phone a second open focuses the first.
    case "org-chart":
      return "org-chart";
    // One Assistant: it switches between its sessions inside the tab rather than opening more.
    case "waiting":
      return "waiting";
    case "assistant":
      return "assistant";
    case "group":
      return `group:${metadata?.groupId ?? "unknown"}`;
    // One tab per design: the chat, the canvas and its history all belong to the design.
    case "design":
      return `design:${metadata?.designSlug ?? "unknown"}`;
    // One tab per task; whether it is a preview is metadata, never part of the id.
    case "task":
      return `task:${metadata?.taskId ?? "unknown"}`;
    // One Rules screen, showing whichever chat or project it was last asked about.
    case "org-rules":
      return "org-rules";
    // One journal per project, and one for All projects: opening it again focuses it.
    case "journal":
      return `journal:${metadata?.journalProject ?? "unknown"}`;
    // One tab per forwarded page: forwarding the same port again focuses it.
    case "web-preview":
      return `web-preview:${metadata?.url ?? "unknown"}`;
    default:
      return `${type}:${randomId()}`;
  }
}

/**
 * Legacy migration for the tunnels panel's moves:
 *   - "ports" (grid tab, ≤0.17.7) → renamed to "tunnels" (dock tab, 0.17.8)
 *   - "tunnels" (dock tab, 0.17.8) → relocated to a sidebar section (no tab type)
 * Neither type exists as a `TabType` anymore, so strip any persisted "ports" or
 * "tunnels" tab from ALL panels (grid + dock) — otherwise the stale type reaches
 * deriveTabId/TAB_COMPONENTS and crashes on render. The panel now lives in the
 * sidebar; users open it from the rail/drawer or command palette. Idempotent.
 */
const LEGACY_TUNNEL_TAB_TYPES = new Set(["ports", "tunnels"]);

function scrubLegacyPortsTabs(panel: Panel): Panel {
  if (!panel.tabs.some((t) => LEGACY_TUNNEL_TAB_TYPES.has(t.type as string))) return panel;
  const removed = new Set(
    panel.tabs.filter((t) => LEGACY_TUNNEL_TAB_TYPES.has(t.type as string)).map((t) => t.id),
  );
  const tabs = panel.tabs.filter((t) => !removed.has(t.id));
  const tabHistory = panel.tabHistory.filter((id) => !removed.has(id));
  const activeTabId =
    panel.activeTabId && !removed.has(panel.activeTabId)
      ? panel.activeTabId
      : (tabHistory[tabHistory.length - 1] ?? tabs[tabs.length - 1]?.id ?? null);
  return { ...panel, tabs, tabHistory, activeTabId };
}

export function migratePortsToTunnels(layout: PanelLayout): PanelLayout {
  const panels: Record<string, Panel> = {};
  for (const [id, p] of Object.entries(layout.panels)) panels[id] = scrubLegacyPortsTabs(p);
  const dockPanel = layout.dockPanel ? scrubLegacyPortsTabs(layout.dockPanel) : layout.dockPanel;
  return { ...layout, panels, dockPanel };
}

/**
 * A panel's tabs as they open since the database tabs split into data, Structure, SQL and Query
 * (`upgradeDbTab`): an old query tab becomes a Query tab, the old Postgres and SQLite viewers'
 * tabs on a saved connection become the new ones, and what cannot be opened any more is dropped.
 * Two old tabs that land on one id — one table open in the old viewer and in a data tab — keep
 * the first. Window panels go through this too, from `loadWindowPanels`.
 */
export function upgradePanelTabs(panel: Panel): Panel {
  const ids = new Map<string, string | null>();
  const tabs: Tab[] = [];
  for (const tab of panel.tabs) {
    const next = upgradeDbTab(tab);
    if (next !== tab) ids.set(tab.id, next?.id ?? null);
    if (next && !tabs.some((t) => t.id === next.id)) tabs.push(next);
  }
  if (ids.size === 0) return panel;
  const kept = new Set(tabs.map((t) => t.id));
  const remap = (id: string) => (ids.has(id) ? ids.get(id) ?? null : id);
  const tabHistory = panel.tabHistory.map(remap).filter((id): id is string => id !== null && kept.has(id));
  const active = panel.activeTabId ? remap(panel.activeTabId) : null;
  const activeTabId = active && kept.has(active) ? active : (tabHistory[tabHistory.length - 1] ?? tabs[tabs.length - 1]?.id ?? null);
  return { ...panel, tabs, tabHistory, activeTabId };
}

export function migrateDbTabs(layout: PanelLayout): PanelLayout {
  const panels: Record<string, Panel> = {};
  for (const [id, p] of Object.entries(layout.panels)) panels[id] = upgradePanelTabs(p);
  return { ...layout, panels };
}

/**
 * Migrate old random tab IDs to deterministic IDs, and a table tab saved under the key it had
 * before it named its database and schema — so opening that table again finds it. The `@panel`
 * suffix a tab opened in a second panel carries is kept.
 */
export function migrateTabIds(layout: PanelLayout): PanelLayout {
  const migrated = { ...layout, panels: { ...layout.panels } };
  for (const [panelId, panel] of Object.entries(migrated.panels)) {
    const newTabs = panel.tabs.map((tab) => {
      if (tab.id.startsWith("tab-")) {
        const newId = deriveTabId(tab.type, tab.metadata);
        return { ...tab, id: newId };
      }
      if (tab.type === "database") {
        const at = tab.id.indexOf("@");
        const derived = deriveTabId(tab.type, tab.metadata);
        if ((at < 0 ? tab.id : tab.id.slice(0, at)) !== derived) return { ...tab, id: at < 0 ? derived : `${derived}${tab.id.slice(at)}` };
      }
      return tab;
    });
    const idMap = new Map<string, string>();
    panel.tabs.forEach((old, i) => {
      if (old.id !== newTabs[i]!.id) idMap.set(old.id, newTabs[i]!.id);
    });
    const newActive = idMap.get(panel.activeTabId ?? "") ?? panel.activeTabId;
    const newHistory = panel.tabHistory.map((h) => idMap.get(h) ?? h);
    migrated.panels[panelId] = { ...panel, tabs: newTabs, activeTabId: newActive, tabHistory: newHistory };
  }
  return migrated;
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------
const STORAGE_PREFIX = "ppm-panels-";
const OLD_STORAGE_PREFIX = "ppm-tabs-";

function storageKey(projectName: string): string {
  return `${STORAGE_PREFIX}${projectName}`;
}

export function savePanelLayout(projectName: string, layout: PanelLayout): void {
  try {
    // dock and dockPanel are passed through directly — callers set them explicitly.
    const withTimestamp = { ...layout, updatedAt: new Date().toISOString() };
    localStorage.setItem(storageKey(projectName), JSON.stringify(withTimestamp));
    // Debounced server sync — skip virtual layout keys (not real server projects)
    if (!isVirtualWorkspaceName(projectName)) syncWorkspaceToServer(projectName, layout);
  } catch { /* ignore */ }
}

export function loadPanelLayout(projectName: string): PanelLayout | null {
  try {
    const raw = localStorage.getItem(storageKey(projectName));
    if (raw) {
      const layout = JSON.parse(raw) as PanelLayout;
      // migratePortsToTunnels MUST run before migrateTabIds so no legacy "ports"
      // tab reaches deriveTabId's default branch (random id → render crash), and
      // migrateDbTabs before it too, so no removed "postgres" tab reaches it either.
      return migrateDockDefaults(migrateTabIds(migrateDbTabs(migratePortsToTunnels(layout))));
    }
  } catch { /* ignore */ }

  // Migrate from old tab-store format
  const migrated = migrateOldTabStore(projectName);
  return migrated ? migrateDockDefaults(migrateDbTabs(migratePortsToTunnels(migrated))) : null;
}

/**
 * Ensure dock fields are present with safe defaults for blobs written before
 * the dock feature existed, and defensively filter dockPanel.tabs to allowed types.
 *
 * Migration rules:
 *   - Missing `dock`      → { visible: false, height: 30 }
 *   - Missing `dockPanel` → empty dock panel (createDockPanel())
 *   - dockPanel.tabs with non-allowed types → stripped (security: prevent arbitrary
 *     tab types from appearing in the privileged dock slot via a crafted blob)
 */
function migrateDockDefaults(layout: PanelLayout): PanelLayout {
  const dock: DockState = layout.dock ?? { visible: false, height: 30 };

  let dockPanel: Panel;
  if (!layout.dockPanel) {
    dockPanel = createDockPanel();
  } else {
    // Filter tabs to allowed types only
    const allowedTabs = layout.dockPanel.tabs.filter((t) => DOCK_ALLOWED_TAB_TYPES.has(t.type));
    const allowedIds = new Set(allowedTabs.map((t) => t.id));
    const filteredHistory = layout.dockPanel.tabHistory.filter((id) => allowedIds.has(id));
    const activeTabId = layout.dockPanel.activeTabId && allowedIds.has(layout.dockPanel.activeTabId)
      ? layout.dockPanel.activeTabId
      : (filteredHistory[filteredHistory.length - 1] ?? allowedTabs[allowedTabs.length - 1]?.id ?? null);
    dockPanel = { ...layout.dockPanel, tabs: allowedTabs, tabHistory: filteredHistory, activeTabId };
  }

  return { ...layout, dock, dockPanel };
}

// ---------------------------------------------------------------------------
// Server sync
// ---------------------------------------------------------------------------

export interface PanelLayoutWithTimestamp extends PanelLayout {
  updatedAt: string;
}

/** Fetch workspace from server */
export async function fetchWorkspaceFromServer(
  projectName: string,
): Promise<PanelLayoutWithTimestamp | null> {
  if (isVirtualWorkspaceName(projectName)) return null;
  try {
    const headers: Record<string, string> = {};
    const token = localStorage.getItem("ppm-auth-token");
    if (token) headers["Authorization"] = `Bearer ${token}`;

    const res = await fetch(`/api/project/${encodeURIComponent(projectName)}/workspace`, { headers });
    if (!res.ok) return null;
    const json = await res.json();
    if (!json.ok || !json.data) return null;
    return { ...json.data.layout, updatedAt: json.data.updatedAt };
  } catch {
    return null;
  }
}

/** Save workspace to server (debounced per project) */
const syncTimers = new Map<string, ReturnType<typeof setTimeout>>();

function syncWorkspaceToServer(projectName: string, layout: PanelLayout): void {
  const existing = syncTimers.get(projectName);
  if (existing) clearTimeout(existing);

  syncTimers.set(projectName, setTimeout(async () => {
    syncTimers.delete(projectName);
    try {
      const headers: Record<string, string> = { "Content-Type": "application/json" };
      const token = localStorage.getItem("ppm-auth-token");
      if (token) headers["Authorization"] = `Bearer ${token}`;

      const res = await fetch(`/api/project/${encodeURIComponent(projectName)}/workspace`, {
        method: "PUT",
        headers,
        body: JSON.stringify({ layout }),
      });
      if (res.ok) {
        const json = await res.json();
        if (json.data?.updatedAt) {
          const key = `${STORAGE_PREFIX}${projectName}`;
          const raw = localStorage.getItem(key);
          if (raw) {
            const local = JSON.parse(raw);
            local.updatedAt = json.data.updatedAt;
            localStorage.setItem(key, JSON.stringify(local));
          }
        }
      }
    } catch { /* silent fail — localStorage is still the cache */ }
  }, 1500));
}

/** Compare local vs server timestamps, return newer layout */
export function resolveWorkspaceConflict(
  local: PanelLayoutWithTimestamp | null,
  server: PanelLayoutWithTimestamp | null,
): PanelLayoutWithTimestamp | null {
  if (!local && !server) return null;
  if (!local) return server!;
  if (!server) return local;

  const localTime = new Date(local.updatedAt).getTime();
  const serverTime = new Date(server.updatedAt).getTime();
  return serverTime >= localTime ? server : local;
}

/**
 * Fetch a project's workspace from the server and, if it wins the conflict,
 * write it into localStorage so a subsequent load/switch picks it up.
 *
 * switchProject reads localStorage only. Projects whose layout lives solely in
 * the DB (opened on another device/tunnel, or after a local cache wipe) would
 * otherwise restore as an empty workspace. Returns true if localStorage was
 * overwritten with server data.
 */
export async function hydrateWorkspaceFromServer(projectName: string): Promise<boolean> {
  if (isVirtualWorkspaceName(projectName)) return false;
  const server = await fetchWorkspaceFromServer(projectName);
  if (!server) return false;
  const key = `${STORAGE_PREFIX}${projectName}`;
  let local: PanelLayoutWithTimestamp | null = null;
  try {
    const raw = localStorage.getItem(key);
    local = raw ? (JSON.parse(raw) as PanelLayoutWithTimestamp) : null;
  } catch { /* corrupt blob → treat as absent */ }
  if (resolveWorkspaceConflict(local, server) !== server) return false;
  try {
    // Migrate the server blob BEFORE writing to localStorage — otherwise a
    // legacy "ports" tab from another device survives the hydrate and crashes
    // on the next loadPanelLayout render.
    const migrated = { ...migratePortsToTunnels(server), updatedAt: server.updatedAt };
    localStorage.setItem(key, JSON.stringify(migrated));
    return true;
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------------------
// Old format migration
// ---------------------------------------------------------------------------

function migrateOldTabStore(projectName: string): PanelLayout | null {
  try {
    const raw = localStorage.getItem(`${OLD_STORAGE_PREFIX}${projectName}`);
    if (!raw) return null;
    const old = JSON.parse(raw) as { tabs: Tab[]; activeTabId: string | null };
    if (!old.tabs?.length) return null;

    const panel = createPanel(old.tabs, old.activeTabId);
    const layout: PanelLayout = {
      panels: { [panel.id]: panel },
      grid: [[panel.id]],
      focusedPanelId: panel.id,
    };
    // Save new format and clean old
    savePanelLayout(projectName, layout);
    localStorage.removeItem(`${OLD_STORAGE_PREFIX}${projectName}`);
    return layout;
  } catch {
    return null;
  }
}
