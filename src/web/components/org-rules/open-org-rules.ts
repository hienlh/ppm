/**
 * Opening the Rules screen on whichever presentation the device has.
 *
 * The screen is one tab (`type: "org-rules"`), never a window kind of its own: on a desktop it is
 * moved into a `tab-host` floating window the first time it opens, and below `md` — where the
 * window layer does not render — it stays a tab. There is one Rules screen, so a second open
 * focuses it and points it at what was asked for.
 *
 * What to show is held in the tab's metadata: a chat (`sessionId`, the merged rules it receives),
 * or a project (`project`, its manager's view, or global and project when it has none), and
 * optionally the layer to open on (`layer`). `orgRulesRequest` changes on every call, which is how
 * a screen that is already mounted notices it was asked again.
 *
 * A plain function (the shape `openSettings` and `openLogs` use): the org chart's "View merged
 * rules" button, a card and the manager rules settings all reach it.
 */
import { usePanelStore } from "@/stores/panel-store";
import { windowIdFromPanelId } from "@/stores/panel-utils";
import { useWindowStore } from "@/components/floating-window/window-store";
import { cascadeSpawnRect } from "@/components/floating-window/window-geometry";
import { currentTabMetadata, patchTabMetadata } from "@/lib/patch-tab-metadata";
import type { OrgRuleScope } from "../../../shared/org-rules";

export const ORG_RULES_TAB_ID = "org-rules";
export const ORG_RULES_TAB_TITLE = "Rules";

export interface OpenOrgRulesInput {
  /** Show what this chat (an agent, a manager or a chat one started) is told. */
  sessionId?: string;
  /** Without a chat: show this project, by name. */
  project?: string;
  /** Open on this layer's editor. */
  layer?: OrgRuleScope;
  /** Changes with every call, so a screen already showing the same thing starts over when asked again. */
  requestedAt?: number;
}

/** Wide enough for the layer list beside a rule table without the page scrolling sideways. */
const ORG_RULES_WINDOW_SIZE = { w: 1100, h: 720 } as const;

/** What the tab's metadata names, read back out of it. */
export function orgRulesRequestOf(metadata: Record<string, unknown> | undefined): OpenOrgRulesInput {
  const layer = metadata?.layer as Partial<OrgRuleScope> | undefined;
  return {
    sessionId: typeof metadata?.sessionId === "string" ? metadata.sessionId : undefined,
    project: typeof metadata?.project === "string" ? metadata.project : undefined,
    layer: layer && typeof layer.kind === "string" && typeof layer.id === "string" ? { kind: layer.kind, id: layer.id } : undefined,
    requestedAt: typeof metadata?.orgRulesRequest === "number" ? metadata.orgRulesRequest : undefined,
  };
}

export function openOrgRules(input: OpenOrgRulesInput = {}): string {
  const wasOpen = Boolean(usePanelStore.getState().getPanelForTab(ORG_RULES_TAB_ID));
  const request = Date.now();
  const metadata = { sessionId: input.sessionId, project: input.project, layer: input.layer, orgRulesRequest: request };
  const id = usePanelStore.getState().openTab({ type: "org-rules", title: ORG_RULES_TAB_TITLE, projectId: null, closable: true, metadata });
  if (!id) return id;
  // An open screen keeps its tab and is pointed at the new request; the keys not named are cleared.
  if (wasOpen && currentTabMetadata(id)?.orgRulesRequest !== request) patchTabMetadata(id, metadata);
  showInWindow(id, wasOpen);
  return id;
}

/** Desktop: the screen's home is a window. Already in one it comes forward; docked in the grid it stays. */
function showInWindow(tabId: string, wasOpen: boolean): void {
  const panelId = usePanelStore.getState().getPanelForTab(tabId)?.id;
  if (!panelId) return;
  const windowId = windowIdFromPanelId(panelId);
  if (windowId) {
    useWindowStore.getState().focus(windowId);
    return;
  }
  if (wasOpen) return;
  const windows = useWindowStore.getState();
  const rect = cascadeSpawnRect(Object.values(windows.windows).map((w) => w.rect), windows.bounds, ORG_RULES_WINDOW_SIZE);
  usePanelStore.getState().popOutTab(tabId, panelId, { closeTabsOnClose: true, rect });
}
