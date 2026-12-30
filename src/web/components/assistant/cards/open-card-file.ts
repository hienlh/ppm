/**
 * Opening a file from a report card (`payload.files`): an ordinary editor tab with a file path, as
 * the file explorer or `open_file` opens one, so every editor tool (Code / Preview, the context
 * menu's Download, wrap, blame…) comes with it. The server picks the path
 * (`POST /api/card-files/<id>/open`, `ppm-server/src/card_files/open.rs`): the file itself while it
 * is still there and the editor may read it, else PPM's copy placed where the editor may read it.
 *
 * The tab is marked `fromCard`: a Markdown preview in it loads nothing the attachment names (external
 * pictures become links, no raw HTML). A tab for the same file the user opened another way is left as it is.
 * Opening the same file again focuses its tab, in the grid or in a floating window. A tab of
 * another project is shown only in that project's layout, so its workspace comes up first.
 *
 * On a desktop the card's window button opens the same tab in a floating window (`inWindow`), beside a
 * popped-out Assistant window when there is room, so the cards stay in view. The Assistant's side
 * panel is outside the window layer, so nothing covers it. A phone has no windows and gets the tab.
 *
 * A plain function so a card's button and a `/card-file/<id>` address (the link on a Telegram
 * card) both reach it.
 */
import { toast } from "sonner";
import { api } from "@/lib/api-client";
import { basename } from "@/lib/utils";
import { isTabForFile } from "@/lib/ai-tab-placement";
import { cardFileUrl } from "./card-file-url";
import { showProjectWorkspace } from "@/lib/show-project-workspace";
import { usePanelStore } from "@/stores/panel-store";
import { windowIdFromPanelId } from "@/stores/panel-utils";
import { useWindowStore } from "@/components/floating-window/window-store";
import { cascadeSpawnRect, clampRect, type Bounds, type Rect } from "@/components/floating-window/window-geometry";
import { ASSISTANT_DOCK_TAB_ID, isAssistantDockWindow } from "@/lib/assistant-dock-window";

export interface OpenCardFileInput {
  id: string;
  /** Desktop: open in a floating window rather than the grid. */
  inWindow?: boolean;
}

/** Wide enough for a page of text or a sheet's first columns, small enough to keep the cards in view. */
const CARD_FILE_WINDOW_SIZE = { w: 960, h: 720 } as const;

/** What `/open` answers: the editor's name for the file, and the project that owns it (null: none). */
export interface CardFileOpenTarget {
  filePath: string;
  projectName: string | null;
}

/**
 * Opens the file, or says why it cannot be (a file past its 30 days, a copy that failed) rather
 * than leaving the press without a sign. Resolves to the tab's id, or "" when nothing opened.
 */
export async function openCardFile({ id, inWindow }: OpenCardFileInput): Promise<string> {
  try {
    const target = await api.post<CardFileOpenTarget>(`/api/card-files/${encodeURIComponent(id)}/open`, {});
    if (isPpmCopy(target)) return downloadInstead(id);
    return openTarget(target, inWindow);
  } catch (e) {
    toast.error(e instanceof Error ? e.message : "This file could not be opened");
    return "";
  }
}

/**
 * PPM's own copy of the file, placed under `<ppm dir>/uploads/card-files/<id>/` when the original is gone or may not be
 * opened where it is. The server's file doors refuse the PPM folder, copies included (`GET /api/fs/read` answers 403),
 * so an editor tab on it would only say "Access denied".
 */
export function isPpmCopy({ filePath, projectName }: CardFileOpenTarget): boolean {
  return projectName === null && /[\\/]uploads[\\/]card-files[\\/][^\\/]+[\\/]/.test(filePath);
}

/** What can be done with a copy the editor may not read: hand it over as a download, and say why. */
function downloadInstead(id: string): string {
  const link = document.createElement("a");
  link.href = cardFileUrl(id, { download: true });
  link.rel = "noopener";
  link.click();
  toast.info("Saved as a download: PPM's copy of this file cannot be previewed yet.");
  return "";
}

/** The editor tab for `target`, focused: an existing one wherever it is, else a new one (`inWindow`: in a window). */
export function openTarget({ filePath, projectName }: CardFileOpenTarget, inWindow = false): string {
  // Already open in a floating window: bring that window up (`openTab` only looks on the grid).
  const inAWindow = tabOfFile(filePath, projectName, true);
  if (inAWindow) {
    usePanelStore.getState().setActiveTab(inAWindow.tabId, inAWindow.panelId);
    useWindowStore.getState().focus(windowIdFromPanelId(inAWindow.panelId)!);
    return inAWindow.tabId;
  }
  const tab = {
    type: "editor" as const,
    title: basename(filePath),
    projectId: projectName,
    closable: true,
    // `fromCard`: the text was written by a manager AI, so the editor previews it held (see markdown-preview.tsx).
    metadata: { filePath, ...(projectName ? { projectName } : {}), fromCard: true },
  };
  const onGrid = inWindow && !!tabOfFile(filePath, projectName, false);
  if (inWindow && !onGrid) {
    const opened = usePanelStore.getState().openTabInNewWindow(tab, { rect: windowRect() });
    if (opened) return opened.tabId;
    // Refused (a phone, or as many windows as there may be): the ordinary tab.
  }
  showProjectWorkspace(projectName);
  const tabId = usePanelStore.getState().openTab(tab) ?? "";
  const panelId = onGrid && tabId ? usePanelStore.getState().getPanelForTab(tabId)?.id : undefined;
  // A tab the user already had is only lent to the window: closing the window hands it back to the
  // grid (no `closeTabsOnClose`). Refused, it stays where it is, focused.
  if (panelId) usePanelStore.getState().popOutTab(tabId, panelId, { rect: windowRect() });
  return tabId;
}

/** An editor tab already showing this file, in a floating window or outside every window. */
function tabOfFile(filePath: string, projectName: string | null, inWindow: boolean) {
  for (const [panelId, panel] of Object.entries(usePanelStore.getState().panels)) {
    const windowId = windowIdFromPanelId(panelId);
    if (inWindow ? !windowId || !useWindowStore.getState().windows[windowId] : !!windowId) continue;
    const tab = panel.tabs.find((t) => isTabForFile(t, filePath, projectName));
    if (tab) return { panelId, tabId: tab.id };
  }
  return null;
}

/** Where a card file's window opens: beside a floating Assistant window when it fits, else cascaded. */
function windowRect(): Rect {
  const { windows, bounds } = useWindowStore.getState();
  const assistant = floatingAssistantWindow();
  return (assistant && assistant.state !== "minimized" && beside(assistant.rect, bounds))
    || cascadeSpawnRect(Object.values(windows).filter((w) => !isAssistantDockWindow(w)).map((w) => w.rect), bounds, CARD_FILE_WINDOW_SIZE);
}

/** The Assistant's window when the user popped it out to float; never the side panel. */
function floatingAssistantWindow() {
  const panelId = usePanelStore.getState().getPanelForTab(ASSISTANT_DOCK_TAB_ID)?.id;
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
