import { isMinimalTab } from "@/lib/minimal-mode";
/**
 * TabPool — persistent tab rendering with DOM reparenting.
 *
 * All tab components are mounted ONCE and never unmounted when moved between panels or
 * split. Each tab gets a wrapper element that is created once and portalled into; a
 * layout effect physically moves that wrapper into the correct panel slot via appendChild
 * (which moves, not clones). Component instances, hooks, and all internal state (xterm
 * buffer, Monaco editor, chat scroll) survive.
 *
 * A portal is safe here precisely because the container element is stable: the objection
 * to portals is that *changing* a portal's container remounts its children, and nothing
 * ever swaps a wrapper. In exchange React binds its listeners to the wrapper itself, so
 * they travel with the node — including into another document.
 */
import { useState, useEffect, useSyncExternalStore } from "react";
import { useSettingsStore } from "@/stores/settings-store";
import { usePanelStore } from "@/stores/panel-store";
import { useMountedTabsStore } from "@/stores/mounted-tabs-store";
import type { TabType } from "@/stores/tab-store";
import { collectTabEntries, filterMountableEntries } from "./tab-pool-collect";
import { slotRegistry } from "./tab-pool-registry";
import { ReparentingTab } from "./reparenting-tab";
import { useWindowPanelReconcile } from "./use-window-panel-reconcile";
import { lazyWithPreload, type PreloadableComponent } from "@/lib/lazy-with-preload";

export { registerPanelSlot } from "./tab-pool-registry";

// ---------------------------------------------------------------------------
// Lazy tab components (single source of truth for all tab types)
// ---------------------------------------------------------------------------
export const TAB_COMPONENTS: Record<TabType, PreloadableComponent<{ metadata?: Record<string, unknown>; tabId?: string }>> = {
  waiting: lazyWithPreload(() => import("@/components/assistant/waiting/waiting-window").then((m) => ({ default: m.WaitingWindow }))),
  terminal: lazyWithPreload(() => import("@/components/terminal/terminal-tab").then((m) => ({ default: m.TerminalTab }))),
  chat: lazyWithPreload(() => import("@/components/chat/chat-tab").then((m) => ({ default: m.ChatTab }))),
  editor: lazyWithPreload(() => import("@/components/editor/code-editor").then((m) => ({ default: m.CodeEditor }))),
  database: lazyWithPreload(() => import("@/components/database/table/table-tab").then((m) => ({ default: m.TableTab }))),
  "db-structure": lazyWithPreload(() => import("@/components/database/structure/structure-tab").then((m) => ({ default: m.StructureTab }))),
  "db-sql": lazyWithPreload(() => import("@/components/database/sql-object/sql-object-tab").then((m) => ({ default: m.SqlObjectTab }))),
  "db-query": lazyWithPreload(() => import("@/components/database/query/query-tab").then((m) => ({ default: m.QueryTab }))),
  "db-impexp": lazyWithPreload(() => import("@/components/database/impexp/impexp-tab").then((m) => ({ default: m.ImpExpTab }))),
  "db-connection": lazyWithPreload(() => import("@/components/database/connection-form/connection-form-tab").then((m) => ({ default: m.ConnectionFormTab }))),
  sqlite: lazyWithPreload(() => import("@/components/sqlite/sqlite-viewer").then((m) => ({ default: m.SqliteViewer }))),
  "git-diff": lazyWithPreload(() => import("@/components/editor/diff-viewer").then((m) => ({ default: m.DiffViewer }))),
  "branch-review": lazyWithPreload(() => import("@/components/branch-review/branch-review-tab").then((m) => ({ default: m.BranchReviewTab }))),
  "session-review": lazyWithPreload(() => import("@/components/session-review/session-review-tab").then((m) => ({ default: m.SessionReviewTab }))),
  "git-review": lazyWithPreload(() => import("@/components/git-review/git-review-tab").then((m) => ({ default: m.GitReviewTab }))),
  settings: lazyWithPreload(() => import("@/components/settings/settings-tab").then((m) => ({ default: m.SettingsTab }))),
  extension: lazyWithPreload(() => import("@/components/extensions/extension-webview").then((m) => ({ default: m.ExtensionWebview }))),
  "extension-webview": lazyWithPreload(() => import("@/components/extensions/extension-webview").then((m) => ({ default: m.ExtensionWebview }))),
  "conflict-editor": lazyWithPreload(() => import("@/components/editor/conflict-editor").then((m) => ({ default: m.ConflictEditor }))),
  android: lazyWithPreload(() => import("@/components/android/android-tab").then((m) => ({ default: m.AndroidTab }))),
  "system-monitor": lazyWithPreload(() => import("@/components/system/system-monitor-tab").then((m) => ({ default: m.SystemMonitorTab }))),
  "git-log": lazyWithPreload(() => import("@/components/git/git-log-panel").then((m) => ({ default: m.GitLogPanel }))),
  "ai-resource": lazyWithPreload(() => import("@/components/ai-resources/ai-resource-editor").then((m) => ({ default: m.AiResourceEditor }))),
  group: lazyWithPreload(() => import("@/components/group-chat/group-chat-tab").then((m) => ({ default: m.GroupChatTab }))),
  problems: lazyWithPreload(() => import("@/components/problems/problems-panel").then((m) => ({ default: m.ProblemsPanel }))),
  design: lazyWithPreload(() => import("@/components/design/design-tab").then((m) => ({ default: m.DesignTab }))),
  "web-browser": lazyWithPreload(() => import("@/components/web-browser/web-browser-tab").then((m) => ({ default: m.WebBrowserTab }))),
  "web-preview": lazyWithPreload(() => import("@/components/web-preview/web-preview-tab").then((m) => ({ default: m.WebPreviewTab }))),
  logs: lazyWithPreload(() => import("@/components/logs/logs-tab").then((m) => ({ default: m.LogsTab }))),
  schedules: lazyWithPreload(() => import("@/components/schedules/schedules-tab").then((m) => ({ default: m.SchedulesTab }))),
  "org-chart": lazyWithPreload(() => import("@/components/org-chart/org-chart-tab").then((m) => ({ default: m.OrgChartTab }))),
  assistant: lazyWithPreload(() => import("@/components/assistant/assistant-tab").then((m) => ({ default: m.AssistantTab }))),
  task: lazyWithPreload(() => import("@/components/ppm-tasks/task-tab").then((m) => ({ default: m.TaskTab }))),
  "org-rules": lazyWithPreload(() => import("@/components/org-rules/org-rules-tab").then((m) => ({ default: m.OrgRulesTab }))),
  journal: lazyWithPreload(() => import("@/components/journal/journal-tab").then((m) => ({ default: m.JournalTab }))),
  "card-file": lazyWithPreload(() => import("@/components/card-file/card-file-tab").then((m) => ({ default: m.CardFileTab }))),
};

/** The tabs opened most, loaded first by `preloadWhenIdle`. */
const PRELOAD_FIRST: TabType[] = ["editor", "terminal", "chat", "git-diff", "settings"];

/** Every kind of tab's `preload`, the ones opened most first. */
export function tabPreloads(): Array<() => Promise<void>> {
  const rest = (Object.keys(TAB_COMPONENTS) as TabType[]).filter((type) => !PRELOAD_FIRST.includes(type));
  return [...PRELOAD_FIRST, ...rest].map((type) => TAB_COMPONENTS[type].preload);
}

const HIDDEN_CONTAINER_STYLE: React.CSSProperties = {
  position: "fixed",
  top: 0,
  left: 0,
  width: 0,
  height: 0,
  overflow: "hidden",
  pointerEvents: "none",
  visibility: "hidden",
};

// ---------------------------------------------------------------------------
// TabPool — renders all tabs into wrappers parked off-screen, reparents into slots
// ---------------------------------------------------------------------------
export function TabPool() {
  // State, not a ref: a tab's wrapper must be appended to a real element on its very
  // first layout effect, and a parent ref is still null while its children's effects run.
  const [hiddenContainer, setHiddenContainer] = useState<HTMLDivElement | null>(null);

  // Re-render when slots change (panel mount/unmount)
  useSyncExternalStore(
    (cb) => slotRegistry.subscribe(cb),
    () => slotRegistry.getVersion(),
  );

  const panels = usePanelStore((s) => s.panels);
  const grid = usePanelStore((s) => s.grid);
  const currentProject = usePanelStore((s) => s.currentProject);
  const projectGrids = usePanelStore((s) => s.projectGrids);

  // Detached tabs and their floating windows are persisted separately, so a reload can
  // restore one without the other; this repairs the mismatch once per project load.
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  useWindowPanelReconcile();

  // Collect tabs from ALL mounted projects (not just active) to preserve
  // tab state across project switches (keep-alive). Each project's
  // PanelLayout stays mounted (CSS hidden), so slots remain registered.
  // Logic lives in tab-pool-collect.ts (pure helper) so it is unit-testable
  // without a DOM; it also applies the stable tabId sort that prevents React
  // insertBefore() reorders from yanking reparented DOM nodes back here.
  const allEntries = collectTabEntries(panels, grid, projectGrids, currentProject)
    .filter((entry) => !minimalMode || isMinimalTab(entry.type));

  // Lazy mount: a saved workspace can hold dozens of tabs, and mounting them
  // all on boot runs every tab's data-fetch effects at once (measured: 515
  // requests / 36.7 MB for 18 chat tabs), starving the tab the user is
  // actually waiting on. Mount only what is visible NOW plus anything already
  // mounted earlier this session, so keep-alive still holds for opened tabs.
  // `isActive` is per-panel, so every panel of a split contributes its own tab.
  const mounted = useMountedTabsStore((s) => s.mounted);
  const tabEntries = filterMountableEntries(allEntries, mounted);

  // Record visible tabs so they stay mounted after the user switches away.
  // Filtering on `isActive` above means this never delays a tab's first paint —
  // it only makes the decision sticky. Keyed on the id list so it is a no-op
  // on unrelated re-renders.
  const visibleIds = allEntries.filter((e) => e.isActive).map((e) => e.tabId);
  // JSON, not join("|") — editor tab ids embed file paths and "|" is a legal
  // filename character, so a delimiter join is ambiguous.
  const visibleKey = JSON.stringify(visibleIds);
  useEffect(() => {
    const { mount } = useMountedTabsStore.getState();
    for (const id of visibleIds) mount(id);
    // visibleIds is derived from visibleKey; depending on the string keeps the
    // effect stable across re-renders that don't change the visible set.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [visibleKey]);

  return (
    // Off-screen parking spot. Tab wrappers live here until a layout effect moves them
    // into a panel slot, and come back whenever their panel has no slot mounted.
    <div ref={setHiddenContainer} style={HIDDEN_CONTAINER_STYLE}>
      {hiddenContainer &&
        tabEntries.map((entry) => {
          const Component = TAB_COMPONENTS[entry.type];
          if (!Component) return null;
          return (
            <ReparentingTab
              key={entry.tabId}
              tabId={entry.tabId}
              panelId={entry.panelId}
              component={Component}
              metadata={entry.metadata}
              isActive={entry.isActive}
              hiddenContainer={hiddenContainer}
            />
          );
        })}
    </div>
  );
}
