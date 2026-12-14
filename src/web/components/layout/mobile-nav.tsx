import { AssistantWaitingCounts } from "@/components/assistant/waiting-counts";
import { isMinimalTab } from "@/lib/minimal-mode";
import { useAssistantWaitingTotal } from "@/stores/assistant-waiting-store";
import { useSettingsStore } from "@/stores/settings-store";
import { useState, useCallback, useMemo } from "react";
import {
  Terminal, Menu, X, Layers, Plus,
  Copy, Download, Pencil, Trash2, Columns2, Circle, Tag, Check, XSquare, ChevronsRight, ChevronUp, Pin, PinOff,
} from "@/lib/icons";
import { usePanelStore } from "@/stores/panel-store";
import { WakeLockMobileBadge } from "./wake-lock-indicator";
import { closeTabsAsked, tabHoldsUnsavedWork } from "@/stores/tab-close-confirm-store";
import { bulkCloseIds, type BulkClose } from "@/lib/tab-pins";
import { useShallow } from "zustand/react/shallow";
import { useProjectStore, resolveOrder } from "@/stores/project-store";
import { useFileStore, type FileNode } from "@/stores/file-store";
import { useCompareStore } from "@/stores/compare-store";
import { openCompareTab } from "@/lib/open-compare-tab";
import { useProjectTags } from "@/components/chat/tag-filter-chips";
import { resolveProjectColor } from "@/lib/project-palette";
import { ProjectAvatar } from "@/components/layout/project-avatar";
import type { Tab } from "@/stores/tab-store";
import { cn, basename } from "@/lib/utils";
import { copyToClipboard } from "@/lib/clipboard";
import { toast } from "sonner";
import { openCommandPalette } from "@/hooks/use-global-keybindings";
import { useNotificationStore } from "@/stores/notification-store";
import { downloadFile } from "@/lib/file-download";
import { FileActions } from "@/components/explorer/file-actions";
import { api, projectUrl } from "@/lib/api-client";
import { projectCacheId } from "@/lib/browser-cache/cache-keys";
import { useSessionListStore, EMPTY_SESSIONS, commitOptimistic } from "@/stores/session-list-store";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useVisualViewport } from "@/hooks/use-visual-viewport";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { DockPanel } from "@/components/layout/dock-panel";
import { MobileTabSwitcherSheet } from "@/components/layout/mobile-tab-switcher-sheet";
import { getTabIcon } from "@/lib/tab-type-icons";
import { countDockTabs } from "@/components/layout/dock-tabs";
import { DOCK_PANEL_ID } from "@/stores/panel-utils";
import { tabSessionId } from "@/lib/tab-session-id";

interface MobileNavProps { onMenuPress: () => void; onProjectsPress: () => void; }

export function MobileNav({ onMenuPress, onProjectsPress }: MobileNavProps) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const assistantWaiting = useAssistantWaitingTotal(!minimalMode);
  const focusedPanelId = usePanelStore((s) => s.focusedPanelId);
  const panels = usePanelStore((s) => s.panels);
  const grid = usePanelStore((s) => s.grid);

  // Dock visibility — drives the toggle button active state and the bottom sheet.
  const dock = usePanelStore((s) => s.dock);
  const dockExpanded = usePanelStore((s) => s.dockExpanded);
  const keyboardOpen = useVisualViewport(true)?.keyboardOpen ?? false;
  const isMobile = useIsMobile();

  const currentProject = usePanelStore((s) => s.currentProject);

  // Merge tabs from all panels in grid (mobile shows single merged tab bar)
  const { tabs, tabPanelMap } = useMemo(() => {
    const panelIds = grid.flat();
    const allTabs: Tab[] = [];
    const map: Record<string, string> = {};
    for (const pid of panelIds) {
      const p = panels[pid];
      if (p) {
        for (const t of p.tabs) {
          // Skip cross-project tabs (race condition in openTab during project switch)
          if (t.projectId && currentProject && t.projectId !== currentProject) continue;
          if (minimalMode && !isMinimalTab(t.type)) continue;
          allTabs.push(t);
          map[t.id] = pid;
        }
      }
    }
    return { tabs: allTabs, tabPanelMap: map };
  }, [panels, grid, currentProject, minimalMode]);

  // Recency rank for the tab-switcher "Recent" sort: 0 = most recent. Ranked by the
  // per-tab `lastActiveAt` stamp (set on every activation) so the order is a GLOBAL
  // most-recently-active list across all split panels — not a per-panel history
  // concatenation, which pushed the truly-active tab below older tabs of an earlier
  // panel. Tabs never activated have no stamp and are left out (they sink to the
  // bottom in insertion order via the sort's MAX_SAFE_INTEGER fallback).
  const recency = useMemo(() => {
    const at = (t: Tab) => (typeof t.metadata?.lastActiveAt === "number" ? (t.metadata.lastActiveAt as number) : -1);
    const m = new Map<string, number>();
    [...tabs]
      .filter((t) => at(t) >= 0)
      .sort((a, b) => at(b) - at(a))
      .forEach((t, i) => m.set(t.id, i));
    return m;
  }, [tabs]);

  // The current-tab button mirrors the main content, which renders the focused
  // GRID panel (falling back to the first grid panel when focus is elsewhere —
  // e.g. on the dock). Reading focusedPanelId directly would pick up the dock's
  // terminal, which isn't in the merged grid `tabs`, leaving activeTab null and
  // showing "New Tab" while a grid tab is actually on screen.
  const gridPanelIds = grid.flat();
  const activeGridPanelId = gridPanelIds.includes(focusedPanelId) ? focusedPanelId : gridPanelIds[0];
  const activeTabId = (activeGridPanelId ? panels[activeGridPanelId]?.activeTabId : null) ?? null;
  const notifications = useNotificationStore((s) => s.notifications);
  const compareSelection = useCompareStore((s) => s.selection);

  const [menuTabId, setMenuTabId] = useState<string | null>(null);
  const [tabSheetOpen, setTabSheetOpen] = useState(false);
  const [renameTabId, setRenameTabId] = useState<string | null>(null);
  const [renameValue, setRenameValue] = useState("");

  // Active tab (for the current-tab button) + running-terminal indicator.
  const activeTab = tabs.find((t) => t.id === activeTabId) ?? null;
  const dockPanel = panels[DOCK_PANEL_ID];
  const dockTabCount = countDockTabs(dockPanel, currentProject);

  // Context menu actions — use the tab's actual panel (not always focused)
  const menuTab = menuTabId ? tabs.find((t) => t.id === menuTabId) : null;
  const menuTabPanelId = menuTabId ? tabPanelMap[menuTabId] ?? focusedPanelId : focusedPanelId;
  const menuTabPanelTabs = (panels[menuTabPanelId]?.tabs ?? []).filter((tab) => !minimalMode || isMinimalTab(tab.type));

  // Chat-session context for the long-press menu (Mark as unread / Set Tag)
  const menuSessionId = tabSessionId(menuTab);
  // Rename and tags go through the open project's routes, which an Assistant session is not in.
  const menuProjectSessionId = menuTab?.type === "assistant" ? undefined : menuSessionId;
  const menuNotiType = menuSessionId ? ((notifications.get(menuSessionId)?.count ?? 0) > 0) : false;
  // Editor "Compare with Selected" only when a different file in the same project is selected
  const menuFilePath = menuTab?.metadata?.filePath as string | undefined;
  const menuProjectName = menuTab?.metadata?.projectName as string | undefined;
  const menuHasDifferentSelection =
    compareSelection != null &&
    !!menuProjectName &&
    compareSelection.projectName === menuProjectName &&
    compareSelection.filePath !== menuFilePath;

  function startRename(tab: Tab) {
    setMenuTabId(null);
    setRenameTabId(tab.id);
    setRenameValue(tab.title);
  }
  async function saveRename() {
    const tab = tabs.find((t) => t.id === renameTabId);
    const sid = tab?.metadata?.sessionId as string | undefined;
    const title = renameValue.trim();
    if (!tab || !sid || !title || !currentProject) { setRenameTabId(null); return; }
    try {
      await api.patch(`${projectUrl(currentProject)}/chat/sessions/${sid}`, { title });
      usePanelStore.getState().updateTab(tab.id, { title });
    } catch { /* silent */ }
    setRenameTabId(null);
  }

  /** Close Others / to the Right / Saved / All: never a pinned tab (`bulkCloseIds`). */
  function bulkClose(tabId: string, kind: BulkClose) {
    const pid = tabPanelMap[tabId] ?? focusedPanelId;
    const pTabs = (usePanelStore.getState().panels[pid]?.tabs ?? []).filter((t) => !minimalMode || isMinimalTab(t.type));
    void closeTabsAsked(bulkCloseIds(pTabs, tabId, kind, tabHoldsUnsavedWork), pid);
    setMenuTabId(null);
  }
  function togglePin(tab: Tab) {
    usePanelStore.getState().setTabPinned(tab.id, !tab.pinned);
    setMenuTabId(null);
  }

  function selectForCompare(tab: Tab) {
    const filePath = tab.metadata?.filePath as string | undefined;
    const projectName = tab.metadata?.projectName as string | undefined;
    if (!filePath || !projectName) return;
    const unsaved = tab.metadata?.unsavedContent as string | undefined;
    useCompareStore.getState().setSelection({ filePath, projectName, dirtyContent: unsaved, label: basename(filePath) });
    setMenuTabId(null);
  }
  async function compareWithSelected(tab: Tab) {
    const filePath = tab.metadata?.filePath as string | undefined;
    const projectName = tab.metadata?.projectName as string | undefined;
    const sel = useCompareStore.getState().selection;
    if (!sel || !filePath || !projectName) return;
    const unsaved = tab.metadata?.unsavedContent as string | undefined;
    try {
      await openCompareTab(
        { path: sel.filePath, dirtyContent: sel.dirtyContent },
        { path: filePath, dirtyContent: unsaved },
        projectName,
      );
      useCompareStore.getState().clearSelection();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : "Compare failed");
    }
    setMenuTabId(null);
  }
  function markUnread(tab: Tab) {
    const sessionId = tab.metadata?.sessionId as string | undefined;
    const pn = tab.metadata?.projectName as string | undefined;
    if (sessionId && pn) useNotificationStore.getState().markUnread(sessionId, pn, tab.title);
    setMenuTabId(null);
  }

  const [fileActionState, setFileActionState] = useState<{ action: string; node: FileNode; tabId: string } | null>(null);

  function handleFileAction(tab: Tab, action: string) {
    const filePath = tab.metadata?.filePath as string | undefined;
    const projectName = tab.metadata?.projectName as string | undefined;
    switch (action) {
      case "copy-path":
        if (filePath) void copyToClipboard(filePath);
        break;
      case "copy-full-path": {
        if (filePath) {
          const project = projectName ? useProjectStore.getState().projects.find((p) => p.name === projectName) : null;
          void copyToClipboard(project ? `${project.path}/${filePath}` : filePath);
        }
        break;
      }
      case "download":
        if (filePath && projectName) downloadFile(projectName, filePath);
        break;
      case "rename":
      case "delete":
        if (filePath) {
          setFileActionState({ action, tabId: tab.id, node: { name: tab.title, path: filePath, type: "file" } });
        }
        break;
    }
    setMenuTabId(null);
  }

  const { activeProject: activeProjectForTab } = useProjectStore.getState();

  // Active project avatar for the Projects button
  const { activeProject, projects, customOrder } = useProjectStore(useShallow((s) => ({ activeProject: s.activeProject, projects: s.projects, customOrder: s.customOrder })));

  const { projectTags, loadTags } = useProjectTags(activeProject?.name);
  const assignTagToSession = useCallback(async (sessionId: string, tagId: number | null) => {
    if (!activeProject?.name) return;
    const ref = { name: activeProject.name, path: activeProject.path };
    const tag = tagId !== null ? projectTags.find((t) => t.id === tagId) : undefined;
    if (tagId !== null && !tag) { setMenuTabId(null); return; }
    // Optimistic; a refused change re-syncs the store (`commitOptimistic`).
    useSessionListStore.getState().setSessionTag(ref, sessionId, tag ? { id: tag.id, name: tag.name, color: tag.color } : null);
    setMenuTabId(null);
    const url = `${projectUrl(activeProject.name)}/chat/sessions/${sessionId}/tag`;
    await commitOptimistic(ref, () => (tagId !== null ? api.patch(url, { tagId }) : api.del(url)));
    loadTags();
  }, [activeProject, projectTags, loadTags]);

  // Session→tag map derived from the shared store — same source the desktop
  // tab bar, sidebar and welcome screen read, so no separate fetch here.
  const sessionListId = activeProject ? projectCacheId(activeProject) : null;
  const storeSessions = useSessionListStore((s) => (sessionListId ? s.byProject[sessionListId]?.sessions : undefined) ?? EMPTY_SESSIONS);
  const sessionTagMap: Record<string, { id: number; name: string; color: string }> = {};
  for (const s of storeSessions) { if (s.tag) sessionTagMap[s.id] = s.tag; }
  const ordered = resolveOrder(projects, customOrder ?? null);
  const allNames = ordered.map((p) => p.name);
  const activeIdx = ordered.findIndex((p) => p.name === activeProject?.name);
  const activeColor = activeProject
    ? resolveProjectColor(activeProject.color, activeIdx >= 0 ? activeIdx : 0)
    : "#4f86c6";

  const openNewTab = () => {
    if (!minimalMode) { openCommandPalette(); return; }
    usePanelStore.getState().openTab({
      type: "chat", title: "AI Chat", projectId: activeProject?.name ?? null,
      metadata: activeProject ? { projectName: activeProject.name } : undefined, closable: true,
    });
  };

  const ActiveTabIcon = activeTab ? getTabIcon(activeTab) : null;

  return (
    <nav className="fixed bottom-0 left-0 right-0 md:hidden bg-background border-t border-border z-40 select-none">
      <div className="flex items-center h-12">
        {/* Fixed cluster: Menu | Project | Terminal | + */}
        <div className="flex items-center shrink-0 border-r border-border">
          <button
            onClick={onMenuPress}
            aria-label={assistantWaiting ? `Open menu · ${assistantWaiting} waiting on you` : "Open menu"}
            className="relative flex items-center justify-center size-12 shrink-0 text-text-secondary"
          >
            <Menu className="size-5" />
            {/* What waits on the user in the PPM Assistant: the menu is where its tile is. */}
            {assistantWaiting > 0 && (
              <span
                className="absolute right-1.5 top-2 grid h-4 min-w-4 place-items-center rounded-full bg-surface px-1 text-[10px] font-semibold leading-none text-white shadow-[0_0_0_1.5px_var(--background)]"
                data-menu-waiting=""
              >
                <AssistantWaitingCounts />
              </span>
            )}
          </button>

          <div className="w-px self-stretch bg-border shrink-0" />

          <button
            onClick={onProjectsPress}
            className="flex items-center justify-center size-12 shrink-0 text-text-secondary"
            title="Switch project"
          >
            {activeProject ? (
              <ProjectAvatar name={activeProject.name} color={activeColor} image={activeProject.image} size={28} allNames={allNames} />
            ) : (
              <Layers className="size-5" />
            )}
          </button>

          <div className="w-px self-stretch bg-border shrink-0" />

          {!minimalMode && <>
          {/* Terminal / panel button — green dot = running dock sessions; active tint when dock open */}
          <button
            onClick={() => usePanelStore.getState().toggleDock()}
            title={dock.visible ? "Hide panel" : "Show panel"}
            aria-label={dock.visible ? "Hide panel" : "Show panel"}
            className={cn(
              "relative flex items-center justify-center size-12 shrink-0 transition-colors",
              dock.visible ? "text-primary bg-primary/10" : "text-text-secondary",
            )}
          >
            <Terminal className="size-5" />
            {dockTabCount > 0 && (
              <span
                aria-hidden
                className="absolute top-1.5 right-1.5 size-[7px] rounded-full ring-[1.5px] ring-background"
                style={{ backgroundColor: "var(--color-success)" }}
              />
            )}
          </button>

          <div className="w-px self-stretch bg-border shrink-0" />

          </>}
          {/* New tab — opens the command palette, or a chat in minimal mode */}
          <button
            onClick={openNewTab}
            title="New tab"
            aria-label="New tab"
            className="flex items-center justify-center size-12 shrink-0 text-text-secondary"
          >
            <Plus className="size-5" />
          </button>
        </div>

        {/* Current tab button (flex-1) — opens the tab switcher sheet */}
        {activeTab && ActiveTabIcon ? (
          <button
            onClick={() => setTabSheetOpen(true)}
            className="flex-1 min-w-0 flex items-center gap-2 h-12 px-3 border-t-2 border-primary bg-surface"
          >
            <ActiveTabIcon className="size-4 text-primary shrink-0" />
            <span className="flex-1 min-w-0 truncate text-left text-xs font-medium text-primary">{activeTab.title}</span>
            <span className="px-1.5 h-[18px] inline-flex items-center rounded-md border border-border bg-surface-elevated text-[10px] font-mono text-text-secondary shrink-0">
              {tabs.length}
            </span>
            <ChevronUp className="size-3.5 text-text-subtle shrink-0" />
          </button>
        ) : (
          <button
            onClick={openNewTab}
            className="flex-1 flex items-center gap-1.5 h-12 px-3 text-text-secondary text-xs"
          >
            <Plus className="size-4" /> New Tab
          </button>
        )}

        {/* Screen kept awake while a turn runs; in the bar, so it covers no panel. */}
        <WakeLockMobileBadge />
      </div>

      {/* Tab switcher sheet — replaces the old scrolling strip */}
      <MobileTabSwitcherSheet
        open={tabSheetOpen}
        onClose={() => setTabSheetOpen(false)}
        onOpenPalette={openNewTab}
        tabs={tabs}
        tabPanelMap={tabPanelMap}
        panelOrder={grid.flat()}
        activeTabId={activeTabId}
        projectColor={activeProject ? activeColor : null}
        onTabLongPress={(tabId) => setMenuTabId(tabId)}
        recency={recency}
        sessionTagMap={sessionTagMap}
      />

      {/* Long-press tab action sheet. select-none stops the long-press gesture
          from highlighting the menu text as it opens under the finger. */}
      <BottomSheet open={!!menuTab} onClose={() => setMenuTabId(null)} className="select-none">
        <div className="px-3 py-2 text-xs text-text-secondary border-b border-border truncate">
          {menuTab?.title}
        </div>
        {menuProjectSessionId && (
          <button onClick={() => startRename(menuTab!)}
            className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
            <Pencil className="size-4" /> Rename
          </button>
        )}
        {menuTab?.type === "editor" && (
          <>
            <button onClick={() => handleFileAction(menuTab, "copy-path")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <Copy className="size-4" /> Copy Path
            </button>
            <button onClick={() => handleFileAction(menuTab, "copy-full-path")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <Copy className="size-4" /> Copy Full Path
            </button>
            <button onClick={() => handleFileAction(menuTab, "download")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <Download className="size-4" /> Download
            </button>
            <button onClick={() => handleFileAction(menuTab, "rename")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <Pencil className="size-4" /> Rename
            </button>
            <button onClick={() => handleFileAction(menuTab, "delete")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-error active:bg-surface-elevated">
              <Trash2 className="size-4" /> Delete
            </button>
            <div className="h-px bg-border mx-2" />
            <button onClick={() => selectForCompare(menuTab)}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <Columns2 className="size-4" /> Select for Compare
            </button>
            {menuHasDifferentSelection && (
              <button onClick={() => compareWithSelected(menuTab)}
                className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
                <Columns2 className="size-4" /> Compare with Selected ({compareSelection!.label})
              </button>
            )}
            <div className="h-px bg-border mx-2" />
          </>
        )}
        {menuSessionId && !menuNotiType && (
          <button onClick={() => markUnread(menuTab!)}
            className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
            <Circle className="size-4 fill-primary text-primary" /> Mark as unread
          </button>
        )}
        {menuProjectSessionId && projectTags.length > 0 && (
          <>
            <div className="px-3 pt-2 pb-1 text-xs text-text-secondary flex items-center gap-2">
              <Tag className="size-3.5" /> Set Tag
            </div>
            {projectTags.map((pt) => (
              <button key={pt.id} onClick={() => assignTagToSession(menuProjectSessionId, pt.id)}
                className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
                <span className="size-2.5 rounded-full shrink-0" style={{ backgroundColor: pt.color }} />
                {pt.name}
                {sessionTagMap[menuProjectSessionId]?.id === pt.id && <Check className="size-3.5 ml-auto" />}
              </button>
            ))}
            {sessionTagMap[menuProjectSessionId] && (
              <button onClick={() => assignTagToSession(menuProjectSessionId, null)}
                className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
                Remove tag
              </button>
            )}
            <div className="h-px bg-border mx-2" />
          </>
        )}
        {menuTab && (
          <>
            <button onClick={() => togglePin(menuTab)}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              {menuTab.pinned ? <><PinOff className="size-4" /> Unpin</> : <><Pin className="size-4" /> Pin</>}
            </button>
            <div className="h-px bg-border mx-2" />
          </>
        )}
        {menuTab?.closable && (
          <button onClick={() => { void closeTabsAsked([menuTabId!]); setMenuTabId(null); }}
            className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
            <X className="size-4" /> Close
          </button>
        )}
        {menuTabId && bulkCloseIds(menuTabPanelTabs, menuTabId, "others", () => false).length > 0 && (
          <button onClick={() => bulkClose(menuTabId, "others")}
            className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
            <XSquare className="size-4" /> Close Others
          </button>
        )}
        {menuTabId && bulkCloseIds(menuTabPanelTabs, menuTabId, "right", () => false).length > 0 && (
          <button onClick={() => bulkClose(menuTabId, "right")}
            className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
            <ChevronsRight className="size-4" /> Close to the Right
          </button>
        )}
        {menuTabId && bulkCloseIds(menuTabPanelTabs, menuTabId, "all", () => false).length > 0 && (
          <>
            <button onClick={() => bulkClose(menuTabId, "saved")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <XSquare className="size-4" /> Close Saved
            </button>
            <button onClick={() => bulkClose(menuTabId, "all")}
              className="flex items-center gap-2 w-full px-3 py-2.5 text-sm text-foreground active:bg-surface-elevated">
              <XSquare className="size-4" /> Close All
            </button>
          </>
        )}
      </BottomSheet>

      {/* Rename chat session sheet */}
      <BottomSheet open={!!renameTabId} onClose={() => setRenameTabId(null)}>
        <div className="px-4 pt-1 pb-3">
          <div className="text-[13px] font-semibold text-text-primary mb-2">Rename chat</div>
          <input
            autoFocus
            value={renameValue}
            onChange={(e) => setRenameValue(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter") saveRename(); }}
            placeholder="Session title"
            className="w-full h-11 px-3 rounded-xl bg-background border border-border text-text-primary outline-none focus:border-primary"
            style={{ fontSize: 16 }} // 16px prevents iOS zoom-on-focus
          />
          <div className="flex gap-2 mt-3">
            <button onClick={() => setRenameTabId(null)}
              className="flex-1 h-11 rounded-xl border border-border text-sm text-text-secondary active:bg-surface-elevated">
              Cancel
            </button>
            <button onClick={saveRename}
              className="flex-1 h-11 rounded-xl bg-primary text-primary-foreground text-sm font-medium active:opacity-90">
              Save
            </button>
          </div>
        </div>
      </BottomSheet>

      {fileActionState && (
        <FileActions
          node={fileActionState.node}
          projectName={activeProjectForTab?.name ?? ""}
          onClose={() => setFileActionState(null)}
          onRefresh={() => {
            if (activeProjectForTab) useFileStore.getState().fetchTree(activeProjectForTab.name);
            if (fileActionState.action === "delete") {
              usePanelStore.getState().closeTab(fileActionState.tabId);
            }
          }}
        />
      )}

      {/* Mobile dock sheet — only rendered on mobile viewports.
          Desktop panel-layout.tsx gates DockPanel on isDesktop, so exactly ONE
          __dock__ slot is ever registered at a time (no double-mount). */}
      {!minimalMode && isMobile && (
        <BottomSheet
          open={dock.visible}
          onClose={() => usePanelStore.getState().setDockVisible(false)}
          // Higher z-index than the default nav z-40 so the sheet covers the tab bar
          zIndex={60}
          // Expand/collapse toggles 60% ↔ 92% (dockExpanded, session-only), measured
          // against `--sheet-vh` — what is visible — rather than `vh`, which ignores
          // the keyboard. While the keyboard is up it takes the whole visible area:
          // a fraction of an already-halved screen leaves the terminal too small to
          // read what you are typing into. No height transition, because the height
          // now tracks the keyboard and an animation would trail behind it.
          className={cn(
            "flex flex-col",
            keyboardOpen
              ? "h-[calc(var(--sheet-vh,100dvh)+var(--sheet-kb,0px))]"
              : dockExpanded
                ? "h-[calc(var(--sheet-vh,100dvh)*0.92)]"
                : "h-[calc(var(--sheet-vh,100dvh)*0.6)]",
          )}
        >
          {/* Fixed height so xterm fitAddon.fit() receives a non-zero container.
              ResizeObserver in use-terminal.ts fires when this element gains dimensions,
              triggering a refit — no extra imperative call needed.
              flex-1 (not h-full) so the drag handle's height is deducted; h-full
              resolves against the full panel box and pushed the dock's bottom row
              past the sheet, into the browser chrome / home-indicator band. */}
          <div className="flex flex-col flex-1 min-h-0 overflow-hidden">
            <DockPanel variant="mobile" />
          </div>
        </BottomSheet>
      )}
    </nav>
  );
}
