/**
 * Opening a file from a report card (`payload.files`): an ordinary editor tab with a file path, as
 * the file explorer or `open_file` opens one, so every editor tool (Code / Preview, the context
 * menu's Download, wrap, blame…) comes with it. The server picks the path
 * (`POST /api/card-files/<id>/open`, `card-file-open.ts`): the file itself while it is still there,
 * else PPM's copy placed where the editor may read it.
 *
 * On a desktop the card's window button opens the same tab in a floating window, placed beside a
 * popped-out Assistant window (`beside`); the Assistant's side panel is outside the window layer,
 * so nothing covers it. A phone has no windows (`popOutTab` refuses there) and gets the tab.
 *
 * A plain function so a card's button and a `/card-file/<id>` address (the link on a Telegram
 * card) both reach it.
 */
import { toast } from "sonner";
import { api } from "@/lib/api-client";
import { basename } from "@/lib/utils";
import { isTabForFile } from "@/lib/ai-tab-placement";
import { showProjectWorkspace } from "@/lib/show-project-workspace";
import { usePanelStore } from "@/stores/panel-store";
import { windowIdFromPanelId } from "@/stores/panel-utils";
import { useWindowStore } from "@/components/floating-window/window-store";
import { cascadeSpawnRect, clampRect, type Bounds, type Rect } from "@/components/floating-window/window-geometry";
import { ASSISTANT_TAB_ID } from "@/components/assistant/open-assistant";
import { isAssistantDockWindow } from "@/lib/assistant-dock-window";

export interface OpenCardFileInput {
  id: string;
  /** Desktop: open in a floating window rather than the grid. */
  inWindow?: boolean;
}

/** Wide enough for a page of text or a sheet's first columns, small enough to keep the cards in view. */
const CARD_FILE_WINDOW_SIZE = { w: 960, h: 720 } as const;

/**
 * Opens the file, or says why it cannot be (a file past its 30 days, a copy that failed) rather
 * than leaving the press without a sign. Resolves to the tab's id, or "" when nothing opened.
 */
export async function openCardFile(input: OpenCardFileInput): Promise<string> {
  try {
    return await openTarget(input);
  } catch (e) {
    toast.error(e instanceof Error ? e.message : "This file could not be opened");
    return "";
  }
}

async function openTarget({ id, inWindow }: OpenCardFileInput): Promise<string> {
  const target = await api.post<{ filePath: string; projectName: string | null }>(`/api/card-files/${encodeURIComponent(id)}/open`, {});
  // Already open in a floating window: bring that window up rather than open a second copy
  // (`openTab` only looks for the file on the grid).
  const inAWindow = openInWindow(target.filePath, target.projectName);
  if (inAWindow) {
    usePanelStore.getState().setActiveTab(inAWindow.tabId, inAWindow.panelId);
    useWindowStore.getState().focus(inAWindow.windowId);
    return inAWindow.tabId;
  }
  // A tab of another project is shown only in that project's layout: switch to it first.
  showProjectWorkspace(target.projectName);
  const panels = usePanelStore.getState();
  const tabId = panels.openTab({
    type: "editor",
    title: basename(target.filePath),
    projectId: target.projectName,
    closable: true,
    metadata: { filePath: target.filePath, ...(target.projectName ? { projectName: target.projectName } : {}) },
  });
  if (!tabId) return tabId;
  const panelId = usePanelStore.getState().getPanelForTab(tabId)?.id;
  if (!panelId) return tabId;
  const windowId = windowIdFromPanelId(panelId);
  if (windowId) {
    useWindowStore.getState().focus(windowId);
  } else if (inWindow) {
    const windows = useWindowStore.getState();
    const assistant = floatingAssistantWindow();
    const rect = (assistant && assistant.state !== "minimized" && beside(assistant.rect, windows.bounds))
      || cascadeSpawnRect(Object.values(windows.windows).map((w) => w.rect), windows.bounds, CARD_FILE_WINDOW_SIZE);
    usePanelStore.getState().popOutTab(tabId, panelId, { closeTabsOnClose: true, rect });
  }
  return tabId;
}

/** A floating window's editor tab already showing this file. */
function openInWindow(filePath: string, projectName: string | null) {
  for (const [panelId, panel] of Object.entries(usePanelStore.getState().panels)) {
    const windowId = windowIdFromPanelId(panelId);
    if (!windowId || !useWindowStore.getState().windows[windowId]) continue;
    const tab = panel.tabs.find((t) => isTabForFile(t, filePath, projectName));
    if (tab) return { tabId: tab.id, panelId, windowId };
  }
  return null;
}

/** The Assistant's window when the user popped it out to float; never the side panel. */
function floatingAssistantWindow() {
  const panelId = usePanelStore.getState().getPanelForTab(ASSISTANT_TAB_ID)?.id;
  const windowId = panelId ? windowIdFromPanelId(panelId) : null;
  const win = windowId ? useWindowStore.getState().windows[windowId] : undefined;
  return win && !isAssistantDockWindow(win) ? win : undefined;
}

const WINDOW_MARGIN = 16;
/** The narrowest a file window is worth opening beside the Assistant rather than over it. */
const MIN_BESIDE_WIDTH = 480;

/**
 * A window left of the Assistant's, so the card the file came from stays readable; null when
 * there is not room for one at least {@link MIN_BESIDE_WIDTH} wide.
 */
export function beside(assistant: Rect, bounds: Bounds): Rect | null {
  const w = Math.min(CARD_FILE_WINDOW_SIZE.w, assistant.x - WINDOW_MARGIN * 2);
  if (w < MIN_BESIDE_WIDTH) return null;
  const h = Math.min(CARD_FILE_WINDOW_SIZE.h, bounds.h - WINDOW_MARGIN * 2);
  return clampRect({ x: assistant.x - WINDOW_MARGIN - w, y: WINDOW_MARGIN, w, h }, bounds);
}
