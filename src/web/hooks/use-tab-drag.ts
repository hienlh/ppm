import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import { usePanelStore } from "@/stores/panel-store";
import { panelInsertIndex, tabDropSlot } from "@/lib/tab-drop-slot";

export const TAB_DRAG_TYPE = "application/ppm-tab";

export interface DragPayload {
  tabId: string;
  panelId: string;
}

export interface TabDropLine {
  panelId: string;
  tabId: string;
  side: "before" | "after";
}

// ---------------------------------------------------------------------------
// Global drag state — lets overlays know a tab drag is in progress
// ---------------------------------------------------------------------------
let _dragging = false;
/** The dragged tab. A dragover cannot read the drag's data, so it is kept here too. */
let _dragged: DragPayload | null = null;
let _line: TabDropLine | null = null;
const _listeners = new Set<() => void>();
const emit = () => _listeners.forEach((fn) => fn());
const subscribe = (cb: () => void) => { _listeners.add(cb); return () => { _listeners.delete(cb); }; };

export function setDragged(payload: DragPayload) {
  _dragged = payload;
}

export function setDragging(v: boolean) {
  if (!v) {
    _dragged = null;
    setDropLine(null);
  }
  if (_dragging === v) return;
  _dragging = v;
  emit();
}

export function useIsDraggingTab(): boolean {
  return useSyncExternalStore(subscribe, () => _dragging);
}

export function useDraggedTabId(): string | null {
  return useSyncExternalStore(subscribe, () => (_dragging ? _dragged?.tabId ?? null : null));
}

/** The drop line in this panel's bar, if the drag is over it. */
export function useTabDropLine(panelId: string): TabDropLine | null {
  return useSyncExternalStore(subscribe, () => (_line?.panelId === panelId ? _line : null));
}

export function setDropLine(line: TabDropLine | null) {
  if (line?.panelId === _line?.panelId && line?.tabId === _line?.tabId && line?.side === _line?.side) return;
  _line = line;
  emit();
}

/** Call from any drop handler to clear global drag state */
export function clearDragging() {
  setDragging(false);
}

// ---------------------------------------------------------------------------
// The bar under the pointer
// ---------------------------------------------------------------------------

/** Where a tab dropped at (`x`, `y`) on this bar would land; null when it would not move. */
function dropAt(bar: HTMLElement, x: number, y: number, dragged: DragPayload | null) {
  const panelId = bar.dataset.tabBar!;
  const panels = usePanelStore.getState().panels;
  const all = panels[panelId]?.tabs ?? [];
  const shown = [...bar.querySelectorAll<HTMLElement>("[data-tab-id]")];
  const ids = shown.map((el) => el.dataset.tabId!);
  const boxes = shown.map((el, i) => {
    const { left, right, top, bottom } = el.getBoundingClientRect();
    return { left, right, top, bottom, pinned: !!all.find((t) => t.id === ids[i])?.pinned };
  });
  const source = dragged && panels[dragged.panelId]?.tabs.find((t) => t.id === dragged.tabId);
  const from = dragged?.panelId === panelId ? ids.indexOf(dragged.tabId) : -1;
  const at = tabDropSlot(x, y, boxes, { from, pinned: !!source?.pinned });
  if (!at) return null;
  return {
    line: at.anchor < 0 ? null : { panelId, tabId: ids[at.anchor]!, side: at.side },
    index: panelInsertIndex(all.map((t) => t.id), ids, at.slot),
  };
}

const EDGE_PX = 48;
const SCROLL_PX = 12;

/** Shows the line for a drag over this bar, and scrolls a strip that overflows when near its edge. */
export function dragOverTabBar(bar: HTMLElement, x: number, y: number) {
  const strip = bar.querySelector<HTMLElement>("[data-tab-strip]");
  if (strip && strip.scrollWidth > strip.clientWidth) {
    const { left, right } = strip.getBoundingClientRect();
    if (x < left + EDGE_PX) strip.scrollLeft -= SCROLL_PX;
    else if (x > right - EDGE_PX) strip.scrollLeft += SCROLL_PX;
  }
  setDropLine(dropAt(bar, x, y, _dragged)?.line ?? null);
}

/** Puts the dragged tab where the pointer is on this bar. */
export function dropOnTabBar(bar: HTMLElement, x: number, y: number, payload: DragPayload) {
  const panelId = bar.dataset.tabBar!;
  const at = dropAt(bar, x, y, payload);
  if (!at) return;
  const store = usePanelStore.getState();
  if (payload.panelId !== panelId) {
    store.moveTab(payload.tabId, payload.panelId, panelId, at.index);
    return;
  }
  const from = store.panels[panelId]?.tabs.findIndex((t) => t.id === payload.tabId) ?? -1;
  // `reorderTab` takes the tab's final index, which is one less once it has left a place before it.
  if (from >= 0) store.reorderTab(payload.tabId, panelId, at.index > from ? at.index - 1 : at.index);
}

// ---------------------------------------------------------------------------
// Hook for tab bar DnD
// ---------------------------------------------------------------------------
export function useTabDrag(panelId: string) {
  const dropLine = useTabDropLine(panelId);
  const draggedTabId = useDraggedTabId();
  const frame = useRef(0);

  const handleDragStart = useCallback(
    (e: React.DragEvent, tabId: string) => {
      const payload: DragPayload = { tabId, panelId };
      e.dataTransfer.setData(TAB_DRAG_TYPE, JSON.stringify(payload));
      e.dataTransfer.effectAllowed = "move";
      setDragged(payload);
      // Delay so browser captures the drag image first
      frame.current = requestAnimationFrame(() => setDragging(true));
    },
    [panelId],
  );

  const handleDragOver = useCallback((e: React.DragEvent) => {
    if (!e.dataTransfer.types.includes(TAB_DRAG_TYPE)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    dragOverTabBar(e.currentTarget as HTMLElement, e.clientX, e.clientY);
  }, []);

  const handleDragLeave = useCallback((e: React.DragEvent) => {
    // Also what Escape sends the bar under the pointer.
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setDropLine(null);
  }, []);

  const handleDrop = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    const raw = e.dataTransfer.getData(TAB_DRAG_TYPE);
    if (raw) {
      try {
        dropOnTabBar(e.currentTarget as HTMLElement, e.clientX, e.clientY, JSON.parse(raw) as DragPayload);
      } catch { /* ignore */ }
    }
    setDragging(false);
  }, []);

  const handleDragEnd = useCallback(() => {
    cancelAnimationFrame(frame.current);
    setDragging(false);
  }, []);

  useEffect(() => () => cancelAnimationFrame(frame.current), []);

  return { dropLine, draggedTabId, handleDragStart, handleDragOver, handleDragLeave, handleDrop, handleDragEnd };
}
