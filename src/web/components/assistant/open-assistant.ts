/**
 * Opening the PPM Assistant on whichever presentation the device has.
 *
 * The Assistant is one tab (`type: "assistant"`), never a window kind of its own. On a desktop
 * it lives in the side panel on the right: a `tab-host` window marked `assistantDock`, which the
 * app shell draws as a column (`AssistantSideDock`, `lib/assistant-dock-window.ts`) instead of a
 * floating window. A user who moved it into the grid keeps it there (`placement: "grid"`, per
 * device). Below `md` — where the window layer does not render — it simply stays a tab. Being a
 * tab is what lets everything that asks "which tab shows this session?" (`tabSessionId`) find it.
 *
 * The tab belongs to no project (`projectId: null`), so the panel store brings it onto the
 * grid that is on screen rather than focusing it inside another project's hidden grid. Its
 * chat runs in the virtual `__assistant__` project, which only the metadata names.
 *
 * A plain function (the shape `openSettings` uses) so the command palette, a keybinding and
 * a notification can all reach it.
 */
import { usePanelStore } from "@/stores/panel-store";
import { isWindowPanelId, windowIdFromPanelId } from "@/stores/panel-utils";
import { frontWindowId, useWindowStore } from "@/components/floating-window/window-store";
import {
  ASSISTANT_DOCK_KEY, decideAssistantToggle, findAssistantDockWindow, isAssistantDockWindow,
  readAssistantPlacement, writeAssistantPlacement,
} from "@/lib/assistant-dock-window";
import { clampRect, type Bounds, type Rect } from "@/components/floating-window/window-geometry";
import { currentTabMetadata, patchTabMetadata } from "@/lib/patch-tab-metadata";
import { ASSISTANT_PROJECT_NAME } from "../../../shared/assistant-project";

/** The Assistant's one tab id (`deriveTabId("assistant")`). */
export const ASSISTANT_TAB_ID = "assistant";
export const ASSISTANT_TAB_TITLE = "PPM Assistant";

export interface OpenAssistantInput {
  /** Show this session (a notification, a history entry) instead of the one already open. */
  sessionId?: string;
  providerId?: string;
}

export function openAssistant(input: OpenAssistantInput = {}): string {
  const { sessionId, providerId } = input;
  const wasOpen = Boolean(usePanelStore.getState().getPanelForTab(ASSISTANT_TAB_ID));
  const id = usePanelStore.getState().openTab({
    type: "assistant",
    title: ASSISTANT_TAB_TITLE,
    projectId: null,
    closable: true,
    metadata: {
      projectName: ASSISTANT_PROJECT_NAME,
      ...(sessionId && { sessionId }),
      ...(providerId && { providerId }),
    },
  });
  if (!id) return id;
  showInWindow(id);

  // An open Assistant was focused as it is; switching it to the requested session is a
  // remount of its chat, which the epoch drives.
  const current = currentTabMetadata(id);
  if (wasOpen && sessionId && current?.sessionId !== sessionId) {
    patchTabMetadata(id, {
      sessionId,
      // Unknown is left unknown: the open session's provider may not be this one's, and the
      // Assistant looks it up in its list (see `AssistantBody`).
      providerId: providerId || undefined,
      pendingMessage: undefined,
      clearedFrom: undefined,
      assistantChatEpoch: nextAssistantChatEpoch(current),
    });
  }
  return id;
}

/** What an Assistant chat always runs with: the server asks before every change regardless. */
export const ASSISTANT_PERMISSION = { permissionMode: "default", permissionModeSource: "user" } as const;

/**
 * A blank chat on `providerId` in the Assistant (Settings' "New session"). Its first message
 * creates the session, which is a one-off unless no main session exists yet.
 */
export function openAssistantNewSession(providerId: string): void {
  const id = openAssistant({ providerId });
  if (!id) return;
  patchTabMetadata(id, {
    sessionId: undefined,
    providerId,
    pendingMessage: undefined,
    clearedFrom: undefined,
    ...ASSISTANT_PERMISSION,
    projectName: ASSISTANT_PROJECT_NAME,
    assistantChatEpoch: nextAssistantChatEpoch(currentTabMetadata(id)),
  });
}

/** The epoch after the one `metadata` carries; the Assistant keys its chat on it. */
export function nextAssistantChatEpoch(metadata: Record<string, unknown> | undefined): number {
  const epoch = metadata?.assistantChatEpoch;
  return (typeof epoch === "number" && Number.isFinite(epoch) ? epoch : 0) + 1;
}

/**
 * Put the Assistant on screen. In a window (the side panel, or a floating one the user popped
 * out): that window comes forward, out of hiding if it was hidden. In the grid: it stays there
 * if the user keeps it there; otherwise (just opened, or back from a phone-sized layout, which
 * hands every window's tab to the grid) it moves into the side panel.
 * A phone has no windows and `popOutTab` refuses there, as it does at the window cap.
 */
function showInWindow(tabId: string): void {
  const panelId = usePanelStore.getState().getPanelForTab(tabId)?.id;
  if (!panelId) return;
  const windowId = windowIdFromPanelId(panelId);
  if (windowId) {
    useWindowStore.getState().focus(windowId);
    return;
  }
  if (readAssistantPlacement() === "grid") return;
  dockAssistant(tabId, panelId);
}

/** Move the Assistant's tab from `panelId` into a new side panel. */
function dockAssistant(tabId: string, panelId: string): boolean {
  const rect = assistantSpawnRect(useWindowStore.getState().bounds);
  return !!usePanelStore.getState().popOutTab(tabId, panelId, {
    closeTabsOnClose: true,
    rect,
    payload: { [ASSISTANT_DOCK_KEY]: true },
  });
}

/** A portrait window, top-right, so the code on the left stays readable. */
const ASSISTANT_WINDOW = { w: 470, h: 620, margin: 16, right: 28 };

export function assistantSpawnRect(bounds: Bounds): Rect {
  const w = Math.min(ASSISTANT_WINDOW.w, bounds.w - ASSISTANT_WINDOW.margin * 2);
  const h = Math.min(ASSISTANT_WINDOW.h, bounds.h - ASSISTANT_WINDOW.margin * 2);
  return clampRect({ x: bounds.w - ASSISTANT_WINDOW.right - w, y: ASSISTANT_WINDOW.margin, w, h }, bounds);
}

/** The Assistant's window, when it is in one. */
export function assistantWindowId(): string | null {
  const panelId = usePanelStore.getState().getPanelForTab(ASSISTANT_TAB_ID)?.id;
  return panelId ? windowIdFromPanelId(panelId) : null;
}

/** Where the Assistant's tab is now: the side panel's window, any other window, or a grid panel. */
function whereIsAssistant(): { dockId: string | null; floatingId: string | null; gridPanelId: string | null } {
  const panel = usePanelStore.getState().getPanelForTab(ASSISTANT_TAB_ID);
  const windowId = panel ? windowIdFromPanelId(panel.id) : null;
  const win = windowId ? useWindowStore.getState().windows[windowId] : undefined;
  return {
    dockId: windowId && isAssistantDockWindow(win) ? windowId : null,
    floatingId: windowId && !isAssistantDockWindow(win) ? windowId : null,
    gridPanelId: panel && !isWindowPanelId(panel.id) ? panel.id : null,
  };
}

/** What had focus before a keyboard toggle showed the panel; given back when it hides again. */
let focusBeforeShow: HTMLElement | null = null;

/**
 * The rail button, the hidden panel's strip and Ctrl+J. The side panel shows or hides; a grid tab
 * comes forward (or moves into the panel, if that is where the user keeps it); a floating window
 * the user popped out keeps its old behaviour (in front: minimize, else come forward). With
 * `focusComposer` (the keyboard), the cursor lands in the Assistant's message box.
 */
export function toggleAssistant(options: { focusComposer?: boolean } = {}): void {
  const { focusComposer = false } = options;
  const where = whereIsAssistant();
  const windows = useWindowStore.getState();

  if (where.floatingId) {
    const win = windows.windows[where.floatingId];
    if (win && win.state !== "minimized" && frontWindowId(windows.windows) === win.id) {
      windows.setState(win.id, "minimized");
      return;
    }
    openAssistant();
    if (focusComposer) focusAssistantComposer();
    return;
  }

  const dock = where.dockId ? windows.windows[where.dockId] : undefined;
  const action = decideAssistantToggle({
    mobile: usePanelStore.getState().isMobile(),
    dock: !dock ? "none" : dock.state === "minimized" ? "hidden" : "shown",
    inGrid: !!where.gridPanelId,
    placement: readAssistantPlacement(),
  });

  if (action === "hide" && dock) {
    const active = document.activeElement as HTMLElement | null;
    const inside = !!active?.closest?.(`[data-tab-pool-id="${ASSISTANT_TAB_ID}"]`);
    windows.setState(dock.id, "minimized");
    if (inside) {
      active?.blur();
      if (focusBeforeShow?.isConnected) focusBeforeShow.focus({ preventScroll: true });
    }
    focusBeforeShow = null;
    return;
  }

  if (focusComposer) {
    const active = document.activeElement as HTMLElement | null;
    focusBeforeShow = active && active !== document.body ? active : null;
  }
  if (action === "show" && dock) windows.focus(dock.id);
  else if (action === "to-side") moveAssistantToSidePanel();
  else openAssistant();
  if (focusComposer) focusAssistantComposer();
}

/** "Move to editor group": the Assistant leaves the side panel for an ordinary tab in the grid. */
export function moveAssistantToEditorGroup(): void {
  writeAssistantPlacement("grid");
  const dock = findAssistantDockWindow(useWindowStore.getState().windows);
  if (dock) usePanelStore.getState().redockFromWindow(dock.id);
}

/** "Move to side panel": the Assistant leaves the grid for the side panel again. */
export function moveAssistantToSidePanel(): void {
  writeAssistantPlacement("side");
  const where = whereIsAssistant();
  if (where.gridPanelId) {
    dockAssistant(ASSISTANT_TAB_ID, where.gridPanelId);
    return;
  }
  openAssistant();
}

/**
 * Put the cursor in the Assistant's message box once it is on screen. The tab is moved into its
 * slot in a layout effect, so two frames on is when it is laid out and focusable.
 */
export function focusAssistantComposer(): void {
  requestAnimationFrame(() => requestAnimationFrame(() => {
    const boxes = document.querySelectorAll<HTMLTextAreaElement>(`[data-tab-pool-id="${ASSISTANT_TAB_ID}"] textarea[aria-label="Message"]`);
    const visible = [...boxes].find((box) => box.offsetParent !== null);
    visible?.focus({ preventScroll: true });
  }));
}
