import { useEffect, useRef, useCallback, useState, memo } from "react";
import {
  Plus,
  Terminal,
  MessageSquare,
  FileDiff,
  Settings,
  FileCode,
  Database,
  ChevronLeft,
  ChevronRight,
  Puzzle,
  GitCommitHorizontal,
  Sparkles,
  Users,
  CircleX,
} from "@/lib/icons";
import { useTabStore, type TabType } from "@/stores/tab-store";
import { usePanelStore } from "@/stores/panel-store";
import { closeTabsAsked, tabHoldsUnsavedWork } from "@/stores/tab-close-confirm-store";
import { bulkCloseIds, BULK_CLOSE } from "@/lib/tab-pins";
import { DOCK_PANEL_ID, visibleTabs } from "@/stores/panel-utils";
import { PanelBottom, Grid2x2 } from "@/lib/icons";
import { useProjectStore } from "@/stores/project-store";
import { useFileStore, type FileNode } from "@/stores/file-store";
import { useCompareStore } from "@/stores/compare-store";
import { openCompareTab } from "@/lib/open-compare-tab";
import { toast } from "sonner";
import { useTabDrag } from "@/hooks/use-tab-drag";
import { useTouchTabDrag, wasTouchDragRecent } from "@/hooks/use-touch-tab-drag";
import { openCommandPalette } from "@/hooks/use-global-keybindings";
import { api, projectUrl } from "@/lib/api-client";
import { useProjectTags } from "@/components/chat/tag-filter-chips";
import { projectCacheId } from "@/lib/browser-cache/cache-keys";
import { useSessionListStore, EMPTY_SESSIONS, commitOptimistic } from "@/stores/session-list-store";
import {
  ContextMenuSub, ContextMenuSubTrigger, ContextMenuSubContent,
  ContextMenuItem, ContextMenuSeparator,
} from "@/components/ui/context-menu";
import { Tag, Check, Columns2, Circle } from "@/lib/icons";
import { basename } from "@/lib/utils";
import { useNotificationStore, notificationColor } from "@/stores/notification-store";
import { useStreamingStore } from "@/stores/streaming-store";
import { useTabOverflow, getHiddenUnreadDirection } from "@/hooks/use-tab-overflow";
import { useSettingsStore } from "@/stores/settings-store";
import { tabRowClass, tabAddButtonClass, tabAddPinnedClass } from "@/lib/tab-bar-style";
import { DraggableTab } from "./draggable-tab";
import { TabPopOutMenuItem } from "./tab-pop-out-menu-item";
import { cn } from "@/lib/utils";
import type { Tab } from "@/stores/tab-store";
import { downloadFile } from "@/lib/file-download";
import { copyToClipboard } from "@/lib/clipboard";
import { FileActions } from "@/components/explorer/file-actions";
import { getTabIcon } from "@/lib/tab-type-icons";
import { tabSessionId } from "@/lib/tab-session-id";
import {
  ContextMenu as BarContextMenu,
  ContextMenuContent as BarContextMenuContent,
  ContextMenuItem as BarContextMenuItem,
  ContextMenuTrigger as BarContextMenuTrigger,
  ContextMenuSeparator as BarContextMenuSeparator,
} from "@/components/ui/context-menu";

interface TabBarProps {
  panelId?: string;
}

export const TabBar = memo(function TabBar({ panelId }: TabBarProps) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const activeProject = useProjectStore((s) => s.activeProject);
  const tabRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const scrollRef = useRef<HTMLDivElement>(null);
  const prevTabCount = useRef(0);

  // Read tabs from panel-store if panelId given, else from tab-store (focused)
  const panel = usePanelStore((s) => panelId ? s.panels[panelId] : s.panels[s.focusedPanelId]);
  const projectName = activeProject?.name ?? null;
  // Filter out cross-project tabs (race condition in openTab during project switch)
  const tabs = visibleTabs(panel?.tabs ?? [], projectName, minimalMode);
  const activeTabId = tabs.some((tab) => tab.id === panel?.activeTabId) ? panel!.activeTabId : tabs[0]?.id ?? null;
  const effectivePanelId = panel?.id ?? usePanelStore.getState().focusedPanelId;

  const { dropIndex, handleDragStart, handleDragOver, handleDragOverBar, handleDrop, handleDragEnd } =
    useTabDrag(effectivePanelId);
  const { handleTouchStart, handleTouchMove, handleTouchEnd, handleTouchCancel } =
    useTouchTabDrag(effectivePanelId);

  const { projectTags, loadTags } = useProjectTags(activeProject?.name);
  // Session→tag map is derived straight from the shared store — the same
  // sessions the sidebar and welcome screen already synced, so opening chat
  // tabs no longer costs the tab bar its own `/chat/sessions` request.
  const sessionListId = activeProject ? projectCacheId(activeProject) : null;
  const storeSessions = useSessionListStore((s) => (sessionListId ? s.byProject[sessionListId]?.sessions : undefined) ?? EMPTY_SESSIONS);
  const sessionTagMap: Record<string, { id: number; name: string; color: string }> = {};
  for (const s of storeSessions) { if (s.tag) sessionTagMap[s.id] = s.tag; }

  const assignTagToSession = useCallback(async (sessionId: string, tagId: number | null) => {
    if (!activeProject?.name) return;
    const ref = { name: activeProject.name, path: activeProject.path };
    const tag = tagId !== null ? projectTags.find((t) => t.id === tagId) : undefined;
    if (tagId !== null && !tag) return;
    // Optimistic; a refused change re-syncs the store (`commitOptimistic`).
    useSessionListStore.getState().setSessionTag(ref, sessionId, tag ? { id: tag.id, name: tag.name, color: tag.color } : null);
    const url = `${projectUrl(activeProject.name)}/chat/sessions/${sessionId}/tag`;
    await commitOptimistic(ref, () => (tagId !== null ? api.patch(url, { tagId }) : api.del(url)));
    loadTags();
  }, [activeProject, projectTags, loadTags]);

  const notifications = useNotificationStore((s) => s.notifications);
  const streamingSessions = useStreamingStore((s) => s.sessions);
  const tabWrap = useSettingsStore((s) => s.tabWrap);
  const toggleTabWrap = useSettingsStore((s) => s.toggleTabWrap);
  const editorTabStyle = useSettingsStore((s) => s.editorTabStyle);

  const { canScrollLeft, canScrollRight, scrollLeft: doScrollLeft, scrollRight: doScrollRight } =
    useTabOverflow(scrollRef);

  // Hidden unread direction — recomputed when notifications or scroll changes
  const hiddenUnread = getHiddenUnreadDirection(scrollRef.current, tabRefs.current as Map<string, HTMLElement>, tabs, notifications);

  // Auto-scroll to new tab
  useEffect(() => {
    if (tabs.length > prevTabCount.current && activeTabId) {
      const el = tabRefs.current.get(activeTabId);
      if (el) el.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "nearest" });
    }
    prevTabCount.current = tabs.length;
  }, [tabs.length, activeTabId]);

  /** Rename a chat session tab — calls PATCH API + updates tab store */
  const handleRenameTab = useCallback((tab: Tab, newTitle: string) => {
    useTabStore.getState().updateTab(tab.id, { title: newTitle });
    const pName = tab.metadata?.projectName as string | undefined;
    const sId = tab.metadata?.sessionId as string | undefined;
    if (pName && sId) {
      api.patch(`${projectUrl(pName)}/chat/sessions/${sId}`, { title: newTitle }).catch(() => {});
    }
  }, []);

  // Compare selection — re-renders menu when selection changes
  const compareSelection = useCompareStore((s) => s.selection);

  // File action dialog state for tab context menu (rename/delete)
  const [fileActionState, setFileActionState] = useState<{ action: string; node: FileNode; tabId: string } | null>(null);

  /**
   * Build "Select for Compare" + "Compare with Selected" menu items for a tab.
   * Returns null for non-file tabs so menu stays clean.
   */
  function compareMenuItems(tab: Tab): React.ReactNode {
    if (tab.type !== "editor") return null;
    const filePath = tab.metadata?.filePath as string | undefined;
    const projectName = tab.metadata?.projectName as string | undefined;
    if (!filePath || !projectName) return null;

    // Only show "Compare with Selected" when same project (cross-project
    // selection is auto-cleared on project switch, but guard covers the
    // brief window before the subscription fires).
    const hasDifferentSelection =
      compareSelection != null &&
      compareSelection.projectName === projectName &&
      compareSelection.filePath !== filePath;

    return (
      <>
        <ContextMenuItem
          onClick={() => {
            const unsaved = tab.metadata?.unsavedContent as string | undefined;
            useCompareStore.getState().setSelection({
              filePath,
              projectName,
              dirtyContent: unsaved,
              label: basename(filePath),
            });
          }}
        >
          <Columns2 className="size-3.5 mr-2" />
          Select for Compare
        </ContextMenuItem>
        {hasDifferentSelection && (
          <ContextMenuItem
            onClick={async () => {
              const sel = useCompareStore.getState().selection;
              if (!sel) return;
              const unsaved = tab.metadata?.unsavedContent as string | undefined;
              try {
                await openCompareTab(
                  { path: sel.filePath, dirtyContent: sel.dirtyContent },
                  { path: filePath, dirtyContent: unsaved },
                  projectName,
                );
                useCompareStore.getState().clearSelection();
              } catch (err) {
                const msg = err instanceof Error ? err.message : "Compare failed";
                toast.error(msg);
              }
            }}
          >
            <Columns2 className="size-3.5 mr-2" />
            Compare with Selected ({compareSelection!.label})
          </ContextMenuItem>
        )}
        <ContextMenuSeparator />
      </>
    );
  }

  /**
   * Terminal-only "Move to Dock" / "Move to Editor" item.
   * Reparents the same live session — the only way to keep a terminal running
   * outside its current slot, since closing the tab ends it.
   */
  function dockMoveMenuItems(tab: Tab): React.ReactNode {
    if (tab.type !== "terminal") return null;
    const inDock = effectivePanelId === DOCK_PANEL_ID;
    return (
      <>
        <ContextMenuItem onClick={() => handleTabContextAction(tab, inDock ? "move-to-editor" : "move-to-dock")}>
          {inDock
            ? <><Grid2x2 className="size-3.5 mr-2" />Move to Editor</>
            : <><PanelBottom className="size-3.5 mr-2" />Move to Dock</>}
        </ContextMenuItem>
        <ContextMenuSeparator />
      </>
    );
  }

  /** Handle context menu actions on a tab */
  const handleTabContextAction = useCallback((tab: Tab, action: string) => {
    const panelState = usePanelStore.getState();
    const pTabs = visibleTabs(panelState.panels[effectivePanelId]?.tabs ?? [], projectName, minimalMode);

    switch (action) {
      case "close":
        void closeTabsAsked([tab.id], effectivePanelId);
        break;
      case "move-to-dock":
        // Park the terminal in the dock (same live session — reparented, no restart).
        panelState.redockTab(tab.id, effectivePanelId);
        break;
      case "move-to-editor": {
        // Send a dock terminal back to a grid panel: prefer the focused grid
        // panel, else the first panel in the grid (dock is never in the grid).
        const target = panelState.focusedPanelId !== DOCK_PANEL_ID
          ? panelState.focusedPanelId
          : panelState.grid.flat()[0];
        if (target) panelState.moveTab(tab.id, DOCK_PANEL_ID, target);
        break;
      }
      case "pin":
      case "unpin":
        panelState.setTabPinned(tab.id, action === "pin");
        break;
      case "close-others":
      case "close-right":
      case "close-saved":
      case "close-all":
        void closeTabsAsked(bulkCloseIds(pTabs, tab.id, BULK_CLOSE[action]!, tabHoldsUnsavedWork), effectivePanelId);
        break;
      case "copy-path": {
        const filePath = tab.metadata?.filePath as string | undefined;
        if (filePath) void copyToClipboard(filePath);
        break;
      }
      case "copy-full-path": {
        const filePath = tab.metadata?.filePath as string | undefined;
        const projectName = tab.metadata?.projectName as string | undefined;
        if (filePath) {
          const project = projectName ? useProjectStore.getState().projects.find((p) => p.name === projectName) : null;
          void copyToClipboard(project ? `${project.path}/${filePath}` : filePath);
        }
        break;
      }
      case "download": {
        const filePath = tab.metadata?.filePath as string | undefined;
        const projectName = tab.metadata?.projectName as string | undefined;
        if (filePath && projectName) downloadFile(projectName, filePath);
        break;
      }
      case "rename":
      case "delete": {
        const filePath = tab.metadata?.filePath as string | undefined;
        if (filePath) {
          setFileActionState({
            action,
            tabId: tab.id,
            node: { name: tab.title, path: filePath, type: "file" },
          });
        }
        break;
      }
    }
  }, [effectivePanelId, projectName, minimalMode]);

  /** Double-click on empty bar area → open command palette */
  function handleBarDoubleClick(e: React.MouseEvent) {
    // Only trigger if clicking directly on the bar or scroll container (not on a tab)
    const target = e.target as HTMLElement;
    if (target.closest("[data-tab-item]")) return;
    if (minimalMode) openChat();
    else openCommandPalette();
  }

  function openChat() {
    usePanelStore.getState().openTab({ type: "chat", title: "AI Chat", projectId: activeProject?.name ?? null, closable: true, metadata: activeProject ? { projectName: activeProject.name } : undefined }, effectivePanelId);
  }

  /** + button — opens a terminal when in the dock, command palette otherwise */
  const addButton = (
    <button
      onClick={() => {
        if (minimalMode) {
          openChat();
        } else if (effectivePanelId === DOCK_PANEL_ID) {
          // Dock-specific: open a new terminal directly in the dock
          const project = useProjectStore.getState().activeProject;
          usePanelStore.getState().openInDock({
            type: "terminal",
            title: "Terminal",
            projectId: project?.name ?? null,
            closable: true,
            metadata: project ? { projectName: project.name } : undefined,
          });
        } else {
          usePanelStore.getState().setFocusedPanel(effectivePanelId, false);
          openCommandPalette();
        }
      }}
      title={minimalMode ? "New chat" : effectivePanelId === DOCK_PANEL_ID ? "New terminal in dock" : "Open command palette (Shift+Shift)"}
      className={tabWrap ? tabAddPinnedClass(editorTabStyle) : tabAddButtonClass(editorTabStyle)}
    >
      <Plus className="size-4" />
    </button>
  );

  return (
    <>
    <BarContextMenu>
      <BarContextMenuTrigger asChild>
    <div
      className={cn(
        "hidden md:flex items-center border-b border-border relative shrink-0",
        tabWrap ? "min-h-[41px] flex-wrap" : "h-[41px]",
      )}
      onDragOver={handleDragOverBar}
      onDrop={handleDrop}
      onDoubleClick={handleBarDoubleClick}
    >
      {/* Left scroll arrow (hidden in wrap mode) */}
      {!tabWrap && canScrollLeft && (
        <button
          onClick={doScrollLeft}
          className="absolute left-0 z-10 flex items-center justify-center size-8 bg-gradient-to-r from-background via-background to-transparent"
        >
          <span className="relative">
            <ChevronLeft className="size-4 text-text-secondary" />
            {hiddenUnread.left && (
              <span className={cn("absolute -top-1 -right-0.5 size-2 rounded-full", notificationColor(hiddenUnread.left))} />
            )}
          </span>
        </button>
      )}

      {/* Scrollable tabs + sticky + button */}
      <div
        ref={scrollRef}
        className={cn(
          "flex-1 min-w-0 scrollbar-none",
          tabWrap ? "overflow-y-auto overflow-x-hidden" : "overflow-x-auto overflow-y-hidden",
        )}
      >
        <div className={tabRowClass(editorTabStyle, tabWrap)}>
          {tabs.map((tab, i) => {
            const sessionId = tabSessionId(tab);
            const entry = sessionId ? notifications.get(sessionId) : undefined;
            const notiType = entry && entry.count > 0 ? entry.type : null;
            const notiManual = !!entry?.manual;
            const isTabStreaming = sessionId ? streamingSessions.has(sessionId) : false;
            return (
            <DraggableTab
              key={tab.id}
              tab={tab}
              isActive={tab.id === activeTabId}
              icon={getTabIcon(tab)}
              showDropBefore={dropIndex === i}
              notificationType={notiType}
              notificationManual={notiManual}
              isStreaming={isTabStreaming}
              onSelect={() => {
                if (wasTouchDragRecent()) return;
                usePanelStore.getState().setActiveTab(tab.id, effectivePanelId);
                if (sessionId) useNotificationStore.getState().clearForSession(sessionId);
              }}
              onClose={() => void closeTabsAsked([tab.id], effectivePanelId)}
              onDragStart={(e) => handleDragStart(e, tab.id)}
              onDragOver={(e) => handleDragOver(e, tab.id, i)}
              onDragEnd={handleDragEnd}
              onTouchStart={(e) => handleTouchStart(e, tab.id, tab.title)}
              onTouchMove={handleTouchMove}
              onTouchEnd={handleTouchEnd}
              onTouchCancel={handleTouchCancel}
              tabRef={(el) => {
                if (el) tabRefs.current.set(tab.id, el);
                else tabRefs.current.delete(tab.id);
              }}
              onRename={tab.type === "chat" ? (title) => handleRenameTab(tab, title) : undefined}
              onContextAction={(action) => handleTabContextAction(tab, action)}
              tagColor={sessionId ? sessionTagMap[sessionId]?.color : undefined}
              extraMenuContent={
                <>
                  <TabPopOutMenuItem tab={tab} panelId={effectivePanelId} />
                  {dockMoveMenuItems(tab)}
                  {compareMenuItems(tab)}
                  {sessionId && !notiType && (
                    <>
                      <ContextMenuItem onClick={() => {
                        const pn = tab.metadata?.projectName as string | undefined;
                        if (pn) useNotificationStore.getState().markUnread(sessionId, pn, tab.title);
                      }}>
                        <Circle className="size-3.5 mr-2 fill-primary text-primary" />
                        Mark as unread
                      </ContextMenuItem>
                      <ContextMenuSeparator />
                    </>
                  )}
                  {/* Tags are the open project's; an Assistant session is in none. */}
                  {sessionId && tab.type !== "assistant" && projectTags.length > 0 && (
                    <>
                      <ContextMenuSub>
                        <ContextMenuSubTrigger>
                          <Tag className="size-3.5 mr-2" />
                          Set Tag
                        </ContextMenuSubTrigger>
                        <ContextMenuSubContent>
                          {projectTags.map((pt) => (
                            <ContextMenuItem key={pt.id} onClick={() => assignTagToSession(sessionId, pt.id)}>
                              <span className="size-2.5 rounded-full mr-2 shrink-0" style={{ backgroundColor: pt.color }} />
                              {pt.name}
                              {sessionTagMap[sessionId]?.id === pt.id && <Check className="size-3 ml-auto" />}
                            </ContextMenuItem>
                          ))}
                          {sessionTagMap[sessionId] && (
                            <>
                              <ContextMenuSeparator />
                              <ContextMenuItem onClick={() => assignTagToSession(sessionId, null)}>
                                Remove tag
                              </ContextMenuItem>
                            </>
                          )}
                        </ContextMenuSubContent>
                      </ContextMenuSub>
                      <ContextMenuSeparator />
                    </>
                  )}
                </>
              }
            />
            );
          })}
          {/* Show drop indicator at the end */}
          {dropIndex !== null && dropIndex >= tabs.length && (
            <div className="w-0.5 h-6 bg-primary rounded-full" />
          )}

          {!tabWrap && addButton}
        </div>
      </div>

      {/* Wrap mode: the + sits beside the scroll area, pinned to the first row, so a tall tab area can never scroll it out of sight */}
      {tabWrap && addButton}

      {/* Right scroll arrow (hidden in wrap mode) */}
      {!tabWrap && canScrollRight && (
        <button
          onClick={doScrollRight}
          className="absolute right-10 z-10 flex items-center justify-center size-8 bg-gradient-to-l from-background via-background to-transparent"
        >
          <span className="relative">
            <ChevronRight className="size-4 text-text-secondary" />
            {hiddenUnread.right && (
              <span className={cn("absolute -top-1 -left-0.5 size-2 rounded-full", notificationColor(hiddenUnread.right))} />
            )}
          </span>
        </button>
      )}
    </div>
      </BarContextMenuTrigger>
      <BarContextMenuContent>
        <BarContextMenuItem onClick={toggleTabWrap}>
          {tabWrap ? "Scroll Tabs" : "Wrap Tabs"}
        </BarContextMenuItem>
        <BarContextMenuSeparator />
        {!minimalMode && <BarContextMenuItem onClick={() => openCommandPalette()}>
          Open Command Palette
        </BarContextMenuItem>}
      </BarContextMenuContent>
    </BarContextMenu>

    {fileActionState && (
      <FileActions
        node={fileActionState.node}
        projectName={activeProject?.name ?? ""}
        onClose={() => setFileActionState(null)}
        onRefresh={() => {
          if (activeProject) useFileStore.getState().fetchTree(activeProject.name);
          // Close tab after file deletion (onRefresh only called on success)
          if (fileActionState.action === "delete") {
            usePanelStore.getState().closeTab(fileActionState.tabId, effectivePanelId);
          }
        }}
      />
    )}
    </>
  );
});
