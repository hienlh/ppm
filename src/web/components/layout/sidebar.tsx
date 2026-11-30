import { isMinimalSidebarTab } from "@/lib/sidebar-tabs/tab-registry";
import { useCallback, useRef, memo, lazy, Suspense } from "react";
import { PanelLeftOpen } from "@/lib/icons";
import { useShallow } from "zustand/react/shallow";
import { useProjectStore } from "@/stores/project-store";
import { useSettingsStore, type SidebarActiveTab } from "@/stores/settings-store";
import { FileTree } from "@/components/explorer/file-tree";
import { GitStatusPanel } from "@/components/git/git-status-panel";
import { DatabaseSidebar } from "@/components/database/database-sidebar";
import { SearchPanel } from "@/components/explorer/search-panel";
import { ExtensionTreeView } from "@/components/extensions/extension-tree-view";
import { JiraPanel } from "@/components/jira/jira-panel";
import { AiResourcesPanel } from "@/components/ai-resources/ai-resources-panel";
import { PortForwardingPanel } from "@/components/tunnels/port-forwarding-panel";
import { SessionHistoryList } from "@/components/chat/session-history-list";
import { GroupList } from "@/components/group-chat/group-list";
import { useGitChangesPoller } from "@/stores/git-status-store";
import { ProjectSwitcher } from "./project-switcher";
import { NavSectionRail } from "./nav-section-rail";

// Lazy so the design UI stays out of the entry bundle until the section is opened.
const DesignsSidebarPanel = lazy(() =>
  import("@/components/design/designs-sidebar-panel").then((m) => ({ default: m.DesignsSidebarPanel })));
// Lazy for the same reason: the task list loads with the section.
const TasksSidebarPanel = lazy(() =>
  import("@/components/ppm-tasks/tasks-sidebar-panel").then((m) => ({ default: m.TasksSidebarPanel })));
const JournalSidebarPanel = lazy(() =>
  import("@/components/journal/journal-sidebar-panel").then((m) => ({ default: m.JournalSidebarPanel })));
const SpecsSidebarPanel = lazy(() =>
  import("@/components/spec/specs-sidebar-panel").then((m) => ({ default: m.SpecsSidebarPanel })));

function ResizeHandle({ onResize }: { onResize: (width: number) => void }) {
  const dragging = useRef(false);

  const handlePointerDown = useCallback((e: React.PointerEvent) => {
    e.preventDefault();
    dragging.current = true;
    const target = e.currentTarget as HTMLElement;
    target.setPointerCapture(e.pointerId);
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
  }, []);

  const handlePointerMove = useCallback((e: React.PointerEvent) => {
    if (!dragging.current) return;
    // Unified rail starts at the viewport's left edge; width is the full aside.
    onResize(e.clientX);
  }, [onResize]);

  const handlePointerUp = useCallback((e: React.PointerEvent) => {
    dragging.current = false;
    const target = e.currentTarget as HTMLElement;
    target.releasePointerCapture(e.pointerId);
    document.body.style.cursor = "";
    document.body.style.userSelect = "";
  }, []);

  return (
    <div
      className="absolute right-0 top-0 bottom-0 w-1 cursor-col-resize hover:bg-primary/30 active:bg-primary/50 transition-colors z-10"
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
    />
  );
}

function Wordmark({ onToggle }: { onToggle: () => void }) {
  return (
    <button
      onClick={onToggle}
      title="Toggle sidebar (⌘B)"
      className="w-[52px] shrink-0 flex items-center justify-center border-r border-border hover:bg-surface-elevated transition-colors"
    >
      <span className="text-sm font-extrabold text-primary leading-none tracking-tight">PPM</span>
    </button>
  );
}

export const Sidebar = memo(function Sidebar() {
  const { activeProject } = useProjectStore(useShallow((s) => ({ activeProject: s.activeProject })));
  const sidebarCollapsed = useSettingsStore((s) => s.sidebarCollapsed);
  const sidebarWidth = useSettingsStore((s) => s.sidebarWidth);
  const toggleSidebar = useSettingsStore((s) => s.toggleSidebar);
  const setSidebarWidth = useSettingsStore((s) => s.setSidebarWidth);
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const sidebarActiveTab = useSettingsStore((s) => s.minimalMode && !isMinimalSidebarTab(s.sidebarActiveTab) ? "history" : s.sidebarActiveTab);
  useGitChangesPoller(minimalMode ? undefined : activeProject?.name, minimalMode || sidebarActiveTab === "git");

  if (sidebarCollapsed) {
    return (
      <aside className="hidden md:flex flex-col w-[52px] min-w-[52px] bg-rail border-r border-border">
        <button
          onClick={toggleSidebar}
          title="Expand sidebar (⌘B)"
          className="flex flex-col items-center justify-center gap-px h-[41px] border-b border-border text-primary hover:bg-surface-elevated transition-colors"
        >
          <PanelLeftOpen className="size-4 text-text-secondary" />
        </button>
        <NavSectionRail className="flex-1 min-h-0" />
      </aside>
    );
  }

  return (
    <aside
      className="hidden md:flex flex-col bg-panel border-r border-border overflow-hidden relative"
      style={{ width: sidebarWidth, minWidth: 200, maxWidth: 600 }}
    >
      {/* Top bar: wordmark + project switcher */}
      <div className="flex h-[41px] border-b border-border shrink-0">
        <Wordmark onToggle={toggleSidebar} />
        <div className="flex-1 min-w-0 flex items-center px-1.5">
          <ProjectSwitcher />
        </div>
      </div>

      {/* Row: section rail + section panel */}
      <div className="flex-1 min-h-0 flex">
        <NavSectionRail />

        <div className="flex-1 min-w-0 flex flex-col">
          {/* Panel content */}
          <div className="flex-1 overflow-y-auto min-h-0" data-onboarding={sidebarActiveTab === "explorer" ? "explorer" : undefined}>
            {sidebarActiveTab === "explorer" && (
              activeProject ? (
                <FileTree />
              ) : (
                <div className="flex items-center justify-center h-24 p-4">
                  <p className="text-xs text-text-subtle text-center">Select a project to browse files</p>
                </div>
              )
            )}
            {sidebarActiveTab === "git" && (
              <GitStatusPanel metadata={{ projectName: activeProject?.name }} />
            )}
            {sidebarActiveTab === "search" && <SearchPanel />}
            {sidebarActiveTab === "history" && (
              activeProject ? (
                <SessionHistoryList variant="sidebar" projectName={activeProject.name} />
              ) : (
                <div className="flex items-center justify-center h-24 p-4">
                  <p className="text-xs text-text-subtle text-center">Select a project to view chat history</p>
                </div>
              )
            )}
            {sidebarActiveTab === "teams" && <GroupList />}
            {sidebarActiveTab === "designs" && (
              <Suspense fallback={null}><DesignsSidebarPanel /></Suspense>
            )}
            {sidebarActiveTab === "tasks" && (
              <Suspense fallback={null}><TasksSidebarPanel /></Suspense>
            )}
            {sidebarActiveTab === "journal" && (
              <Suspense fallback={null}><JournalSidebarPanel /></Suspense>
            )}
            {sidebarActiveTab === "specs" && (
              <Suspense fallback={null}><SpecsSidebarPanel /></Suspense>
            )}
            {sidebarActiveTab === "database" && <DatabaseSidebar />}
            {sidebarActiveTab === "tunnels" && <PortForwardingPanel />}
            {sidebarActiveTab === "jira" && <JiraPanel />}
            {sidebarActiveTab === "ai-resources" && <AiResourcesPanel />}
            {typeof sidebarActiveTab === "string" && sidebarActiveTab.startsWith("ext:") && (
              <ExtensionTreeView viewId={sidebarActiveTab.slice(4)} className="h-full" />
            )}
          </div>
        </div>
      </div>

      {/* Resize handle */}
      <ResizeHandle onResize={setSidebarWidth} />
    </aside>
  );
});
