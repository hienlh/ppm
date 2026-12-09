/**
 * Opening the agent team chart on whichever presentation the device has: a floating window on a
 * desktop, the `org-chart` tab on a phone (`WindowLayer` renders nothing below `md`). There is one
 * chart, so a second open focuses what is already there.
 *
 * A caller may ask for something to happen once the chart is up: select a node, or open the Add
 * agent form for a chat ("Turn into agent" in a chat's menu). The request is held here until the
 * chart takes it, because the chart may not be mounted yet.
 *
 * A plain function rather than a hook, like `openSchedules`: the rail, the drawer, the command
 * palette and chat menus all reach it.
 */
import { isMobileDevice } from "@/hooks/use-is-mobile";
import { useWindowStore } from "@/components/floating-window/window-store";
import { cascadeSpawnRect } from "@/components/floating-window/window-geometry";
import { useTabStore } from "@/stores/tab-store";

export const ORG_CHART_REQUEST_EVENT = "ppm:org-chart-request";

/** Wide enough for the tree and the detail panel side by side. */
const ORG_WINDOW_SIZE = { w: 1180, h: 720 } as const;

export interface OrgChartRequest {
  /** Select this node (a session id). */
  select?: string;
  /** Open Add agent, optionally for an existing chat or under a superior. */
  addAgent?: { project: string; sessionId?: string; superiorSessionId?: string; title?: string; providerId?: string; manager?: boolean };
}

let pending: OrgChartRequest | null = null;

/** What the chart should do when it mounts, if anything was asked for; asking clears it. */
export function takeOrgChartRequest(): OrgChartRequest | null {
  const request = pending;
  pending = null;
  return request;
}

export function openOrgChart(request: OrgChartRequest = {}): void {
  pending = request.select || request.addAgent ? request : null;
  if (isMobileDevice()) {
    useTabStore.getState().openTab({ type: "org-chart", title: "Agent team", projectId: null, closable: true });
  } else {
    const store = useWindowStore.getState();
    const existing = Object.values(store.windows).find((w) => w.kind === "org-chart");
    if (existing) store.focus(existing.id);
    else {
      const rect = cascadeSpawnRect(Object.values(store.windows).map((w) => w.rect), store.bounds, ORG_WINDOW_SIZE);
      store.open("org-chart", undefined, rect);
    }
  }
  if (pending) window.dispatchEvent(new Event(ORG_CHART_REQUEST_EVENT));
}
