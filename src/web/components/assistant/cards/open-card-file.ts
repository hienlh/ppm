/**
 * Opening a file from a report card (`payload.files`) in PPM, so the cards and the other chats stay
 * on screen while it is read.
 *
 * When the file is still where the manager wrote it, inside a registered project, it opens there:
 * an ordinary editor tab of that project, to edit it and to see its latest version. The server
 * decides (`GET /api/card-files/<id>/source`, through the editor's own read rules). Otherwise it
 * opens PPM's copy in a tab of its own (`type: "card-file"`, `card-file-tab.tsx`), read-only, with
 * the editor's own viewers and toolbars.
 *
 * Read opens it as a tab. On a desktop it can open in a floating window instead (`inWindow`), which
 * can be moved and resized. The window layer is the editor area, beside the Assistant's side panel,
 * so no window can cover that panel; only an Assistant the user popped out into a floating window
 * of its own is stepped around (`beside`). Below `md`, where the window layer does not
 * render, it is always a tab (`popOutTab` refuses there). One tab per file: opening it again
 * focuses that tab, or brings its window forward.
 *
 * The tab belongs to no project (`projectId: null`), like the Assistant's, so it opens on the grid
 * that is on screen. A plain function (the shape `openOrgRules` uses) so a card's button and a
 * `/card-file/<id>` address (the link on a Telegram card) both reach it.
 */
import { api } from "@/lib/api-client";
import { basename } from "@/lib/utils";
import { usePanelStore } from "@/stores/panel-store";
import { windowIdFromPanelId } from "@/stores/panel-utils";
import { useWindowStore } from "@/components/floating-window/window-store";
import { cascadeSpawnRect, clampRect, type Bounds, type Rect } from "@/components/floating-window/window-geometry";
import { ASSISTANT_TAB_ID } from "@/components/assistant/open-assistant";
import { isAssistantDockWindow } from "@/lib/assistant-dock-window";

export interface OpenCardFileInput {
  id: string;
  /** The file's name, for the tab's title before its details load. */
  name?: string;
  /** Desktop: open in a floating window rather than the grid. */
  inWindow?: boolean;
}

/** Wide enough for a page of text or a sheet's first columns, small enough to keep the cards in view. */
const CARD_FILE_WINDOW_SIZE = { w: 960, h: 720 } as const;

/** Where the card's file still lives in a project, or null (none, unknown, or the server said no). */
export async function cardFileSourceOf(id: string): Promise<{ projectName: string; filePath: string } | null> {
  try {
    const res = await api.get<{ source: { projectName: string; filePath: string } | null }>(`/api/card-files/${encodeURIComponent(id)}/source`);
    return res.source ?? null;
  } catch {
    return null;
  }
}

export async function openCardFile({ id, name, inWindow }: OpenCardFileInput): Promise<string> {
  const source = await cardFileSourceOf(id);
  const panels = usePanelStore.getState();
  const tabId = source
    ? panels.openTab({
      type: "editor",
      title: basename(source.filePath),
      projectId: source.projectName,
      closable: true,
      metadata: { filePath: source.filePath, projectName: source.projectName },
    })
    : panels.openTab({
      type: "card-file",
      title: name ?? "File",
      projectId: null,
      closable: true,
      metadata: { cardFileId: id, ...(name ? { fileName: name } : {}) },
    });
  if (!tabId) return tabId;
  const panelId = usePanelStore.getState().getPanelForTab(tabId)?.id;
  if (!panelId) return tabId;
  const windowId = windowIdFromPanelId(panelId);
  if (windowId) {
    useWindowStore.getState().focus(windowId);
    return tabId;
  }
  if (inWindow) {
    const windows = useWindowStore.getState();
    const assistant = floatingAssistantWindow();
    const rect = (assistant && assistant.state !== "minimized" && beside(assistant.rect, windows.bounds))
      || cascadeSpawnRect(Object.values(windows.windows).map((w) => w.rect), windows.bounds, CARD_FILE_WINDOW_SIZE);
    usePanelStore.getState().popOutTab(tabId, panelId, { closeTabsOnClose: true, rect });
  }
  return tabId;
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
