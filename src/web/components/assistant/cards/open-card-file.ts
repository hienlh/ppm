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

export interface OpenCardFileInput {
  id: string;
}

/** What `/open` answers: the editor's name for the file, and the project that owns it (null: none). */
export interface CardFileOpenTarget {
  filePath: string;
  projectName: string | null;
}

/**
 * Opens the file, or says why it cannot be (a file past its 30 days, a copy that failed) rather
 * than leaving the press without a sign. Resolves to the tab's id, or "" when nothing opened.
 */
export async function openCardFile({ id }: OpenCardFileInput): Promise<string> {
  try {
    const target = await api.post<CardFileOpenTarget>(`/api/card-files/${encodeURIComponent(id)}/open`, {});
    return openTarget(target);
  } catch (e) {
    toast.error(e instanceof Error ? e.message : "This file could not be opened");
    return "";
  }
}

/** The editor tab for `target`, focused: an existing one wherever it is, else a new one. */
export function openTarget({ filePath, projectName }: CardFileOpenTarget): string {
  // Already open in a floating window: bring that window up (`openTab` only looks on the grid).
  const inAWindow = tabInWindow(filePath, projectName);
  if (inAWindow) {
    usePanelStore.getState().setActiveTab(inAWindow.tabId, inAWindow.panelId);
    useWindowStore.getState().focus(inAWindow.windowId);
    return inAWindow.tabId;
  }
  showProjectWorkspace(projectName);
  const tabId = usePanelStore.getState().openTab({
    type: "editor",
    title: basename(filePath),
    projectId: projectName,
    closable: true,
    // `fromCard`: the text was written by a manager AI, so the editor previews it held (see markdown-preview.tsx).
    metadata: { filePath, ...(projectName ? { projectName } : {}), fromCard: true },
  });
  return tabId ?? "";
}

/** A floating window's editor tab already showing this file. */
function tabInWindow(filePath: string, projectName: string | null) {
  for (const [panelId, panel] of Object.entries(usePanelStore.getState().panels)) {
    const windowId = windowIdFromPanelId(panelId);
    if (!windowId || !useWindowStore.getState().windows[windowId]) continue;
    const tab = panel.tabs.find((t) => isTabForFile(t, filePath, projectName));
    if (tab) return { tabId: tab.id, panelId, windowId };
  }
  return null;
}
