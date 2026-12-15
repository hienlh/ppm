import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useShallow } from "zustand/react/shallow";
import {
  Settings, Cloud, FolderTree, Globe, MonitorSmartphone, ScrollText, Smartphone, CalendarClock, Gauge, Users,
  MoreHorizontal,
} from "@/lib/icons";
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
import { useSettingsStore, type SidebarActiveTab } from "@/stores/settings-store";
import { getAvailableTabs } from "@/lib/sidebar-tabs/tab-registry";
import { resolveTabOrder } from "@/lib/sidebar-tabs/resolve-tab-order";
import { useProjectStore } from "@/stores/project-store";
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
import { fitRail, moreNeedsAttention, splitRail, RAIL_SIZES } from "@/lib/rail/rail-model";
import { FooterUtil, NavItem, railTabSignal } from "./nav-section-rail";
import { RailMoreMenu } from "./rail-more-menu";
import { RailItemMenu } from "./rail-item-menu";
import { RailCustomizeDialog } from "./rail-customize-dialog";
import type { RailItem } from "./rail-item";

/**
 * The rail since p164: the everyday items pinned, the rest one click away in "⋯ More", and what
 * does not fit a short window moved into More as well (`lib/rail/rail-model.ts`). Settings →
 * Appearance → Classic rail brings back every item at once (`ClassicNavSectionRail`).
 */
export function PinnedRail({ className }: { className?: string }) {
  const { activeProject } = useProjectStore(useShallow((s) => ({ activeProject: s.activeProject })));
  const {
    sidebarActiveTab, setSidebarActiveTab, sidebarTabOrder, setSidebarTabOrder, sidebarCollapsed, toggleSidebar,
    jiraEnabled, markFeatureSeen, railPlacements, setRailPlacement,
  } = useSettingsStore(useShallow((s) => ({
    sidebarActiveTab: s.sidebarActiveTab, setSidebarActiveTab: s.setSidebarActiveTab,
    sidebarTabOrder: s.sidebarTabOrder, setSidebarTabOrder: s.setSidebarTabOrder,
    sidebarCollapsed: s.sidebarCollapsed, toggleSidebar: s.toggleSidebar,
    jiraEnabled: s.jiraEnabled, markFeatureSeen: s.markFeatureSeen,
    railPlacements: s.railPlacements, setRailPlacement: s.setRailPlacement,
  })));
  const contributions = useExtensionStore((s) => s.contributions);
  const gitChangesCount = useGitStatusStore((s) => (activeProject?.name ? (s.counts.get(activeProject.name) ?? 0) : 0));
  const jiraUnreadCount = useJiraStore((s) => s.unreadCount);
  const historyUnreadCount = useNotificationStore(selectProjectUnread(activeProject?.name));
  const tasksNowCount = usePpmTasksRailCount(activeProject?.name ?? null);

  const openRemoteDesktop = useOpenRemoteDesktop();
  const openAndroid = useOpenAndroid();
  const { available: androidAvailable } = useAndroidAvailable();
  const { available: remoteDesktopAvailable } = useRemoteDesktopAvailable();
  const webBrowserAvailable = useWebBrowserAvailable();
  const likelyBugs = useLogsBadgeCount();
  const assistantWaiting = useAssistantWaitingTotal(true);
  const assistantShown = useAssistantWindowShown();
  const schedules = useSchedulesRailSummary(true);
  const orgEnabled = useOrgEnabled();
  const orgNeeds = useOrgNeeds();
  const openKinds = useWindowStore(useShallow((s) =>
    Object.values(s.windows).filter((w) => w.state !== "minimized").map((w) => w.kind as string).sort().join(",")));
  const isOpen = (kind: string) => openKinds.split(",").includes(kind);

  const moreBtnRef = useRef<HTMLDivElement>(null);
  // Cloud & Share is a popover: it hangs off whatever opened it, the rail button or More.
  const [cloudAnchor, setCloudAnchor] = useState<DOMRect | null>(null);
  useEffect(() => {
    const open = () => { if (!isMobileDevice()) setCloudAnchor(moreBtnRef.current?.getBoundingClientRect() ?? null); };
    window.addEventListener("open-cloud-share", open);
    return () => window.removeEventListener("open-cloud-share", open);
  }, []);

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

  const tabs = useMemo(
    () => resolveTabOrder(getAvailableTabs({ jiraEnabled, contributions }), sidebarTabOrder),
    [contributions, jiraEnabled, sidebarTabOrder],
  );
  const live = { git: gitChangesCount, jira: jiraUnreadCount, history: historyUnreadCount };

  const items: RailItem[] = [
    ...tabs.map((tab): RailItem => ({
      id: tab.id, group: "panel", label: tab.label, icon: tab.icon, featureBadge: tab.badge,
      active: sidebarActiveTab === tab.id,
      ...railTabSignal(tab.id === "tasks" ? { ...tab, count: tasksNowCount } : tab, live),
      open: () => handleTabClick(tab.id),
    })),
    { id: "w:cloud", group: "window", label: "Cloud & Share", icon: Cloud, active: !!cloudAnchor,
      open: (anchor) => setCloudAnchor(anchor) },
    { id: "w:files", group: "window", label: "File Explorer", icon: FolderTree, active: isOpen("explorer"), open: () => void openExplorer() },
    ...(remoteDesktopAvailable ? [{ id: "w:remote-desktop", group: "window", label: "Remote Desktop", icon: MonitorSmartphone,
      featureBadge: "remote-desktop", active: isOpen("remote-desktop"), open: openRemoteDesktop } satisfies RailItem] : []),
    ...(webBrowserAvailable ? [{ id: "w:browser", group: "window", label: "Browser", icon: Globe,
      featureBadge: "web-browser", active: isOpen("web-browser"), open: openWebBrowser } satisfies RailItem] : []),
    ...(androidAvailable ? [{ id: "w:android", group: "window", label: "Android", icon: Smartphone,
      featureBadge: "android", open: openAndroid } satisfies RailItem] : []),
    { id: "w:assistant", group: "window", icon: AssistantBotIcon, featureBadge: "assistant", active: assistantShown,
      label: assistantWaiting ? `PPM Assistant · ${assistantWaiting} waiting` : "PPM Assistant",
      alert: assistantWaiting, open: () => toggleAssistant() },
    ...(orgEnabled ? [{ id: "w:team", group: "window", icon: Users, active: isOpen("org-chart"),
      label: orgNeeds ? `Agent team · ${orgNeeds} waiting on you` : "Agent team",
      alert: orgNeeds, open: () => openOrgChart() } satisfies RailItem] : []),
    { id: "w:schedules", group: "window", icon: CalendarClock, active: isOpen("schedules"),
      label: `Schedules · ${schedules.upcoming} in the next 24 h${schedules.attention ? ` · ${schedules.attention} need${schedules.attention === 1 ? "s" : ""} attention` : ""}`,
      dot: schedules.attention > 0, dotTone: "error", open: () => openSchedules() },
    { id: "w:learning", group: "window", label: "Learning", icon: Gauge, active: isOpen("learning"), open: () => openLearning() },
    { id: "w:logs", group: "window", icon: ScrollText, active: isOpen("logs"),
      label: likelyBugs ? `Logs · ${likelyBugs} likely ${likelyBugs === 1 ? "bug" : "bugs"}` : "Logs",
      dot: likelyBugs > 0, dotTone: "error", open: () => openLogs() },
  ];

  const openItem = (item: RailItem, anchor: DOMRect) => {
    markFeatureSeen(item.featureBadge);
    item.open(anchor);
  };

  // The rail's height decides what fits; the rest goes into More.
  const rootRef = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  useEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const read = () => setHeight(el.clientHeight);
    read();
    const ro = new ResizeObserver(read);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const keep = new Set<string>(sidebarCollapsed ? [] : [sidebarActiveTab]);
  const { rail, more } = splitRail(items, railPlacements, keep);
  const { shown, overflow } = height > 0 ? fitRail(rail, { height, keep, sizes: RAIL_SIZES }) : { shown: rail, overflow: [] };
  const inMore = [...overflow, ...more];
  const panels = shown.filter((i) => i.group === "panel");
  const windows = shown.filter((i) => i.group === "window");

  const [moreOpen, setMoreOpen] = useState(false);
  const [itemMenu, setItemMenu] = useState<{ item: RailItem; x: number; y: number } | null>(null);
  const [customizeOpen, setCustomizeOpen] = useState(false);
  const onContextMenu = (item: RailItem) => (e: React.MouseEvent) => {
    e.preventDefault();
    setItemMenu({ item, x: e.clientX, y: e.clientY });
  };

  // Drag-to-reorder among the pinned panels; the order is the shared `sidebarTabOrder`.
  const [dragId, setDragId] = useState<SidebarActiveTab | null>(null);
  const [dropId, setDropId] = useState<SidebarActiveTab | null>(null);
  const commitReorder = (targetId: SidebarActiveTab) => {
    if (dragId && dragId !== targetId) {
      const ids = tabs.map((t) => t.id);
      const from = ids.indexOf(dragId);
      if (from >= 0) {
        ids.splice(from, 1);
        const at = ids.indexOf(targetId);
        ids.splice(at < 0 ? ids.length : at, 0, dragId);
        setSidebarTabOrder(ids);
      }
    }
    setDragId(null);
    setDropId(null);
  };

  const rectOf = (e: React.MouseEvent) => (e.currentTarget as HTMLElement).getBoundingClientRect();

  return (
    <div ref={rootRef} data-rail="pinned" className={cn("w-[52px] shrink-0 border-r border-border flex flex-col", className)}>
      <div className="flex-1 overflow-y-auto min-h-0 flex flex-col items-center gap-[3px] px-[3px] py-2 scrollbar-none">
        {panels.map((item) => (
          <NavItem
            key={item.id}
            testId={item.id}
            icon={item.icon}
            label={item.label}
            active={!!item.active}
            badge={item.badge}
            badgeTone={item.badgeTone}
            dot={item.dot}
            dotTone={item.dotTone}
            featureBadge={item.featureBadge}
            onClick={(e) => openItem(item, rectOf(e))}
            onContextMenu={onContextMenu(item)}
            dragging={dragId === item.id}
            dropBefore={dropId === item.id && dragId !== item.id}
            onDragStart={(e) => { setDragId(item.id as SidebarActiveTab); e.dataTransfer.effectAllowed = "move"; }}
            onDragOver={(e) => { e.preventDefault(); setDropId(item.id as SidebarActiveTab); }}
            onDrop={(e) => { e.preventDefault(); commitReorder(item.id as SidebarActiveTab); }}
            onDragEnd={() => { setDragId(null); setDropId(null); }}
          />
        ))}
        <div ref={moreBtnRef}>
          <NavItem
            testId="more"
            icon={MoreHorizontal}
            label={inMore.length ? `More · ${inMore.length} items` : "More"}
            active={moreOpen}
            dot={moreNeedsAttention(inMore)}
            dotTone="error"
            onClick={() => setMoreOpen(!moreOpen)}
            onContextMenu={(e) => { e.preventDefault(); setCustomizeOpen(true); }}
          />
        </div>
      </div>

      <div className="shrink-0 flex flex-col items-center gap-0.5 px-[3px] py-2 border-t border-border">
        <NotificationBellPopover expanded={false} />
        {windows.map((item) => (
          <FooterUtil
            key={item.id}
            testId={item.id}
            icon={item.icon}
            label={item.label}
            active={item.active}
            featureBadge={item.featureBadge}
            alert={item.alert}
            dot={item.dot}
            onClick={(e) => openItem(item, rectOf(e))}
            onContextMenu={onContextMenu(item)}
          />
        ))}
        <FooterUtil icon={Settings} label="Settings" onClick={() => openSettings()} />
      </div>

      {moreOpen && moreBtnRef.current && (
        <RailMoreMenu
          anchor={moreBtnRef.current.getBoundingClientRect()}
          overflow={overflow}
          more={more}
          onOpen={(item) => { setMoreOpen(false); openItem(item, moreBtnRef.current!.getBoundingClientRect()); }}
          onPin={(item) => setRailPlacement(item.id, "rail")}
          onCustomize={() => { setMoreOpen(false); setCustomizeOpen(true); }}
          onClose={() => setMoreOpen(false)}
        />
      )}
      {itemMenu && (
        <RailItemMenu
          x={itemMenu.x}
          y={itemMenu.y}
          label={itemMenu.item.label}
          onHide={() => setRailPlacement(itemMenu.item.id, "hidden")}
          onMoveToMore={() => setRailPlacement(itemMenu.item.id, "more")}
          onCustomize={() => setCustomizeOpen(true)}
          onClose={() => setItemMenu(null)}
        />
      )}
      {customizeOpen && <RailCustomizeDialog items={items} onClose={() => setCustomizeOpen(false)} />}
      {cloudAnchor && createPortal(
        <>
          <div className="fixed inset-0 z-40" onClick={() => setCloudAnchor(null)} />
          <div className="fixed z-50" style={{ left: cloudAnchor.right + 6, bottom: Math.max(8, window.innerHeight - cloudAnchor.bottom) }}>
            <CloudSharePopover onClose={() => setCloudAnchor(null)} />
          </div>
        </>,
        document.body,
      )}
    </div>
  );
}
