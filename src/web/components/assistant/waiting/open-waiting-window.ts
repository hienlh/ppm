import { usePanelStore } from "@/stores/panel-store";
import { patchTabMetadata } from "@/lib/patch-tab-metadata";
import { isWindowPanelId, windowIdFromPanelId } from "@/stores/panel-utils";
import { useWindowStore } from "@/components/floating-window/window-store";
import type { WaitingTarget } from "./window-model";

/** A single project-independent tab; native tab-host windows provide docking/resizing. */
export function openWaitingWindow(target: WaitingTarget = {}): string {
  const store = usePanelStore.getState();
  const existing = store.getPanelForTab("waiting");
  const metadata = { waitingProject: target.project ?? null, waitingKind: target.kind ?? null, waitingCard: target.card ?? null, waitingRequest: Date.now() };
  const id = store.openTab({ type: "waiting", title: "Waiting on you", projectId: null, closable: true, metadata });
  patchTabMetadata(id, metadata);
  const panel = usePanelStore.getState().getPanelForTab(id);
  if (panel && isWindowPanelId(panel.id)) {
    const windowId = windowIdFromPanelId(panel.id);
    if (windowId && store.isMobile()) store.redockFromWindow(windowId);
    else if (windowId) useWindowStore.getState().focus(windowId);
  }
  else if (!existing && panel && !store.isMobile()) {
    const width = Math.min(1120, window.innerWidth - 48), height = Math.min(800, window.innerHeight - 64);
    store.popOutTab(id, panel.id, { rect: { x: (window.innerWidth - width) / 2, y: 32, w: width, h: height } });
  }
  return id;
}
