import { useState, useEffect, useMemo, lazy, Suspense } from "react";
import { X, Cloud, FolderTree, Globe, MonitorSmartphone, ScrollText, Settings, Smartphone, CalendarClock, Gauge, Users } from "@/lib/icons";
import { AssistantBotIcon } from "@/components/assistant/assistant-bot-icon";
import { openAssistant } from "@/components/assistant/open-assistant";
import { useAssistantWaitingTotal } from "@/stores/assistant-waiting-store";
import { useShallow } from "zustand/react/shallow";
import { useProjectStore } from "@/stores/project-store";
import { useSettingsStore, type SidebarActiveTab } from "@/stores/settings-store";
import { useExtensionStore } from "@/stores/extension-store";
import { FileTree } from "@/components/explorer/file-tree";
import { SearchPanel } from "@/components/explorer/search-panel";
import { GitStatusPanel } from "@/components/git/git-status-panel";
import { DatabaseSidebar } from "@/components/database/database-sidebar";
import { JiraPanel } from "@/components/jira/jira-panel";
import { AiResourcesPanel } from "@/components/ai-resources/ai-resources-panel";
import { PortForwardingPanel } from "@/components/tunnels/port-forwarding-panel";
import { SessionHistoryList } from "@/components/chat/session-history-list";
import { GroupList } from "@/components/group-chat/group-list";
import { ExtensionTreeView } from "@/components/extensions/extension-tree-view";
import { getAvailableTabs, isMinimalSidebarTab } from "@/lib/sidebar-tabs/tab-registry";
import { resolveTabOrder } from "@/lib/sidebar-tabs/resolve-tab-order";
import { MobileDrawerTabBar } from "@/components/layout/mobile-drawer-tab-bar";
import { openLogs } from "@/components/logs/open-logs";
import { openSchedules } from "@/components/schedules/open-schedules";
import { openLearning } from "@/components/learning/open-learning";
import { openOrgChart } from "@/components/org-chart/open-org-chart";
import { useOrgEnabled, useOrgNeeds } from "@/stores/org-store";
import { useSchedulesRailSummary } from "@/stores/schedules-overview-store";
import { useLogsBadgeCount } from "@/components/logs/use-logs-badge";
import { UpgradeButton } from "@/components/layout/upgrade-button";
import { CloudSharePopover } from "@/components/layout/cloud-share-popover";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { isMobileDevice } from "@/hooks/use-is-mobile";
import { openExplorer } from "@/components/os-explorer/open-explorer";
import { useOpenRemoteDesktop } from "@/components/remote-desktop/open-remote-desktop";
import { useRemoteDesktopAvailable } from "@/components/remote-desktop/use-remote-desktop-available";
import { useWebBrowserAvailable } from "@/components/web-browser/use-web-browser-available";
import { openWebBrowser } from "@/components/web-browser/open-web-browser";
import { useOpenAndroid } from "@/components/android/open-android";
import { useAndroidAvailable } from "@/components/android/use-android-available";
import { openSettings } from "@/components/settings/open-settings";
import { FeatureBadge } from "@/components/ui/feature-badge";
import type { FeatureBadgeId } from "@/lib/feature-badges";
import { cn } from "@/lib/utils";
import { OPEN_NAVIGATION } from "@/components/database/db-sidebar-reveal";

// Lazy so the design UI stays out of the entry bundle until the section is opened.
const DesignsSidebarPanel = lazy(() =>
  import("@/components/design/designs-sidebar-panel").then((m) => ({ default: m.DesignsSidebarPanel })));
const TasksSidebarPanel = lazy(() =>
  import("@/components/ppm-tasks/tasks-sidebar-panel").then((m) => ({ default: m.TasksSidebarPanel })));
const JournalSidebarPanel = lazy(() =>
  import("@/components/journal/journal-sidebar-panel").then((m) => ({ default: m.JournalSidebarPanel })));
const SpecsSidebarPanel = lazy(() =>
  import("@/components/spec/specs-sidebar-panel").then((m) => ({ default: m.SpecsSidebarPanel })));

// Tab ids the mobile drawer can render content for;
// ext views are supported via the `ext:` prefix.
const MOBILE_SUPPORTED = new Set<string>([
  "history", "tasks", "journal", "teams", "designs", "specs", "explorer", "search", "git", "database", "tunnels", "ai-resources", "jira",
]);
const isMobileSupported = (id: SidebarActiveTab) => MOBILE_SUPPORTED.has(id) || id.startsWith("ext:");

interface FooterTileDef {
  icon: React.ElementType;
  label: string;
  badge?: FeatureBadgeId;
  /** A count that wants attention, drawn red on the icon. */
  alert?: number;
  /** What that count is of, read out after the label ("likely bugs"). */
  alertLabel?: string;
  /** A plain count in the accent colour (Schedules: runs in the next 24 h). */
  count?: number;
  /** A red dot: something needs a look (Schedules: a failed or stuck run). */
  dot?: boolean;
  testId?: string;
  onClick: () => void;
}

/** One utility tile in the drawer footer row — icon over a short single-line label, with an
 *  optional feature badge. Uniform size, and short labels ("Cloud", not "Cloud & Share") so
 *  every tile stays on one line at the narrowest phone width. */
function FooterTile({ icon: Icon, label, badge, alert, alertLabel, count, dot, testId, onClick }: FooterTileDef) {
  const markFeatureSeen = useSettingsStore((s) => s.markFeatureSeen);
  return (
    <button
      onClick={() => { markFeatureSeen(badge); onClick(); }}
      data-drawer-tile={testId}
      aria-label={alert ? `${label} · ${alert} ${alertLabel ?? ""}`.trimEnd()
        : count || dot ? [label, ...(count ? [`${count} in the next 24 h`] : []), ...(dot ? ["needs attention"] : [])].join(" · ") : undefined}
      className="group flex flex-col items-center justify-center gap-1 rounded-lg py-2.5 text-text-subtle hover:bg-surface-elevated hover:text-text-secondary transition-colors"
    >
      {/* The badge hangs off the icon, not the tile: a tile is a whole column wide, so a
          tile-corner badge floats away from the thing it is labelling. */}
      <span className="relative flex items-center justify-center">
        <Icon className="size-4" />
        <FeatureBadge id={badge} variant="corner" untilSeen className="-top-2 -right-3" />
        {!!alert && (
          <span aria-hidden className="absolute -right-2.5 -top-1.5 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-error px-[3px] text-[9px] font-semibold leading-none text-white">
            {alert > 9 ? "9+" : alert}
          </span>
        )}
        {!!count && (
          <span aria-hidden data-drawer-count="" className="absolute -right-2.5 -top-1.5 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-primary px-[3px] text-[9px] font-semibold leading-none text-primary-foreground">
            {count > 99 ? "99+" : count}
          </span>
        )}
        {dot && <span aria-hidden data-drawer-dot="" className="absolute -bottom-0.5 -right-1 size-2 rounded-full bg-error shadow-[0_0_0_1.5px_var(--bg-solid)]" />}
      </span>
      <span className="max-w-full truncate px-0.5 text-[10px] leading-none">{label}</span>
    </button>
  );
}

interface MobileDrawerProps {
  isOpen: boolean;
  onClose: () => void;
  /** Open directly to a specific tab */
  initialTab?: SidebarActiveTab;
}

export function MobileDrawer({ isOpen, onClose, initialTab }: MobileDrawerProps) {
  const { activeProject } = useProjectStore(useShallow((s) => ({ activeProject: s.activeProject })));
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const jiraEnabled = useSettingsStore((s) => s.jiraEnabled);
  const sidebarTabOrder = useSettingsStore((s) => s.sidebarTabOrder);
  const setSidebarTabOrder = useSettingsStore((s) => s.setSidebarTabOrder);
  const markFeatureSeen = useSettingsStore((s) => s.markFeatureSeen);
  const contributions = useExtensionStore((s) => s.contributions);
  const { available: remoteDesktopAvailable } = useRemoteDesktopAvailable();
  const openRemoteDesktop = useOpenRemoteDesktop();
  const webBrowserAvailable = useWebBrowserAvailable();
  const openAndroid = useOpenAndroid();
  const { available: androidAvailable } = useAndroidAvailable();
  const [storedActiveTab, setActiveTab] = useState<SidebarActiveTab>(initialTab ?? "explorer");
  const activeTab = minimalMode && !isMinimalSidebarTab(storedActiveTab) ? "history" : storedActiveTab;
  const [cloudOpen, setCloudOpen] = useState(false);

  const tabs = useMemo(
    () => resolveTabOrder(getAvailableTabs({ jiraEnabled, contributions }), sidebarTabOrder).filter((t) => isMobileSupported(t.id) && (!minimalMode || isMinimalSidebarTab(t.id))),
    [jiraEnabled, contributions, sidebarTabOrder, minimalMode],
  );

  // Sync when initialTab changes (e.g. settings button opens drawer)
  useEffect(() => {
    if (initialTab) setActiveTab(initialTab);
  }, [initialTab]);

  // A request to show a section while the drawer already shows another one: `initialTab` does not
  // change when the same section is asked for twice, so the drawer listens itself as well.
  useEffect(() => {
    const show = (e: Event) => {
      const tab = (e as CustomEvent<{ tab?: SidebarActiveTab }>).detail?.tab;
      if (tab) setActiveTab(tab);
    };
    window.addEventListener(OPEN_NAVIGATION, show);
    return () => window.removeEventListener(OPEN_NAVIGATION, show);
  }, []);

  // If the active tab disappears (Jira disabled, ext uninstalled), fall back to the first tab.
  useEffect(() => {
    if (tabs.length > 0 && !tabs.some((t) => t.id === activeTab)) setActiveTab(tabs[0]!.id);
  }, [tabs, activeTab]);

  // Command palette request — the desktop rail is hidden on mobile, so the
  // sheet here is what opens. The sheet portals to body, so it shows even while
  // the drawer itself is closed.
  useEffect(() => {
    const open = () => { if (!minimalMode && isMobileDevice()) setCloudOpen(true); };
    window.addEventListener("open-cloud-share", open);
    return () => window.removeEventListener("open-cloud-share", open);
  }, [minimalMode]);

  const likelyBugs = useLogsBadgeCount();
  const assistantWaiting = useAssistantWaitingTotal();
  // Read only while the drawer is open: the feed polls, and a closed drawer shows nothing.
  const schedules = useSchedulesRailSummary(isOpen && !minimalMode);
  const orgEnabled = useOrgEnabled();
  const orgNeeds = useOrgNeeds();

  // Built as a list so the row's column count can follow the tile count. With a fixed column
  // count an optional tile (Remote, only on a capable host) pushes the last tile onto a second
  // line by itself — one lonely icon under four, which is what a "grid" costs here.
  const footerTiles: FooterTileDef[] = [
    // Not a sidebar tab — the explorer opens as its own full-screen sheet.
    { icon: FolderTree, label: "Files", onClick: () => { onClose(); void openExplorer(); } },
    ...(remoteDesktopAvailable
      ? [{ icon: MonitorSmartphone, label: "Remote", badge: "remote-desktop", onClick: () => { onClose(); openRemoteDesktop(); } } satisfies FooterTileDef]
      : []),
    ...(webBrowserAvailable
      ? [{ icon: Globe, label: "Browser", badge: "web-browser", onClick: () => { onClose(); openWebBrowser(); } } satisfies FooterTileDef]
      : []),
    ...(androidAvailable
      ? [{ icon: Smartphone, label: "Android", badge: "android", onClick: () => { onClose(); openAndroid(); } } satisfies FooterTileDef]
      : []),
    { icon: Cloud, label: "Cloud", onClick: () => setCloudOpen(true) },
    // Also not a sidebar tab — settings open as their own tab here, window on desktop.
    { icon: Settings, label: "Settings", onClick: () => { onClose(); openSettings(); } },
    // The Assistant as a full-screen tab; the red count is what waits on the user.
    { icon: AssistantBotIcon, label: "Assistant", badge: "assistant", alert: assistantWaiting, alertLabel: "waiting", onClick: () => { onClose(); openAssistant(); } },
    // The agent team, one level at a time, while the feature is on.
    ...(orgEnabled ? [{ icon: Users, label: "Team", testId: "org-chart", alert: orgNeeds, alertLabel: "waiting", onClick: () => { onClose(); openOrgChart(); } }] : []),
    // Every schedule of every project, as a full-screen tab.
    { icon: CalendarClock, label: "Schedules", testId: "schedules", count: schedules.upcoming, dot: schedules.attention > 0, onClick: () => { onClose(); openSchedules(); } },
    // How chats have gone: clean, rough and failed runs (ppm/154).
    { icon: Gauge, label: "Learning", testId: "learning", onClick: () => { onClose(); openLearning(); } },
    // Replaces Report Bug: a report is now made from the lines it is about.
    { icon: ScrollText, label: "Logs", alert: likelyBugs, alertLabel: likelyBugs === 1 ? "likely bug" : "likely bugs", onClick: () => { onClose(); openLogs(); } },
  ];

  const noProject = (
    <p className="px-4 py-6 text-xs text-text-secondary text-center">
      Select a project from the bottom nav bar
    </p>
  );

  return (
    <div
      className={cn(
        "fixed inset-0 z-50 md:hidden transition-opacity duration-200",
        isOpen ? "opacity-100" : "opacity-0 pointer-events-none",
      )}
    >
      {/* Backdrop */}
      <div className="absolute inset-0 bg-black/50" onClick={onClose} aria-label="Close drawer" />

      {/* Drawer panel */}
      <div
        className={cn(
          "fixed left-0 top-0 bottom-0 w-[90vw] bg-background border-r border-border",
          "z-50 flex flex-col transition-transform duration-300 ease-out",
          isOpen ? "translate-x-0" : "-translate-x-full",
        )}
      >
        {/* Header — logo + close */}
        {/* The close button is a 44px target; the header keeps its height and the X its place. */}
        <div className="flex items-center justify-between px-4 py-1.5 border-b border-border shrink-0">
          <span className="text-sm font-bold text-primary tracking-tight">
            {activeProject?.name ?? "PPM"}
          </span>
          <button
            onClick={onClose}
            aria-label="Close drawer"
            className="-mr-1.5 flex items-center justify-center size-11 rounded-md hover:bg-surface-elevated transition-colors"
          >
            <X className="size-4" />
          </button>
        </div>

        {/* Tab content — scrollable */}
        <div data-onboarding={isOpen ? activeTab : undefined} className="flex-1 overflow-y-auto min-h-0">
          {activeTab === "history" && (activeProject
            ? <SessionHistoryList variant="sidebar" projectName={activeProject.name} onNavigate={onClose} />
            : noProject)}
          {activeTab === "tasks" && <Suspense fallback={null}><TasksSidebarPanel onNavigate={onClose} /></Suspense>}
          {activeTab === "journal" && <Suspense fallback={null}><JournalSidebarPanel onNavigate={onClose} /></Suspense>}
          {activeTab === "teams" && (activeProject ? <GroupList /> : noProject)}
          {activeTab === "designs" && (activeProject
            ? <Suspense fallback={null}><DesignsSidebarPanel onNavigate={onClose} /></Suspense>
            : noProject)}
          {activeTab === "specs" && (activeProject
            ? <Suspense fallback={null}><SpecsSidebarPanel onNavigate={onClose} /></Suspense>
            : noProject)}
          {isOpen && activeTab === "explorer" && (activeProject ? <FileTree onFileOpen={onClose} /> : noProject)}
          {isOpen && activeTab === "search" && <SearchPanel onNavigate={onClose} />}
          {isOpen && activeTab === "git" && <GitStatusPanel metadata={{ projectName: activeProject?.name }} onNavigate={onClose} />}
          {activeTab === "database" && <DatabaseSidebar onNavigate={onClose} />}
          {activeTab === "tunnels" && <PortForwardingPanel onNavigate={onClose} />}
          {activeTab === "jira" && <JiraPanel />}
          {activeTab === "ai-resources" && <AiResourcesPanel />}
          {activeTab.startsWith("ext:") && <ExtensionTreeView viewId={activeTab.slice(4)} className="h-full" />}
        </div>

        {/* Bottom tab bar — fixed slots + overflow "More" + drag reorder */}
        <div className="shrink-0 border-t border-border">
          <MobileDrawerTabBar
            tabs={tabs}
            activeId={activeTab}
            onSelect={(id) => { markFeatureSeen(tabs.find((t) => t.id === id)?.badge); setActiveTab(id); }}
            onReorder={setSidebarTabOrder}
          />

          {/* Footer: one row of utility tiles (opens explorer/remote/cloud/settings/logs),
              then version/upgrade on its own line under a divider. */}
          <div className="border-t border-border px-3 py-2">
            <div
              className="grid gap-1"
              style={{ gridTemplateColumns: `repeat(${minimalMode ? 1 : footerTiles.length}, minmax(0, 1fr))` }}
            >
              {footerTiles.filter((tile) => !minimalMode || tile.label === "Settings").map((tile) => (
                <FooterTile key={tile.label} {...tile} />
              ))}
            </div>
            {/* Version / upgrade pinned at the very bottom, under a divider. */}
            <div className="mt-2 border-t border-border px-1 text-[11px]">
              {!minimalMode && <UpgradeButton align="left" />}
            </div>
          </div>
        </div>
      </div>

      {/* Cloud & Share — bottom sheet (portals to body, so drawer transform doesn't clip it) */}
      <BottomSheet open={!minimalMode && cloudOpen} onClose={() => setCloudOpen(false)} zIndex={60}>
        <CloudSharePopover variant="sheet" onClose={() => setCloudOpen(false)} />
      </BottomSheet>
    </div>
  );
}
