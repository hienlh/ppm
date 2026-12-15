import { useState, useRef, useEffect, useMemo, memo } from "react";
import { createPortal } from "react-dom";
import { Settings, Cloud, FolderTree, Globe, MonitorSmartphone, ScrollText, Smartphone, CalendarClock, Gauge, Users } from "@/lib/icons";
import { AssistantBotIcon } from "@/components/assistant/assistant-bot-icon";
import { toggleAssistant } from "@/components/assistant/open-assistant";
import { useAssistantWindowShown } from "@/components/assistant/use-assistant-window-shown";
import { useAssistantWaitingTotal } from "@/stores/assistant-waiting-store";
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
import { useSettingsStore, type SidebarActiveTab } from "@/stores/settings-store";
import { getAvailableTabs, isMinimalSidebarTab } from "@/lib/sidebar-tabs/tab-registry";
import { resolveTabOrder } from "@/lib/sidebar-tabs/resolve-tab-order";
import { useProjectStore } from "@/stores/project-store";
import { useShallow } from "zustand/react/shallow";
import { useExtensionStore } from "@/stores/extension-store";
import { useGitStatusStore } from "@/stores/git-status-store";
import { useJiraStore } from "@/stores/jira-store";
import { useNotificationStore, selectProjectUnread } from "@/stores/notification-store";
import { NotificationBellPopover } from "./notification-bell-popover";
import { CloudSharePopover } from "./cloud-share-popover";
import { openLogs } from "@/components/logs/open-logs";
import { useLogsBadgeCount } from "@/components/logs/use-logs-badge";
import { useWindowStore } from "@/components/floating-window/window-store";
import { isMobileDevice } from "@/hooks/use-is-mobile";
import { cn } from "@/lib/utils";
import { usePpmTasksRailCount } from "@/hooks/use-ppm-tasks-rail-count";
import { openSchedules } from "@/components/schedules/open-schedules";
import { openLearning } from "@/components/learning/open-learning";
import { openOrgChart } from "@/components/org-chart/open-org-chart";
import { useOrgEnabled, useOrgNeeds } from "@/stores/org-store";
import { useSchedulesRailSummary } from "@/stores/schedules-overview-store";

/**
 * The rail's own hover label, standing in for a tooltip on an icon-only button.
 *
 * `hover-label-delayed` (globals.css) is what keeps it from firing as the pointer merely
 * sweeps down the rail, the same wait the shared tooltip takes.
 */
const HOVER_LABEL_CLASS =
  "pointer-events-none absolute left-[calc(100%+8px)] z-50 hidden can-hover:group-hover:block hover-label-delayed whitespace-nowrap rounded-md border border-border bg-surface-elevated px-2 py-1 text-xs font-medium text-foreground shadow-[0_4px_12px_rgba(0,0,0,.4)]";

function Badge({ count }: { count: number }) {
  return (
    <span className="absolute top-1 right-1 min-w-[16px] h-4 px-1 flex items-center justify-center rounded-full bg-primary text-primary-foreground text-[10px] font-medium leading-none">
      {count > 99 ? "99+" : count}
    </span>
  );
}

// Section nav item: 38×38, active = tinted bg + inset accent bar + bolder icon.
function NavItem({ icon: Icon, label, active, badge, featureBadge, onClick, dragging, dropBefore, onDragStart, onDragOver, onDrop, onDragEnd }: {
  icon: React.ElementType; label: string; active: boolean; badge?: number; featureBadge?: FeatureBadgeId; onClick: () => void;
  dragging?: boolean; dropBefore?: boolean;
  onDragStart?: (e: React.DragEvent) => void;
  onDragOver?: (e: React.DragEvent) => void;
  onDrop?: (e: React.DragEvent) => void;
  onDragEnd?: () => void;
}) {
  return (
    <button
      draggable
      onDragStart={onDragStart}
      onDragOver={onDragOver}
      onDrop={onDrop}
      onDragEnd={onDragEnd}
      onClick={onClick}
      className={cn(
        "group relative flex items-center justify-center size-[38px] rounded-[9px] transition-colors shrink-0",
        active
          ? "bg-accent-wash text-primary shadow-[inset_2px_0_0_var(--accent)]"
          : "text-text-subtle hover:bg-surface-elevated hover:text-foreground",
        dragging && "opacity-40",
        dropBefore && "shadow-[inset_0_2px_0_var(--accent)]",
      )}
    >
      <Icon className="size-[18px]" strokeWidth={active ? 2.4 : 2} />
      {badge != null && badge > 0 && <Badge count={badge} />}
      <FeatureBadge id={featureBadge} variant="corner" />
      {/* hover tooltip (pointer devices only) */}
      <span className={HOVER_LABEL_CLASS}>
        {label}
      </span>
    </button>
  );
}

// Footer utility item: 32×32, 16px icon.
function FooterUtil({ icon: Icon, label, onClick, active, featureBadge, alert, count, dot, testId }: {
  icon: React.ElementType; label: string; onClick?: () => void; active?: boolean; featureBadge?: FeatureBadgeId;
  /** A count that wants attention, drawn red in the corner. */
  alert?: number;
  /** A plain count, drawn in the accent colour in the corner (Schedules: runs in the next 24 h). */
  count?: number;
  /** A red dot in the opposite corner: something needs a look (Schedules: a failed or stuck run). */
  dot?: boolean;
  testId?: string;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={onClick}
      data-rail-util={testId}
      className={cn(
        "group relative flex items-center justify-center size-8 rounded-[7px] transition-colors shrink-0",
        active ? "text-primary bg-accent-wash" : "text-text-subtle hover:bg-surface-elevated hover:text-foreground",
      )}
    >
      <Icon className="size-4" />
      <FeatureBadge id={featureBadge} variant="corner" />
      {!!alert && (
        <span aria-hidden className="absolute right-0.5 top-0.5 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-error px-[3px] text-[9px] font-semibold leading-none text-white shadow-[0_0_0_1.5px_var(--rail)]">
          {alert > 9 ? "9+" : alert}
        </span>
      )}
      {!!count && (
        <span aria-hidden data-rail-count="" className="absolute right-0 top-0 flex h-3.5 min-w-3.5 items-center justify-center rounded-full bg-primary px-[3px] text-[9px] font-semibold leading-none text-primary-foreground shadow-[0_0_0_1.5px_var(--rail)]">
          {count > 99 ? "99+" : count}
        </span>
      )}
      {dot && <span aria-hidden data-rail-dot="" className="absolute bottom-0.5 right-0.5 size-2 rounded-full bg-error shadow-[0_0_0_1.5px_var(--rail)]" />}
      <span className={HOVER_LABEL_CLASS}>
        {label}
      </span>
    </button>
  );
}

export const NavSectionRail = memo(function NavSectionRail({ className }: { className?: string }) {
  const { activeProject } = useProjectStore(useShallow((s) => ({ activeProject: s.activeProject })));
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const sidebarActiveTab = useSettingsStore((s) => s.minimalMode && !isMinimalSidebarTab(s.sidebarActiveTab) ? "history" : s.sidebarActiveTab);
  const setSidebarActiveTab = useSettingsStore((s) => s.setSidebarActiveTab);
  const sidebarTabOrder = useSettingsStore((s) => s.sidebarTabOrder);
  const setSidebarTabOrder = useSettingsStore((s) => s.setSidebarTabOrder);
  const sidebarCollapsed = useSettingsStore((s) => s.sidebarCollapsed);
  const toggleSidebar = useSettingsStore((s) => s.toggleSidebar);
  const jiraEnabled = useSettingsStore((s) => s.jiraEnabled);
  const contributions = useExtensionStore((s) => s.contributions);
  const gitChangesCount = useGitStatusStore((s) =>
    activeProject?.name ? (s.counts.get(activeProject.name) ?? 0) : 0,
  );
  const jiraUnreadCount = useJiraStore((s) => s.unreadCount);
  const historyUnreadCount = useNotificationStore(selectProjectUnread(activeProject?.name));
  const tasksNowCount = usePpmTasksRailCount(activeProject?.name ?? null);

  const TABS = useMemo(
    () => resolveTabOrder(getAvailableTabs({ jiraEnabled, contributions }), sidebarTabOrder)
      .filter((tab) => !minimalMode || isMinimalSidebarTab(tab.id))
      .map((tab) => (tab.id === "tasks" ? { ...tab, count: tasksNowCount } : tab)),
    [contributions, jiraEnabled, sidebarTabOrder, minimalMode, tasksNowCount],
  );

  // Drag-to-reorder — writes the full resolved id list so mobile/desktop stay in sync.
  const [dragId, setDragId] = useState<SidebarActiveTab | null>(null);
  const [dropId, setDropId] = useState<SidebarActiveTab | null>(null);

  const commitReorder = (targetId: SidebarActiveTab) => {
    if (dragId && dragId !== targetId) {
      const ids = TABS.map((t) => t.id);
      const from = ids.indexOf(dragId);
      if (from >= 0) {
        ids.splice(from, 1);
        const insertAt = ids.indexOf(targetId); // insert before target's post-removal position
        ids.splice(insertAt < 0 ? ids.length : insertAt, 0, dragId);
        setSidebarTabOrder(ids);
      }
    }
    setDragId(null);
    setDropId(null);
  };

  // Cloud & Share popover
  const [cloudOpen, setCloudOpen] = useState(false);
  const cloudBtnRef = useRef<HTMLButtonElement>(null);
  const [popoverPos, setPopoverPos] = useState<{ left: number; bottom: number } | null>(null);
  useEffect(() => {
    if (!cloudOpen || !cloudBtnRef.current) { setPopoverPos(null); return; }
    const rect = cloudBtnRef.current.getBoundingClientRect();
    setPopoverPos({ left: rect.right + 6, bottom: window.innerHeight - rect.bottom });
  }, [cloudOpen]);

  // Command palette can't reach the popover's local state, so it asks via event.
  // The rail is `hidden md:flex`, so on mobile the drawer's bottom sheet answers.
  useEffect(() => {
    const open = () => { if (!minimalMode && !isMobileDevice()) setCloudOpen(true); };
    window.addEventListener("open-cloud-share", open);
    return () => window.removeEventListener("open-cloud-share", open);
  }, [minimalMode]);

  const openRemoteDesktop = useOpenRemoteDesktop();
  const openAndroid = useOpenAndroid();
  const { available: androidAvailable } = useAndroidAvailable();
  const { available: remoteDesktopAvailable } = useRemoteDesktopAvailable();
  const webBrowserAvailable = useWebBrowserAvailable();

  const likelyBugs = useLogsBadgeCount();
  const logsOpen = useWindowStore((s) => Object.values(s.windows).some((w) => w.kind === "logs" && w.state !== "minimized"));
  const assistantWaiting = useAssistantWaitingTotal(!minimalMode);
  const assistantShown = useAssistantWindowShown();
  const schedules = useSchedulesRailSummary(!minimalMode);
  const orgEnabled = useOrgEnabled();
  const orgNeeds = useOrgNeeds();
  const orgOpen = useWindowStore((s) => Object.values(s.windows).some((w) => w.kind === "org-chart" && w.state !== "minimized"));
  const schedulesOpen = useWindowStore((s) => Object.values(s.windows).some((w) => w.kind === "schedules" && w.state !== "minimized"));
  const learningOpen = useWindowStore((s) => Object.values(s.windows).some((w) => w.kind === "learning" && w.state !== "minimized"));

  // Rail tab click: collapsed → open on any tab; open → clicking the active tab closes it.
  const handleTabClick = (tabId: SidebarActiveTab) => {
    if (sidebarCollapsed) {
      setSidebarActiveTab(tabId);
      toggleSidebar();
    } else if (sidebarActiveTab === tabId) {
      toggleSidebar();
    } else {
      setSidebarActiveTab(tabId);
    }
  };

  return (
    <div className={cn("w-[52px] shrink-0 border-r border-border flex flex-col", className)}>
      {/* sections */}
      <div className="flex-1 overflow-y-auto min-h-0 flex flex-col items-center gap-[3px] px-[3px] py-2 scrollbar-none">
        {TABS.map((tab) => (
          <NavItem
            key={tab.id}
            icon={tab.icon}
            label={tab.label}
            active={sidebarActiveTab === tab.id}
            badge={tab.count ?? (tab.id === "git" ? gitChangesCount : tab.id === "jira" ? jiraUnreadCount : tab.id === "history" ? historyUnreadCount : undefined)}
            featureBadge={tab.badge}
            onClick={() => handleTabClick(tab.id)}
            dragging={dragId === tab.id}
            dropBefore={dropId === tab.id && dragId !== tab.id}
            onDragStart={(e) => { setDragId(tab.id); e.dataTransfer.effectAllowed = "move"; }}
            onDragOver={(e) => { e.preventDefault(); setDropId(tab.id); }}
            onDrop={(e) => { e.preventDefault(); commitReorder(tab.id); }}
            onDragEnd={() => { setDragId(null); setDropId(null); }}
          />
        ))}
      </div>

      {/* footer utilities */}
      <div className="shrink-0 flex flex-col items-center gap-0.5 px-[3px] py-2 border-t border-border">
        <NotificationBellPopover expanded={false} />
        {!minimalMode && <>
        <button
          ref={cloudBtnRef}
          onClick={() => setCloudOpen(!cloudOpen)}
          className={cn(
            "group relative flex items-center justify-center size-8 rounded-[7px] transition-colors shrink-0",
            cloudOpen ? "text-primary bg-primary/10" : "text-text-subtle hover:bg-surface-elevated hover:text-foreground",
          )}
        >
          <Cloud className="size-4" />
          <span className={HOVER_LABEL_CLASS}>
            Cloud &amp; Share
          </span>
        </button>
        {cloudOpen && popoverPos && createPortal(
          <>
            <div className="fixed inset-0 z-40" onClick={() => setCloudOpen(false)} />
            <div className="fixed z-50" style={{ left: popoverPos.left, bottom: popoverPos.bottom }}>
              <CloudSharePopover onClose={() => setCloudOpen(false)} />
            </div>
          </>,
          document.body,
        )}
        {/* Not sidebar tabs — these open their own floating windows. */}
        <FooterUtil icon={FolderTree} label="File Explorer" onClick={() => void openExplorer()} />
        {remoteDesktopAvailable && (
          <FooterUtil icon={MonitorSmartphone} label="Remote Desktop" featureBadge="remote-desktop" onClick={openRemoteDesktop} />
        )}
        {webBrowserAvailable && (
          <FooterUtil icon={Globe} label="Browser" featureBadge="web-browser" onClick={openWebBrowser} />
        )}
        {androidAvailable && (
          <FooterUtil icon={Smartphone} label="Android" featureBadge="android" onClick={openAndroid} />
        )}
        {/* The Assistant's window; the red count is what waits on the user, open or not. */}
        <FooterUtil
          icon={AssistantBotIcon}
          label={assistantWaiting ? `PPM Assistant · ${assistantWaiting} waiting` : "PPM Assistant"}
          alert={assistantWaiting}
          featureBadge="assistant"
          active={assistantShown}
          onClick={() => toggleAssistant()}
        />
        {/* The agent team chart, only while the feature is on; the red count is chats waiting on the user. */}
        {orgEnabled && (
          <FooterUtil
            icon={Users}
            testId="org-chart"
            label={orgNeeds ? `Agent team · ${orgNeeds} waiting on you` : "Agent team"}
            alert={orgNeeds}
            active={orgOpen}
            onClick={() => openOrgChart()}
          />
        )}
        {/* Every schedule of every project; the count is what runs in the next 24 h, the dot a failed or stuck run. */}
        <FooterUtil
          icon={CalendarClock}
          testId="schedules"
          label={`Schedules · ${schedules.upcoming} in the next 24 h${schedules.attention ? ` · ${schedules.attention} need${schedules.attention === 1 ? "s" : ""} attention` : ""}`}
          count={schedules.upcoming}
          dot={schedules.attention > 0}
          active={schedulesOpen}
          onClick={() => openSchedules()}
        />
        {/* How chats have gone: clean, rough and failed runs (ppm/154). */}
        <FooterUtil icon={Gauge} testId="learning" label="Learning" active={learningOpen} onClick={() => openLearning()} />
        {/* Replaces Report Bug: a report is now made from the lines it is about. */}
        <FooterUtil
          icon={ScrollText}
          label={likelyBugs ? `Logs · ${likelyBugs} likely ${likelyBugs === 1 ? "bug" : "bugs"}` : "Logs"}
          alert={likelyBugs}
          active={logsOpen}
          onClick={() => openLogs()}
        />
        </>}
        <FooterUtil icon={Settings} label="Settings" onClick={() => openSettings()} />
      </div>
    </div>
  );
});
