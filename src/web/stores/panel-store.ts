import { isMinimalTab } from "@/lib/minimal-mode";
import { useSettingsStore } from "./settings-store";
import { toast } from "sonner";
import { create } from "zustand";
import type { Tab, TabType } from "./tab-store";
import {
  type Panel,
  type PanelLayout,
  type DockState,
  createPanel,
  createDockPanel,
  gridAddColumn,
  gridAddRow,
  gridRemovePanel,
  findPanelPosition,
  maxColumns,
  MAX_ROWS,
  savePanelLayout,
  loadPanelLayout,
  deriveTabId,
  visibleTabs,
  DOCK_PANEL_ID,
  isWindowPanelId,
  windowIdFromPanelId,
} from "./panel-utils";
import type { Rect } from "@/components/floating-window/window-geometry";
import {
  makeOpenTabInNewWindow,
  makePopOutTab,
  makeRedockFromWindow,
  hydrateWindowPanels,
  stripProjectFromWindowPanels,
  syncWindowPanel,
  type PopOutOptions,
} from "./window-panel-actions";
import { saveWindowPanels } from "./window-panel-persistence";
import { type WindowHeldTab, rememberWindowHeldTabs, windowTabIds, withWindowHeldTabs } from "./window-held-tabs";
import { isPanelOnScreen, projectOwningPanel, relocateTab, withoutEmptiedOffGridPanel } from "./singleton-tab-relocation";
import { isAssistantProject } from "../../shared/assistant-project";
import { useWindowStore } from "@/components/floating-window/window-store";
import { tabSessionId } from "@/lib/tab-session-id";
import { rememberClosedTab } from "@/lib/closed-chats";
import { discardNewChatDraft } from "@/lib/new-chat-draft-discard";
import { randomId } from "@/lib/utils";
import { keptMetadata, planTaskTabOpen, replaceTabInPlace, taskTabId } from "@/lib/ppm-tasks/task-tab-preview";
import { hydrateProjectCache } from "@/lib/browser-cache/project-cache-hydration";
import { projectCacheId } from "@/lib/browser-cache/cache-keys";
import { readChatPreparationSettings, readChatProviders } from "@/lib/chat-preference-local-cache";
import { resolveNewChatProvider } from "@/lib/new-chat-provider";
import { pinnedFirst, withPinned } from "@/lib/tab-pins";
import { useProjectStore } from "./project-store";
import { projectRefForName } from "./session-list-sync-triggers";
import {
  makeToggleDock,
  makeSetDockVisible,
  makeSetDockHeight,
  makeOpenInDock,
  makeRedockTab,
  persistDock,
  snapshotDockForProject,
  restoreDockForProject,
  collapseRestoredDockOnMobile,
  activeProjectDockTabCount,
} from "./dock-actions";

/** Tab types that can only have 1 instance per project (the Assistant: one overall) */
const SINGLETON_TYPES = new Set<TabType>(["settings", "git-log", "assistant", "waiting"]);

/**
 * One tab per table's data, per table's structure and per object's SQL, as in DBGate: opening one
 * again focuses it in whichever panel or floating window holds it, where other tabs are only
 * matched within their own panel.
 */
// A branch review is one too: its id names one tab, which opening it again focuses.
const ONE_PER_WORKSPACE_TYPES = new Set<TabType>(["database", "db-structure", "db-sql", "branch-review"]);

/** Tab types removed in a prior version — filter them out when loading persisted state */
const OBSOLETE_TAB_TYPES = new Set(["projects", "git-status", "git-graph", "card-file"]);

/**
 * A loaded layout repaired for this device: obsolete and foreign tabs dropped, tabs in
 * `windowTabIds` left out (a window here holds them), emptied panels removed.
 *
 * `healed` says whether the layout itself was broken — obsolete or foreign tabs, panels with
 * nothing of their own — which is worth writing back. Leaving out what a window holds is not:
 * that is this device's arrangement, and the layout is shared with devices that have no such
 * window (a phone keeps the Assistant as a grid tab), so it is returned as `windowHeld` instead.
 */
function migrateLoadedLayout(loaded: PanelLayout, projectName: string, windowTabIds: ReadonlySet<string>) {
  let healed = false;
  const windowHeld: WindowHeldTab[] = [];
  const ownTabCount: Record<string, number> = {};
  const panels: typeof loaded.panels = {};
  for (const [pid, panel] of Object.entries(loaded.panels)) {
    const kept = visibleTabs(panel.tabs, projectName).filter((t) => !OBSOLETE_TAB_TYPES.has(t.type));
    if (kept.length !== panel.tabs.length) healed = true;
    ownTabCount[pid] = kept.length;
    kept.forEach((tab, index) => { if (windowTabIds.has(tab.id)) windowHeld.push({ panelId: pid, tab, index }); });
    const tabs = kept.filter((t) => !windowTabIds.has(t.id));
    const tabHistory = panel.tabHistory.filter((id) => tabs.some((t) => t.id === id));
    const activeTabId = panel.activeTabId && tabs.some((t) => t.id === panel.activeTabId)
      ? panel.activeTabId
      : (tabHistory[tabHistory.length - 1] ?? tabs[0]?.id ?? null);
    panels[pid] = { ...panel, tabs, tabHistory, activeTabId };
  }

  // Apply the "no empty panel" invariant on restore, not just in closeTab:
  // the filtering above can empty a panel, and a grid id with no panel behind
  // it renders nothing either. The last panel always stays — the grid needs
  // something to render into.
  let grid = loaded.grid;
  for (const pid of grid.flat()) {
    if ((panels[pid]?.tabs.length ?? 0) > 0) continue;
    if (grid.flat().length <= 1) break;
    grid = gridRemovePanel(grid, pid);
    delete panels[pid];
    if (!ownTabCount[pid]) healed = true;
  }
  const focusedPanelId = grid.flat().includes(loaded.focusedPanelId)
    ? loaded.focusedPanelId
    : (grid.flat()[0] ?? loaded.focusedPanelId);
  return { panels, grid, focusedPanelId, healed, windowHeld };
}

/**
 * The shared __dock__ panel holds tabs from all projects. When the active
 * project changes, its rendered active tab must belong to that project —
 * otherwise the dock slot would show another project's terminal until the user
 * clicks a tab. Pick the most-recent dock tab (by history) for the project.
 */
function pickDockActiveTab(dockPanel: Panel | undefined, projectName: string): string | null {
  if (!dockPanel) return null;
  const projTabs = dockPanel.tabs.filter((t) => !t.projectId || t.projectId === projectName);
  if (projTabs.length === 0) return null;
  for (let i = dockPanel.tabHistory.length - 1; i >= 0; i--) {
    const id = dockPanel.tabHistory[i]!;
    if (projTabs.some((t) => t.id === id)) return id;
  }
  return projTabs[projTabs.length - 1]!.id;
}

/**
 * A new sessionless chat tab's metadata, resolved synchronously from the local cache —
 * "warm" — so the first painted frame already has a provider and permission. When the
 * cache cannot answer (no settings cached yet, or the resolved provider is not in the
 * cached list), the pending placeholder is kept and `ChatTab` resolves it over the
 * network instead.
 */
function resolveChatOpenMetadata(project: string | undefined, focusedProvider: string | undefined): Record<string, unknown> {
  const settings = readChatPreparationSettings();
  const cachedProviders = project ? readChatProviders(projectCacheId(projectRefForName(project))) : null;
  const resolvedProviderId = settings ? resolveNewChatProvider(settings, focusedProvider) : null;
  if (settings && resolvedProviderId && cachedProviders?.some((p) => p.id === resolvedProviderId)) {
    return {
      providerId: resolvedProviderId,
      permissionMode: settings.providers[resolvedProviderId]?.permission_mode ?? "bypassPermissions",
      // A cached default, which the tab's fresh prepare may still replace — unlike a mode
      // the user picks or a session ran with (see `permissionReplaceable` in chat-tab.tsx).
      permissionModeSource: "cache",
    };
  }
  return { providerPending: true, focusedProviderOnOpen: focusedProvider };
}

/**
 * The permission for a sessionless chat tab opened on a known provider (`/clear`, a
 * provider-specific "new chat"), so its chip is not blank until prepare answers. Only
 * fills in a mode the caller left empty or marked as a cached placeholder; a mode the
 * caller decided is kept as given.
 */
function resolveChatOpenPermission(metadata: Record<string, unknown>, providerId: string): Record<string, unknown> {
  if (metadata.permissionMode && metadata.permissionModeSource !== "cache") return {};
  const cached = readChatPreparationSettings()?.providers[providerId]?.permission_mode;
  return cached ? { permissionMode: cached, permissionModeSource: "cache" } : {};
}

function pushHistory(history: string[], id: string): string[] {
  const filtered = history.filter((h) => h !== id);
  filtered.push(id);
  if (filtered.length > 50) filtered.shift();
  return filtered;
}

// Stamp the just-activated tab with a wall-clock time. The mobile tab-switcher's
// "Recent" sort needs a GLOBAL most-recently-active order across split panels;
// per-panel tabHistory can't be merged into one because it has no cross-panel
// timestamp. Date.now() is monotonic enough across reloads (it persists with the
// tab), so the active tab always sorts first even after a refresh.
function stampActive(tabs: Tab[], id: string): Tab[] {
  const now = Date.now();
  return tabs.map((t) => (t.id === id ? { ...t, metadata: { ...t.metadata, lastActiveAt: now } } : t));
}

// ---------------------------------------------------------------------------
// Store interface
// ---------------------------------------------------------------------------
export interface PanelStore {
  panels: Record<string, Panel>;
  grid: string[][];
  focusedPanelId: string;
  currentProject: string | null;
  /** Session-local focus memory, isolated by project; non-chat tabs do not clear it. */
  lastFocusedChatProviders: Record<string, string>;

  /** Keep-alive: per-project grid snapshots (for hidden workspaces) */
  projectGrids: Record<string, string[][]>;
  projectFocused: Record<string, string>;

  /** Dock visibility + height for the currently active project. */
  dock: DockState;
  /** Per-project dock state snapshots (mirrors projectGrids pattern). */
  projectDock: Record<string, DockState>;
  /** Dock maximized (session-only — never persisted, resets on reload). */
  dockExpanded: boolean;

  // Project lifecycle
  switchProject: (projectName: string) => void;
  reloadProject: (projectName: string) => void;

  // Panel focus
  setFocusedPanel: (panelId: string, rememberChat?: boolean) => void;

  // Tab operations (operate on focused panel by default)
  openTab: (tab: Omit<Tab, "id">, panelId?: string) => string;
  closeTab: (tabId: string, panelId?: string) => void;
  setActiveTab: (tabId: string, panelId?: string) => void;
  updateTab: (tabId: string, updates: Partial<Omit<Tab, "id">>) => void;
  /** Pins or unpins a tab; pinned tabs stay at the start of their panel's bar. */
  setTabPinned: (tabId: string, pinned: boolean) => void;

  // Panel operations
  reorderTab: (tabId: string, panelId: string, newIndex: number) => void;
  moveTab: (tabId: string, fromPanelId: string, toPanelId: string, insertIndex?: number) => void;
  splitPanel: (direction: "left" | "right" | "up" | "down", tabId: string, sourcePanelId: string, targetPanelId?: string) => boolean;
  closePanel: (panelId: string) => void;

  // Dock actions
  toggleDock: () => void;
  setDockVisible: (visible: boolean) => void;
  setDockHeight: (pct: number) => void;
  /** Toggle dock maximize (session-only). */
  toggleDockExpanded: () => void;
  openInDock: (tab: Omit<Tab, "id">) => string;
  /** Park a terminal from a grid panel into __dock__ without killing the PTY session. */
  redockTab: (tabId: string, fromPanelId: string) => void;

  // Floating-window actions
  /**
   * Detach a tab into a floating window, returning the window id — or null when the
   * request is rejected (mobile, a tab type that cannot detach, or the window cap),
   * in which case nothing changed and the caller reports it.
   */
  popOutTab: (tabId: string, fromPanelId: string, options?: PopOutOptions) => string | null;
  /** Open a new tab straight into a new window, bypassing every grid; null when refused. */
  openTabInNewWindow: (tab: Omit<Tab, "id">, options?: { rect?: Rect }) => { tabId: string; windowId: string } | null;
  /** Send a window's tabs back to the grid and drop its panel. Runs on window close. */
  redockFromWindow: (windowId: string, originPanelId?: string | null) => void;

  // Helpers
  getPanelForTab: (tabId: string) => Panel | undefined;
  isMobile: () => boolean;
}

/**
 * A tab found already open inside a floating window is only "focused" if that window comes
 * forward, out of the dock if need be — a minimized window is not on screen at all.
 */
function raiseWindowOf(panelId: string): void {
  const windowId = windowIdFromPanelId(panelId);
  if (windowId) useWindowStore.getState().focus(windowId);
}

function defaultLayout(): { panels: Record<string, Panel>; grid: string[][]; focusedPanelId: string } {
  const panel = createPanel();
  // Dock panel is seeded into panels but deliberately absent from grid —
  // grid math (MAX_ROWS, split, column count) must never see DOCK_PANEL_ID.
  const dockPanel = createDockPanel();
  return {
    panels: { [panel.id]: panel, [DOCK_PANEL_ID]: dockPanel },
    grid: [[panel.id]],
    focusedPanelId: panel.id,
  };
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------
export const usePanelStore = create<PanelStore>()((set, get) => {
  /** Save only the active project's panels to localStorage.
   *
   * The dock panel lives in `panels` but NOT in `grid`, so grid.flat() would drop it.
   * We explicitly include it via the `dockPanel` field in PanelLayout.
   */
  function persist() {
    const { currentProject, panels, grid, focusedPanelId, dock } = get();
    if (!currentProject) return;
    const panelIds = new Set(grid.flat());
    const projectPanels: Record<string, Panel> = {};
    for (const [id, p] of Object.entries(panels)) {
      if (panelIds.has(id)) projectPanels[id] = p;
    }
    savePanelLayout(currentProject, withWindowHeldTabs(currentProject, {
      panels: projectPanels,
      grid,
      focusedPanelId,
      dock,
      dockPanel: panels[DOCK_PANEL_ID],
    }, panels));
  }

  /**
   * Move a tab out of a panel that is not on screen (another project's keep-alive grid) into
   * `toPanelId`, and write the owning project's layout without it, so a reload does not bring
   * a second copy back there. The live DOM node moves with the tab (TabPool reparents it), so
   * a chat inside keeps its stream.
   */
  function bringTabOnScreen(tabId: string, fromPanelId: string, toPanelId: string): void {
    set((s) => ({ panels: relocateTab(s.panels, tabId, fromPanelId, toPanelId), focusedPanelId: toPanelId }));
    const owner = projectOwningPanel(get().projectGrids, fromPanelId);
    if (owner && owner !== get().currentProject) {
      const saved = loadPanelLayout(owner);
      if (saved?.panels[fromPanelId]) {
        savePanelLayout(owner, withWindowHeldTabs(owner, { ...saved, panels: { ...saved.panels, [fromPanelId]: get().panels[fromPanelId]! } }, get().panels));
      }
    }
    persist();
  }

  function onScreen(panelId: string): boolean {
    return isPanelOnScreen(panelId, get().grid, get().isMobile());
  }

  /**
   * Every panel, those on screen first. Another project's kept panel can hold a tab of the same
   * id (a file both projects have open), and a tab looked up by id alone means the one in view.
   */
  function panelsOnScreenFirst(): Panel[] {
    const all = Object.values(get().panels);
    return [...all.filter((p) => onScreen(p.id)), ...all.filter((p) => !onScreen(p.id))];
  }

  /**
   * A tab found already open in a panel nobody sees — another project's kept panel, one left on
   * no grid — is brought to `toPanelId` instead of being activated where it is, which would do
   * nothing the user can see. A window panel is left to the window reconcile, as for singletons.
   * False when the tab is on screen already.
   */
  function bringHiddenTabOnScreen(tabId: string, fromPanelId: string, toPanelId: string): boolean {
    if (isWindowPanelId(fromPanelId) || onScreen(fromPanelId) || fromPanelId === toPanelId) return false;
    console.warn(`[panel-store] openTab: ${tabId} was in ${fromPanelId}, which is not on screen; moving it to ${toPanelId}`);
    bringTabOnScreen(tabId, fromPanelId, toPanelId);
    return true;
  }

  function findPanel(tabId: string): Panel | undefined {
    return panelsOnScreenFirst().find((p) => p.tabs.some((t) => t.id === tabId));
  }

  function resolvePanel(panelId?: string): string {
    return panelId ?? get().focusedPanelId;
  }

  /**
   * Where a tab asked for in `asked` opens: there while it is on screen; else in a grid panel,
   * which takes focus. A tab opened in a panel nobody sees (another project's kept panel, one
   * that is gone) would never be seen, and neither would every tab opened after it.
   * Null only when the grid has no panel at all.
   */
  function openTarget(asked: string): string | null {
    const { panels, grid, focusedPanelId, currentProject } = get();
    if (panels[asked] && onScreen(asked)) return asked;
    const flat = grid.flat().filter((id) => panels[id]);
    const fallback = flat.includes(focusedPanelId) ? focusedPanelId : flat[0];
    if (!fallback) return null;
    console.warn(`[panel-store] openTab: panel ${asked} is not on screen (project ${currentProject}, grid ${JSON.stringify(grid)}); opening in ${fallback}`);
    if (focusedPanelId !== fallback) set({ focusedPanelId: fallback });
    return fallback;
  }

  /**
   * The focus to commit when a tab was activated in `pid`.
   *
   * Focus decides where the next `openTab()` with no explicit panel lands, and a
   * floating window renders no tab bar — a tab opened inside one would be unreachable
   * until the window closes, and the id would be persisted with the layout. So
   * activating a tab that lives in a window leaves focus where it was: the window is
   * already in front of the user, nothing more is needed to "focus" it.
   *
   * Every caller here picks `pid` by scanning the whole `panels` map, which includes
   * the off-grid window panels — and other projects' kept panels, which are not on screen
   * at all: focus moved there sends every later tab out of sight, so it stays put too.
   */
  function focusAfterActivate(pid: string): string {
    return isWindowPanelId(pid) || !onScreen(pid) ? get().focusedPanelId : pid;
  }

  /**
   * A task tab: focus the open one (keeping it when this open is an edit or a double-click),
   * or swap the panel's preview tab for it in place. Null means "add it the ordinary way".
   */
  function openTaskTab(tabDef: Omit<Tab, "id">, pid: string, mobile: boolean): string | null {
    const taskId = tabDef.metadata!.taskId as string;
    const keep = tabDef.metadata?.preview !== true;
    const windows = mobile ? [] : Object.keys(get().panels).filter(isWindowPanelId);
    const onScreen = [...get().grid.flat(), ...windows].map((id) => get().panels[id]).filter((p): p is Panel => !!p);
    const plan = planTaskTabOpen(onScreen, pid, taskId, keep);
    if (plan.kind === "add") return null;
    const p = get().panels[plan.panelId]!;
    if (plan.kind === "focus") {
      const tabs = (plan.keep ? p.tabs.map((t) => (t.id === plan.tabId ? { ...t, metadata: keptMetadata(t.metadata) } : t)) : p.tabs);
      set((s) => ({
        focusedPanelId: focusAfterActivate(p.id),
        panels: { ...s.panels, [p.id]: { ...p, tabs: stampActive(tabs, plan.tabId), activeTabId: plan.tabId, tabHistory: pushHistory(p.tabHistory, plan.tabId) } },
      }));
      raiseWindowOf(p.id);
      persist();
      // A window panel is in no project's layout, so `persist` skips it.
      if (plan.keep && isWindowPanelId(p.id)) saveWindowPanels(get().panels);
      return plan.tabId;
    }
    // Replace the preview in place: the new tab takes its slot and its place in history.
    // The same id may live in another project's kept-alive panel (all-projects scope): suffix it
    // as the ordinary add path does, so keep, title sync and close never reach that other tab.
    const base = taskTabId(taskId);
    const taken = Object.values(get().panels).some((other) => other.id !== p.id && other.tabs.some((t) => t.id === base));
    const id = taken ? `${base}@${p.id}` : base;
    const tab: Tab = { ...tabDef, id, metadata: { ...tabDef.metadata, lastActiveAt: Date.now() } };
    const history = p.tabHistory.filter((h) => h !== plan.tabId);
    set((s) => ({
      focusedPanelId: focusAfterActivate(p.id),
      panels: { ...s.panels, [p.id]: { ...p, tabs: stampActive(replaceTabInPlace(p.tabs, plan.tabId, tab), id), activeTabId: id, tabHistory: pushHistory(history, id) } },
    }));
    persist();
    // A task window's preview is replaced in its window panel, which `persist` skips: without this
    // a reload brought the window back on the task it showed before.
    if (isWindowPanelId(p.id)) saveWindowPanels(get().panels);
    return id;
  }

  return {
    ...defaultLayout(),
    currentProject: null,
    lastFocusedChatProviders: {},
    projectGrids: {},
    projectFocused: {},
    dock: { visible: false, height: 30 },
    projectDock: {},
    dockExpanded: false,

    // Dock actions — factories receive (set, get) matching the closure style
    toggleDock: makeToggleDock(set, get),
    setDockVisible: makeSetDockVisible(set, get),
    setDockHeight: makeSetDockHeight(set, get),
    // Session-only maximize — no persist (mirrors dockExpanded field doc).
    toggleDockExpanded: () => set((s) => ({ dockExpanded: !s.dockExpanded })),
    openInDock: makeOpenInDock(set, get),
    redockTab: makeRedockTab(set, get),
    popOutTab: makePopOutTab(set, get),
    openTabInNewWindow: makeOpenTabInNewWindow(set, get),
    redockFromWindow: makeRedockFromWindow(set, get),

    switchProject: (projectName) => {
      // The Assistant's virtual project is a chat scope, never a workspace: its tab lives in
      // whichever grid is on screen, so there is no grid of its own to switch to.
      if (isAssistantProject(projectName)) return;
      // Every switch path lands here, so this is the one place that must start
      // warming the new project's cache — mounting the tabs that read it comes
      // right after. `__global__` is a virtual workspace with no server-side
      // project (and no path), so there is nothing to hydrate for it.
      if (projectName !== "__global__") {
        const project = useProjectStore.getState().projects.find((p) => p.name === projectName);
        if (project) void hydrateProjectCache(project);
      }

      // Window panels are global, not part of any project's layout blob, so they are
      // merged into the flat map once — before the first project reads it.
      hydrateWindowPanels(set, get);
      const { currentProject, panels, grid, focusedPanelId, projectGrids, projectFocused, dock, projectDock } = get();

      // No-op if same project
      if (currentProject === projectName) return;

      // Snapshot current project's state (grid + dock)
      const newProjectGrids = { ...projectGrids };
      const newProjectFocused = { ...projectFocused };
      // Snapshot dock into projectDock; __dock__ panel stays alive in panels map across switches
      const newProjectDock = currentProject
        ? snapshotDockForProject(currentProject, dock, projectDock)
        : { ...projectDock };

      if (currentProject) {
        newProjectGrids[currentProject] = grid;
        newProjectFocused[currentProject] = focusedPanelId;
        // Persist to localStorage (include dock + dockPanel for current project)
        const panelIds = new Set(grid.flat());
        const currentPanels: Record<string, Panel> = {};
        for (const [id, p] of Object.entries(panels)) {
          if (panelIds.has(id)) currentPanels[id] = p;
        }
        savePanelLayout(currentProject, withWindowHeldTabs(currentProject, {
          panels: currentPanels,
          grid,
          focusedPanelId,
          dock,
          dockPanel: panels[DOCK_PANEL_ID],
        }, panels));
      }

      // Already in memory → restore from snapshot (no localStorage read)
      if (newProjectGrids[projectName]) {
        // Never a grid naming a panel that went while the project was out of sight, nor focus
        // on one: a tab asked for would open nowhere.
        const kept = newProjectGrids[projectName]!;
        let restoredGrid = kept.map((row) => row.filter((id) => panels[id])).filter((row) => row.length > 0);
        let heldPanels = panels;
        if (restoredGrid.length === 0) {
          const p = createPanel();
          heldPanels = { ...panels, [p.id]: p };
          restoredGrid = [[p.id]];
        }
        if (restoredGrid.flat().length !== kept.flat().length) {
          console.warn(`[panel-store] switchProject(${projectName}): its kept grid ${JSON.stringify(kept)} named panels that are gone; showing ${JSON.stringify(restoredGrid)}`);
          newProjectGrids[projectName] = restoredGrid;
        }
        const remembered = newProjectFocused[projectName];
        const restoredFocused = remembered && restoredGrid.flat().includes(remembered) ? remembered : restoredGrid[0]![0]!;
        // Restore dock state for target project; __dock__ panel stays in panels (keep-alive).
        // Point the shared dock panel's active tab at THIS project's tab so the slot
        // doesn't render another project's terminal after the switch.
        const restoredDock = restoreDockForProject(projectName, newProjectDock);
        const existingDockPanel = heldPanels[DOCK_PANEL_ID];
        const nextPanels = existingDockPanel
          ? { ...heldPanels, [DOCK_PANEL_ID]: { ...existingDockPanel, activeTabId: pickDockActiveTab(existingDockPanel, projectName) } }
          : heldPanels;
        set({
          currentProject: projectName,
          panels: nextPanels,
          grid: restoredGrid,
          focusedPanelId: restoredFocused,
          projectGrids: newProjectGrids,
          projectFocused: newProjectFocused,
          dock: restoredDock,
          projectDock: newProjectDock,
        });
        return;
      }

      // Load from localStorage
      const loaded = loadPanelLayout(projectName);
      if (loaded && Object.keys(loaded.panels).length > 0) {
        // Migrate: drop obsolete tab types, and tabs belonging to another project.
        // A foreign tab is filtered out of the tab bar, so it can never be closed —
        // and closeTab is the only thing that removes an emptied panel, so leaving
        // one behind wedges its panel permanently (it renders as a blank slot).
        // A tab one of this device's floating windows holds is not put in the grid as well. The
        // windows are this device's own, while the layout may have come from another device
        // through the server (a phone keeps the Assistant as a grid tab, a desktop in a window):
        // two panels holding one tab id mount one body, and the other shows a blank window.
        const migrated = migrateLoadedLayout(loaded, projectName, windowTabIds(panels));
        const { panels: migratedPanels, grid: migratedGrid, focusedPanelId: migratedFocused, healed } = migrated;
        rememberWindowHeldTabs(projectName, migrated.windowHeld);

        // Merge into flat panels map (keep-alive: old panels stay).
        // The shared __dock__ panel holds live tabs from ALL projects — union the
        // loaded project's persisted dock tabs into it rather than replacing, so a
        // different project's live terminal (its xterm/PTY) is never dropped on the
        // first switch to a not-yet-loaded project.
        const existingDock = panels[DOCK_PANEL_ID] ?? createDockPanel();
        const incomingDock = loaded.dockPanel ?? createDockPanel();
        const mergedDockTabs = [...existingDock.tabs];
        for (const t of incomingDock.tabs) {
          if (!mergedDockTabs.some((x) => x.id === t.id)) mergedDockTabs.push(t);
        }
        const mergedDockPanel = {
          ...existingDock,
          tabs: mergedDockTabs,
          tabHistory: [...new Set([...existingDock.tabHistory, ...incomingDock.tabHistory])].filter(
            (id) => mergedDockTabs.some((t) => t.id === id),
          ),
          activeTabId: null as string | null,
        };
        // Focus the switched-to project's own dock tab (not another project's).
        mergedDockPanel.activeTabId = pickDockActiveTab(mergedDockPanel, projectName);
        const mergedPanels = { ...panels, ...migratedPanels, [DOCK_PANEL_ID]: mergedDockPanel };
        newProjectGrids[projectName] = migratedGrid;
        newProjectFocused[projectName] = migratedFocused;
        const restoredDock = collapseRestoredDockOnMobile(
          loaded.dock ?? restoreDockForProject(projectName, newProjectDock),
          get().isMobile(),
        );
        set({
          currentProject: projectName,
          panels: mergedPanels,
          grid: migratedGrid,
          focusedPanelId: migratedFocused,
          projectGrids: newProjectGrids,
          projectFocused: newProjectFocused,
          dock: restoredDock,
          projectDock: newProjectDock,
        });
        // Write the healed layout back so the repair sticks (and reaches the server
        // blob), instead of being redone on every load. Written as repaired *without* leaving
        // out what a window here holds: that is this device's view, and writing it would
        // delete the tab from every other device's layout.
        if (healed) {
          const shared = migrated.windowHeld.length > 0 ? migrateLoadedLayout(loaded, projectName, new Set()) : migrated;
          savePanelLayout(projectName, {
            panels: shared.panels,
            grid: shared.grid,
            focusedPanelId: shared.focusedPanelId,
            dock: restoredDock,
            dockPanel: mergedDockPanel,
          });
        }
      } else {
        // Create empty layout — EmptyPanel will show quick-open buttons
        const p = createPanel();
        const newGrid = [[p.id]];

        // Merge into flat panels map; preserve existing __dock__ (keep-alive)
        const mergedPanels = { ...panels, [p.id]: p };
        newProjectGrids[projectName] = newGrid;
        newProjectFocused[projectName] = p.id;
        const restoredDock = restoreDockForProject(projectName, newProjectDock);
        savePanelLayout(projectName, {
          panels: { [p.id]: p },
          grid: newGrid,
          focusedPanelId: p.id,
          dock: restoredDock,
          dockPanel: panels[DOCK_PANEL_ID],
        });
        set({
          currentProject: projectName,
          panels: mergedPanels,
          grid: newGrid,
          focusedPanelId: p.id,
          projectGrids: newProjectGrids,
          projectFocused: newProjectFocused,
          dock: restoredDock,
          projectDock: newProjectDock,
        });
      }
    },

    reloadProject: (projectName) => {
      const { projectGrids, projectFocused, projectDock, panels, currentProject, grid } = get();
      // Clear in-memory cache so switchProject re-reads from localStorage
      const newGrids = { ...projectGrids };
      const newFocused = { ...projectFocused };
      const newProjectDock = { ...projectDock };
      delete newGrids[projectName];
      delete newFocused[projectName];
      // Clear per-project dock snapshot so it reloads from localStorage
      delete newProjectDock[projectName];

      // Remove old grid panels belonging to this project from flat map.
      // IMPORTANT: __dock__ is a shared panel — never delete it on reload,
      // because terminals from OTHER projects would lose their xterm buffer.
      // Instead, filter out only this project's dock tabs by projectId.
      // The open project's grid is the live one: its entry in projectGrids is the snapshot
      // taken when it was loaded, without the panels split off since. Left behind, those
      // would stay in memory with their tabs on no grid, and a chat found in one would be
      // "shown" there.
      const oldPanelIds = new Set([
        ...(projectGrids[projectName]?.flat() ?? []),
        ...(currentProject === projectName ? grid.flat() : []),
      ]);
      const cleanedPanels = { ...panels };
      for (const id of oldPanelIds) {
        // Never remove the shared dock panel during project reload
        if (id !== DOCK_PANEL_ID) delete cleanedPanels[id];
      }

      // Clear this project's dock tabs from __dock__ (filter by projectId)
      const dockPanel = cleanedPanels[DOCK_PANEL_ID];
      if (dockPanel) {
        const remainingTabs = dockPanel.tabs.filter((t) => t.projectId !== projectName);
        const remainingIds = new Set(remainingTabs.map((t) => t.id));
        cleanedPanels[DOCK_PANEL_ID] = {
          ...dockPanel,
          tabs: remainingTabs,
          tabHistory: dockPanel.tabHistory.filter((id) => remainingIds.has(id)),
          activeTabId: dockPanel.activeTabId && remainingIds.has(dockPanel.activeTabId)
            ? dockPanel.activeTabId
            : remainingTabs[remainingTabs.length - 1]?.id ?? null,
        };
      }

      // A window panel is off-grid, so the loop above never reaches it: a floating
      // window would keep showing a tab of a project that no longer exists.
      const stripped = stripProjectFromWindowPanels(cleanedPanels, projectName);

      set({
        projectGrids: newGrids,
        projectFocused: newFocused,
        projectDock: newProjectDock,
        panels: stripped.panels,
        currentProject: null,
      });
      saveWindowPanels(stripped.panels);
      for (const windowId of stripped.windowIdsToClose) useWindowStore.getState().close(windowId);
      // Re-trigger full load from localStorage
      get().switchProject(projectName);
    },

    setFocusedPanel: (panelId, rememberChat = true) => {
      // Focus drives where the next tab opens, so it must stay on a real, on-grid panel.
      if (isWindowPanelId(panelId)) return;
      const panel = get().panels[panelId];
      if (!panel) return;
      set({ focusedPanelId: panelId });
      if (rememberChat) rememberChatProvider(panel.tabs.find((t) => t.id === panel.activeTabId));
    },

    openTab: (tabDef, panelId?) => {
      if (useSettingsStore.getState().minimalMode && !isMinimalTab(tabDef.type)) {
        toast.info("This feature needs full mode. Restart PPM without --minimal.");
        return "";
      }
      const mobile = get().isMobile();
      // On mobile, always open in first panel (tabs merged in mobile nav)
      const asked = mobile
        ? (get().grid[0]?.[0] ?? resolvePanel(panelId))
        : resolvePanel(panelId);
      const pid = openTarget(asked);
      if (!pid) {
        console.warn(`[panel-store] openTab(${tabDef.type}): no panel to open in (asked ${asked}, project ${get().currentProject}, grid ${JSON.stringify(get().grid)})`);
        return "";
      }

      if (tabDef.type === "chat" && !tabDef.metadata?.sessionId && !tabDef.metadata?.providerId) {
        const project = tabDef.projectId ?? (tabDef.metadata?.projectName as string | undefined) ?? get().currentProject ?? undefined;
        const focusedProvider = project ? get().lastFocusedChatProviders[project] : undefined;
        tabDef = { ...tabDef, metadata: { ...tabDef.metadata, ...resolveChatOpenMetadata(project, focusedProvider) } };
      } else if (tabDef.type === "chat" && tabDef.metadata && !tabDef.metadata.sessionId && typeof tabDef.metadata.providerId === "string") {
        tabDef = { ...tabDef, metadata: { ...tabDef.metadata, ...resolveChatOpenPermission(tabDef.metadata, tabDef.metadata.providerId) } };
      }

      // Terminal: compute next available index if not provided
      if (tabDef.type === "terminal" && !tabDef.metadata?.terminalIndex) {
        const allTabs = Object.values(get().panels).flatMap((p) => p.tabs);
        const terminalNums = allTabs
          .filter((t) => t.type === "terminal")
          .map((t) => {
            const match = t.id.match(/^terminal:(\d+)/);
            return match ? parseInt(match[1]!, 10) : 0;
          });
        const nextIndex = terminalNums.length > 0 ? Math.max(...terminalNums) + 1 : 1;
        tabDef = { ...tabDef, metadata: { ...tabDef.metadata, terminalIndex: nextIndex } };
      }

      const baseId = deriveTabId(tabDef.type, tabDef.metadata);

      // Chat: focus an already-open session across ALL panels. A chat started as
      // "New Chat" keeps its random-minted id even after it acquires a sessionId
      // (chat-tab only rewrites metadata, not the tab id), so deriveTabId's
      // chat:{provider}/{sessionId} never matches the live tab. Match on the real
      // sessionId instead so re-opening from history focuses the tab, not a dupe.
      //
      // A design tab hosts a chat session too, and it is the session's real home: opening a
      // design session from history or a notification must focus its design tab, never
      // start a plain chat that has left design mode.
      if (tabDef.type === "chat" && tabDef.metadata?.sessionId) {
        const sid = tabDef.metadata.sessionId;
        for (const p of panelsOnScreenFirst()) {
          const existing = p.tabs.find((t) => tabSessionId(t) === sid && (!useSettingsStore.getState().minimalMode || t.type === "chat"));
          if (existing) {
            rememberChatProvider(existing);
            if (bringHiddenTabOnScreen(existing.id, p.id, pid)) return existing.id;
            set((s) => ({
              focusedPanelId: focusAfterActivate(p.id),
              panels: {
                ...s.panels,
                [p.id]: { ...p, tabs: stampActive(p.tabs, existing.id), activeTabId: existing.id, tabHistory: pushHistory(p.tabHistory, existing.id) },
              },
            }));
            raiseWindowOf(p.id);
            persist();
            return existing.id;
          }
        }
      }

      // One tab per design, across ALL panels. Matched by slug *and* project, because the
      // panels map also holds the keep-alive layouts of other projects, whose designs can
      // share a slug with this one.
      if (tabDef.type === "design") {
        const slug = tabDef.metadata?.designSlug;
        const project = tabDef.projectId ?? tabDef.metadata?.projectName;
        for (const p of panelsOnScreenFirst()) {
          const existing = p.tabs.find((t) => t.type === "design" && t.metadata?.designSlug === slug
            && (t.projectId ?? t.metadata?.projectName) === project);
          if (existing) {
            if (bringHiddenTabOnScreen(existing.id, p.id, pid)) return existing.id;
            set((s) => ({
              focusedPanelId: focusAfterActivate(p.id),
              panels: {
                ...s.panels,
                [p.id]: { ...p, tabs: stampActive(p.tabs, existing.id), activeTabId: existing.id, tabHistory: pushHistory(p.tabHistory, existing.id) },
              },
            }));
            raiseWindowOf(p.id);
            persist();
            return existing.id;
          }
        }
      }

      // A task opens as a preview tab (italic) that the next selection replaces in place; an
      // edit or a double-click keeps it. Rules in `task-tab-preview.ts`; only panels on screen
      // count, as for the one-per-workspace types below.
      if (tabDef.type === "task" && typeof tabDef.metadata?.taskId === "string") {
        const opened = openTaskTab(tabDef, pid, mobile);
        if (opened) return opened;
      }

      // The grid and the floating windows only: other projects' keep-alive panels are not on
      // screen, and neither is a window on a phone, where the window layer does not render.
      if (ONE_PER_WORKSPACE_TYPES.has(tabDef.type)) {
        const windows = mobile ? [] : Object.keys(get().panels).filter(isWindowPanelId);
        // A branch review can be dragged into the dock, which is then where it is brought back.
        const docked = tabDef.type === "branch-review" ? [DOCK_PANEL_ID] : [];
        const onScreen = [...get().grid.flat(), ...docked, ...windows];
        for (const opid of onScreen) {
          const p = get().panels[opid];
          const existing = p?.tabs.find((t) => t.id === baseId || t.id.startsWith(`${baseId}@`));
          if (!p || !existing) continue;
          set((s) => ({
            focusedPanelId: focusAfterActivate(p.id),
            panels: {
              ...s.panels,
              [p.id]: { ...p, tabs: stampActive(p.tabs, existing.id), activeTabId: existing.id, tabHistory: pushHistory(p.tabHistory, existing.id) },
            },
          }));
          const windowId = windowIdFromPanelId(p.id);
          if (windowId) {
            useWindowStore.getState().focus(windowId);
            saveWindowPanels(get().panels);
          }
          if (p.id === DOCK_PANEL_ID) get().setDockVisible(true);
          persist();
          return existing.id;
        }
      }

      // Singleton check — focus existing across ALL panels
      if (SINGLETON_TYPES.has(tabDef.type)) {
        for (const p of Object.values(get().panels)) {
          const existing = p.tabs.find((t) => t.id === baseId);
          // A singleton with no project is wherever it was opened, which can be another
          // project's grid that is not on screen: bring it here instead of focusing it there.
          // A window panel is left to the window reconcile, which owns that hand-back.
          if (existing && !existing.projectId && !isWindowPanelId(p.id)
            && !isPanelOnScreen(p.id, get().grid, mobile) && get().panels[pid]) {
            bringTabOnScreen(existing.id, p.id, pid);
            return existing.id;
          }
          if (existing) {
            set((s) => ({
              focusedPanelId: focusAfterActivate(p.id),
              panels: {
                ...s.panels,
                [p.id]: {
                  ...p,
                  tabs: stampActive(p.tabs, existing.id),
                  activeTabId: existing.id,
                  tabHistory: pushHistory(p.tabHistory, existing.id),
                },
              },
            }));
            raiseWindowOf(p.id);
            persist();
            return existing.id;
          }
        }
      }

      // No tab holds this session, or the check above would have focused it. A chat tab keeps
      // the id it was opened with when its session is switched in place (its own History, a
      // cleared or migrated session), so one still answering to this id shows another
      // conversation — and focusing it left the session impossible to open.
      const sessionChat = tabDef.type === "chat" && !!tabDef.metadata?.sessionId;

      // Mobile: dedup across all panels (merged tab bar shows all tabs)
      if (mobile && !sessionChat) {
        for (const gpid of get().grid.flat()) {
          const p = get().panels[gpid];
          if (!p) continue;
          const existing = p.tabs.find((t) => t.id === baseId || t.id.startsWith(`${baseId}@`));
          if (existing) {
            set((s) => ({
              focusedPanelId: p.id,
              panels: {
                ...s.panels,
                [p.id]: { ...p, tabs: stampActive(p.tabs, existing.id), activeTabId: existing.id, tabHistory: pushHistory(p.tabHistory, existing.id) },
              },
            }));
            persist();
            return existing.id;
          }
        }
      }

      // Non-singleton: dedup within SAME panel only
      const currentPanel = get().panels[pid]!;
      const existingInPanel = sessionChat ? undefined : currentPanel.tabs.find((t) => t.id === baseId);
      if (existingInPanel) {
        set((s) => ({
          panels: {
            ...s.panels,
            [pid]: {
              ...currentPanel,
              tabs: stampActive(currentPanel.tabs, existingInPanel.id),
              activeTabId: existingInPanel.id,
              tabHistory: pushHistory(currentPanel.tabHistory, existingInPanel.id),
            },
          },
        }));
        persist();
        return existingInPanel.id;
      }

      // Check if same base ID exists in OTHER panels (split case)
      const existsElsewhere = Object.values(get().panels).some(
        (p) => p.id !== pid && p.tabs.some((t) => t.id === baseId),
      );
      const idTaken = sessionChat && Object.values(get().panels).some((p) => p.tabs.some((t) => t.id === baseId));
      const id = idTaken ? `${baseId}@${randomId()}` : existsElsewhere ? `${baseId}@${pid}` : baseId;

      const tab: Tab = { ...tabDef, id, metadata: { ...tabDef.metadata, lastActiveAt: Date.now() } };
      set((s) => {
        const p = s.panels[pid]!;
        return {
          focusedPanelId: pid,
          panels: {
            ...s.panels,
            [pid]: {
              ...p,
              tabs: [...p.tabs, tab],
              activeTabId: id,
              tabHistory: pushHistory(p.tabHistory, id),
            },
          },
        };
      });
      persist();
      return id;
    },

    closeTab: (tabId, panelId?) => {
      const panel = panelId ? get().panels[panelId] : findPanel(tabId);
      if (!panel) return;
      const pid = panel.id;
      const closing = panel.tabs.find((t) => t.id === tabId);
      // A chat with a session can come back with Reopen Closed Chat.
      rememberClosedTab(closing);
      // The draft it kept before it had a session belongs to this tab alone.
      discardNewChatDraft(closing);

      // Closing a terminal ends it, from a grid panel and from the dock alike.
      // Parking a live session is an explicit action ("Move to Dock" / redockTab),
      // never a side effect of close.
      // Clear persisted terminal session so reopening creates a fresh PTY.
      if (tabId.startsWith("terminal:")) {
        try { localStorage.removeItem(`ppm:terminal-session:${tabId}`); } catch { /* */ }
      }

      set((s) => {
        const p = s.panels[pid]!;
        const newTabs = p.tabs.filter((t) => t.id !== tabId);
        const newHistory = p.tabHistory.filter((h) => h !== tabId);
        let newActive = p.activeTabId;
        if (p.activeTabId === tabId) {
          const prevId = newHistory.length > 0 ? newHistory[newHistory.length - 1] : null;
          newActive = prevId && newTabs.some((t) => t.id === prevId)
            ? prevId
            : newTabs[newTabs.length - 1]?.id ?? null;
        }

        // A panel off the open grid (another project's kept one) leaves *its* grid, not this
        // one, and that project's focus moves off it — see withoutEmptiedOffGridPanel.
        const offGrid = !s.grid.some((row) => row.includes(pid)) && !isWindowPanelId(pid) && pid !== DOCK_PANEL_ID;
        if (newTabs.length === 0 && offGrid) {
          const emptied = { ...s.panels, [pid]: { ...p, tabs: newTabs, activeTabId: newActive, tabHistory: newHistory } };
          return withoutEmptiedOffGridPanel({ ...s, panels: emptied }, pid) ?? { panels: emptied };
        }

        // Auto-close panel if empty and not the last one in current grid.
        // Guard: never delete __dock__ — it lives outside `grid` (gridRemovePanel is a
        // no-op for it) so the map-delete would destroy the reserved dock panel, and a
        // later redock (moveTab → __dock__) would silently no-op (to === undefined),
        // leaving the terminal stuck in the grid while an empty dock opens.
        // A window panel is exempt from the "keep the last panel" rule: that rule
        // protects the grid from ending up with nothing to render, and a window panel
        // is not in the grid. Leaving it behind would strand an empty floating window.
        const gridPanelCount = s.grid.flat().length;
        const removable = isWindowPanelId(pid) || (gridPanelCount > 1 && pid !== DOCK_PANEL_ID);
        if (newTabs.length === 0 && removable) {
          const { [pid]: _, ...rest } = s.panels;
          const newGrid = gridRemovePanel(s.grid, pid);
          // Focus must land on a panel still in the grid — Object.keys(rest)
          // can return keep-alive panels from other projects (off-grid).
          const newFocused = s.focusedPanelId === pid
            ? (newGrid.flat()[0] ?? Object.keys(rest)[0]!)
            : s.focusedPanelId;
          return { panels: rest, grid: newGrid, focusedPanelId: newFocused };
        }

        return {
          panels: { ...s.panels, [pid]: { ...p, tabs: newTabs, activeTabId: newActive, tabHistory: newHistory } },
        };
      });
      persist();

      // Auto-close the dock when its last terminal is closed (no empty state).
      if (pid === DOCK_PANEL_ID && activeProjectDockTabCount(get) === 0) {
        get().setDockVisible(false);
      }

      // A window that lost its last tab closes with it — it can never show anything again.
      if (isWindowPanelId(pid)) syncWindowPanel(set, get, pid);
    },

    setActiveTab: (tabId, panelId?) => {
      const panel = panelId ? get().panels[panelId] : findPanel(tabId);
      if (!panel) return;
      rememberChatProvider(panel.tabs.find((t) => t.id === tabId));
      const pid = panel.id;
      set((s) => {
        const p = s.panels[pid]!;
        return {
          focusedPanelId: focusAfterActivate(pid),
          panels: { ...s.panels, [pid]: { ...p, tabs: stampActive(p.tabs, tabId), activeTabId: tabId, tabHistory: pushHistory(p.tabHistory, tabId) } },
        };
      });
      persist();
    },

    updateTab: (tabId, updates) => {
      const panel = findPanel(tabId);
      if (!panel) return;
      set((s) => ({
        panels: {
          ...s.panels,
          [panel.id]: { ...panel, tabs: panel.tabs.map((t) => (t.id === tabId ? { ...t, ...updates } : t)) },
        },
      }));
      // A tab in a floating window is in no project's layout, so `persist` never writes it:
      // without this, what a tab learns there (the session a new chat or the Assistant just
      // created) is gone after a reload, which brings the window back on the stale tab.
      if (isWindowPanelId(panel.id)) saveWindowPanels(get().panels);
      persist();
    },

    setTabPinned: (tabId, pinned) => {
      const panel = findPanel(tabId);
      if (!panel) return;
      const tabs = withPinned(panel.tabs, tabId, pinned);
      if (tabs === panel.tabs) return;
      set((s) => ({ panels: { ...s.panels, [panel.id]: { ...panel, tabs } } }));
      // A floating window's panel is in no project's layout, so `persist` skips it (as in updateTab).
      if (isWindowPanelId(panel.id)) saveWindowPanels(get().panels);
      persist();
    },

    reorderTab: (tabId, panelId, newIndex) => {
      const panel = get().panels[panelId];
      if (!panel) return;
      const oldIndex = panel.tabs.findIndex((t) => t.id === tabId);
      if (oldIndex === -1 || oldIndex === newIndex) return;
      const newTabs = [...panel.tabs];
      const [moved] = newTabs.splice(oldIndex, 1);
      newTabs.splice(newIndex, 0, moved!);
      // A drag cannot cross the pinned edge: pins stay first, so a tab dropped among them lands
      // right after them, and a pinned one dropped among the others lands at the end of the pins.
      set((s) => ({ panels: { ...s.panels, [panelId]: { ...panel, tabs: pinnedFirst(newTabs) } } }));
      persist();
    },

    moveTab: (tabId, fromPanelId, toPanelId, insertIndex?) => {
      if (fromPanelId === toPanelId) return;
      const from = get().panels[fromPanelId];
      const to = get().panels[toPanelId];
      if (!from || !to) return;

      const tab = from.tabs.find((t) => t.id === tabId);
      if (!tab) return;

      const fromTabs = from.tabs.filter((t) => t.id !== tabId);
      const fromHistory = from.tabHistory.filter((h) => h !== tabId);
      const fromActive = from.activeTabId === tabId
        ? (fromHistory[fromHistory.length - 1] ?? fromTabs[fromTabs.length - 1]?.id ?? null)
        : from.activeTabId;

      let toTabs = [...to.tabs];
      if (insertIndex !== undefined) toTabs.splice(insertIndex, 0, tab);
      else toTabs.push(tab);
      toTabs = pinnedFirst(toTabs);

      set((s) => {
        const gridPanelCount = s.grid.flat().length;
        // Auto-close empty source panel if not last in current grid.
        // Guard: never attempt to remove __dock__ from the grid — it is intentionally
        // absent from grid and gridRemovePanel would be a no-op, but the panels-map
        // delete would destroy the dock panel entirely. The dock is reserved and outlives
        // its tabs; only its visibility follows them.
        // A window panel is skipped for a different reason: its lifetime belongs to the
        // floating window, so syncWindowPanel below drops it together with the window
        // rather than leaving an open, empty one behind.
        const offGridSource = fromPanelId === DOCK_PANEL_ID || isWindowPanelId(fromPanelId);
        if (fromTabs.length === 0 && gridPanelCount > 1 && !offGridSource) {
          const { [fromPanelId]: _, ...rest } = s.panels;
          return {
            panels: {
              ...rest,
              [toPanelId]: { ...to, tabs: toTabs, activeTabId: tabId, tabHistory: pushHistory(to.tabHistory, tabId) },
            },
            grid: gridRemovePanel(s.grid, fromPanelId),
            focusedPanelId: toPanelId,
          };
        }

        return {
          focusedPanelId: toPanelId,
          panels: {
            ...s.panels,
            [fromPanelId]: { ...from, tabs: fromTabs, activeTabId: fromActive, tabHistory: fromHistory },
            [toPanelId]: { ...to, tabs: toTabs, activeTabId: tabId, tabHistory: pushHistory(to.tabHistory, tabId) },
          },
        };
      });
      persist();

      // Moving the last tab out of a window empties it exactly as closing that tab would,
      // and the window has no tab bar to fill itself from — same owner, same outcome.
      if (isWindowPanelId(fromPanelId)) syncWindowPanel(set, get, fromPanelId);
    },

    splitPanel: (direction, tabId, sourcePanelId, targetPanelId?) => {
      const { grid, panels } = get();
      const mobile = get().isMobile();
      const source = panels[sourcePanelId];
      if (!source) return false;

      const tab = source.tabs.find((t) => t.id === tabId);
      if (!tab) return false;

      // Use target panel's position for grid insertion (where the drop happened)
      const positionPanelId = targetPanelId ?? sourcePanelId;
      const pos = findPanelPosition(grid, positionPanelId);
      if (!pos) return false;

      // Check constraints — grid is row-major: grid[row][col]
      const isHorizontal = direction === "left" || direction === "right";
      const isVertical = direction === "up" || direction === "down";
      if (isHorizontal && (grid[pos.row]?.length ?? 0) >= maxColumns(mobile)) return false;
      if (isVertical && grid.length >= MAX_ROWS) return false;

      const newPanel = createPanel([tab], tab.id);
      newPanel.tabHistory = [tab.id];

      // Remove tab from source
      const srcTabs = source.tabs.filter((t) => t.id !== tabId);
      const srcHistory = source.tabHistory.filter((h) => h !== tabId);
      const srcActive = source.activeTabId === tabId
        ? (srcHistory[srcHistory.length - 1] ?? srcTabs[srcTabs.length - 1]?.id ?? null)
        : source.activeTabId;

      let newGrid: string[][];
      if (isHorizontal) {
        // Add column within the same row
        newGrid = grid.map((row, r) => {
          if (r !== pos.row) return row;
          const newRow = [...row];
          const insertCol = direction === "right" ? pos.col + 1 : pos.col;
          newRow.splice(insertCol, 0, newPanel.id);
          return newRow;
        });
      } else {
        // Add new row to the grid
        newGrid = [...grid];
        const insertRow = direction === "down" ? pos.row + 1 : pos.row;
        newGrid.splice(insertRow, 0, [newPanel.id]);
      }

      set((s) => {
        const gridPanelCount = s.grid.flat().length;
        let updatedPanels = {
          ...s.panels,
          [newPanel.id]: newPanel,
        };

        // If source is now empty and not last panel in grid, remove it
        if (srcTabs.length === 0 && gridPanelCount > 1) {
          const { [sourcePanelId]: _, ...rest } = updatedPanels;
          updatedPanels = rest;
          newGrid = gridRemovePanel(newGrid, sourcePanelId);
        } else {
          updatedPanels[sourcePanelId] = { ...source, tabs: srcTabs, activeTabId: srcActive, tabHistory: srcHistory };
        }

        return { panels: updatedPanels, grid: newGrid, focusedPanelId: newPanel.id };
      });
      persist();
      return true;
    },

    closePanel: (panelId) => {
      const { panels, grid } = get();
      if (grid.flat().length <= 1) return;

      const panel = panels[panelId];
      if (!panel) return;

      // Find neighbor to merge tabs into
      const pos = findPanelPosition(grid, panelId);
      const allIds = grid.flat();
      const idx = allIds.indexOf(panelId);
      const neighborId = idx > 0 ? allIds[idx - 1]! : allIds[1]!;
      const neighbor = panels[neighborId];
      if (!neighbor) return;

      set((s) => {
        const { [panelId]: _, ...rest } = s.panels;
        const mergedTabs = [...neighbor.tabs, ...panel.tabs];
        const mergedActive = neighbor.activeTabId ?? panel.activeTabId;
        return {
          panels: {
            ...rest,
            [neighborId]: { ...neighbor, tabs: mergedTabs, activeTabId: mergedActive, tabHistory: [...neighbor.tabHistory, ...panel.tabHistory] },
          },
          grid: gridRemovePanel(s.grid, panelId),
          focusedPanelId: neighborId,
        };
      });
      persist();
    },

    getPanelForTab: (tabId) => findPanel(tabId),

    isMobile: () => typeof window !== "undefined" && window.innerWidth < 768,
  };
});

// Observe activation as well as a provider change in the focused composer. Updates
// from background chats must never replace the user's most recent focus choice.
function rememberChatProvider(tab: Tab | undefined) {
  const state = usePanelStore.getState();
  if (tab?.type !== "chat" || tab.metadata?.providerPending) return;
  const project = tab.projectId ?? (tab.metadata?.projectName as string | undefined) ?? state.currentProject;
  const provider = (tab.metadata?.providerId as string | undefined) ?? "claude";
  if (provider === "default") return; // Unresolved tab placeholder, not a provider.
  if (!project || state.lastFocusedChatProviders[project] === provider) return;
  usePanelStore.setState({ lastFocusedChatProviders: {
    ...state.lastFocusedChatProviders, [project]: provider,
  } });
}

usePanelStore.subscribe((state, previous) => {
  const panel = state.panels[state.focusedPanelId];
  const tab = panel?.tabs.find((t) => t.id === panel.activeTabId);
  // A panel's chrome can change the destination for new tabs without focusing
  // its chat. Actual body/tab focus is recorded explicitly by the actions above.
  const oldPanel = previous.panels[state.focusedPanelId];
  const oldTab = oldPanel?.tabs.find((t) => t.id === oldPanel.activeTabId);
  if (tab?.id === oldTab?.id
    && tab?.metadata?.providerId === oldTab?.metadata?.providerId
    && state.currentProject === previous.currentProject) return;
  rememberChatProvider(tab);
});
