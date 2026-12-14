import { AssistantWaitingCounts } from "./waiting-counts";
/**
 * The PPM Assistant's side panel on a desktop: a column on the right of the app shell, beside the
 * editor area, never over it. It draws the Assistant's `tab-host` window (marked `assistantDock`,
 * see `lib/assistant-dock-window.ts`) in place of the floating window layer, by publishing that
 * window panel's TabPool slot, so the chat moves in without remounting.
 *
 * Shown, it is a resizable column a third as wide as the row it shares with the editor area
 * (three equal columns once the editor splits in two) until the user drags its left edge;
 * a dragged width is kept in the window's payload, which is this device's own. Hidden (the
 * window's `minimized` state, Ctrl+J), it leaves a 36px strip with the waiting count and a red
 * dot while an urgent card waits. Nothing is drawn on a phone, where the Assistant is a tab, nor
 * when there is no side panel (the Assistant closed, or kept in the grid).
 */
import { useCallback, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { Bot } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { windowPanelId } from "@/stores/panel-utils";
import { registerPanelSlot } from "@/components/layout/tab-pool-registry";
import { useWindowStore, type WindowRuntimeState } from "@/components/floating-window/window-store";
import { useAssistantWaitingTotal } from "@/stores/assistant-waiting-store";
import { useOpenCards } from "@/stores/assistant-open-cards-store";
import { useKeybindingsStore } from "@/stores/keybindings-store";
import { formatShortcut } from "@/lib/commands/format-shortcut";
import { ASSISTANT_DOCK_WIDTH_KEY, DOCK_STRIP_WIDTH, clampDockWidth, findAssistantDockWindow } from "@/lib/assistant-dock-window";
import { toggleAssistant } from "./open-assistant";
import { HEAD_HEIGHT } from "./assistant-head";

export function AssistantSideDock() {
  const isMobile = useIsMobile();
  const dock = useWindowStore((s) => findAssistantDockWindow(s.windows));
  if (isMobile || !dock) return null;
  return dock.state === "minimized" ? <DockStrip /> : <DockPanel win={dock} />;
}

function useToggleLabel(action: "Show" | "Hide"): string {
  const key = useKeybindingsStore((s) => s.getBinding("open-assistant"));
  return key ? `${action} the Assistant (${formatShortcut(key)})` : `${action} the Assistant`;
}

function DockPanel({ win }: { win: WindowRuntimeState }) {
  const asideRef = useRef<HTMLElement>(null);
  // The width the editor area and the panel share: a panel never dragged is a third of it, and the
  // clamp keeps the editor's minimum of it. Their sum does not move when the panel does, so
  // following it cannot feed back; it does move when the sidebar opens or closes.
  const [rowWidth, setRowWidth] = useState(0);
  // The window's width: the cap is half of it. Read at once, so before the row is measured the
  // default is a third of the window rather than the fixed fallback.
  const [viewportWidth, setViewportWidth] = useState(() => window.innerWidth);
  const [dragWidth, setDragWidth] = useState<number | null>(null);
  const width = clampDockWidth(dragWidth ?? win.payload?.[ASSISTANT_DOCK_WIDTH_KEY], rowWidth, viewportWidth);

  useLayoutEffect(() => {
    const aside = asideRef.current;
    const editorArea = aside?.previousElementSibling as HTMLElement | null;
    if (!aside || !editorArea) return;
    const measure = () => {
      setRowWidth(editorArea.offsetWidth + aside.offsetWidth);
      setViewportWidth(window.innerWidth);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(editorArea);
    observer.observe(aside);
    window.addEventListener("resize", measure);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, []);

  const slotRef = useCallback((el: HTMLDivElement | null) => registerPanelSlot(windowPanelId(win.id), el), [win.id]);

  // Dragging the left edge: a wider panel as the pointer moves left. The pointer is captured so a
  // chat, an editor or an iframe under it cannot take the drag; the width is saved once, on release.
  const onResizeStart = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const handle = e.currentTarget;
    handle.setPointerCapture(e.pointerId);
    const startX = e.clientX;
    const startWidth = width;
    let latest = startWidth;
    const onMove = (ev: PointerEvent) => {
      latest = clampDockWidth(startWidth + (startX - ev.clientX), rowWidth, viewportWidth);
      setDragWidth(latest);
    };
    const onUp = () => {
      handle.removeEventListener("pointermove", onMove);
      handle.removeEventListener("pointerup", onUp);
      handle.removeEventListener("pointercancel", onUp);
      // A press that never moved saves nothing: the width it would save is only the clamped one.
      if (latest !== startWidth) useWindowStore.getState().setPayload(win.id, { [ASSISTANT_DOCK_WIDTH_KEY]: latest });
      setDragWidth(null);
    };
    handle.addEventListener("pointermove", onMove);
    handle.addEventListener("pointerup", onUp);
    handle.addEventListener("pointercancel", onUp);
  };

  return (
    <aside
      ref={asideRef}
      aria-label="PPM Assistant"
      className="relative flex shrink-0 flex-col border-l border-border bg-panel"
      style={{ width }}
      data-assistant-dock=""
    >
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the Assistant"
        title="Drag to resize"
        onPointerDown={onResizeStart}
        className={cn(
          "absolute inset-y-0 -left-[3px] z-10 w-1.5 cursor-col-resize transition-colors hover:bg-primary/30",
          dragWidth !== null && "bg-primary/50",
        )}
        data-assistant-dock-resize=""
      />
      {/* Always mounted while the panel shows: the slot holds the reparented tab. */}
      <div ref={slotRef} className="relative min-h-0 flex-1" data-assistant-dock-slot="" />
    </aside>
  );
}

function DockStrip() {
  const waiting = useAssistantWaitingTotal();
  const urgent = useOpenCards()?.some((c) => c.kind === "urgent" && c.status === "open") ?? false;
  const label = useToggleLabel("Show");
  return (
    <aside
      aria-label="PPM Assistant, hidden"
      className="flex shrink-0 flex-col items-center gap-2 border-l border-border bg-rail"
      style={{ width: DOCK_STRIP_WIDTH }}
      data-assistant-dock-strip=""
    >
      {/* Head-tall, so the tab bar's line runs on across the strip as it does across the panel. */}
      <div className={cn("grid w-full shrink-0 place-items-center border-b border-border", HEAD_HEIGHT)} data-assistant-dock-strip-head="">
        <button
          type="button"
          onClick={() => toggleAssistant()}
          aria-label={waiting ? `${label} · ${waiting} waiting` : label}
          title={waiting ? `${label} · ${waiting} waiting` : label}
          className="relative grid size-6 place-items-center rounded-md text-primary hover:bg-surface-elevated"
          data-assistant-dock-show=""
        >
          <Bot className="size-4" />
          {waiting > 0 && (
            <span
              className="absolute -right-2 -top-1.5 grid h-4 min-w-4 place-items-center rounded-full bg-surface px-1 text-[10px] font-semibold leading-none text-white shadow-[0_0_0_1.5px_var(--rail)]"
              data-assistant-dock-count=""
            >
              <AssistantWaitingCounts />
            </span>
          )}
        </button>
      </div>
      {urgent && <span role="img" aria-label="An urgent card waits" className="size-2 rounded-full bg-error" data-assistant-dock-urgent="" />}
    </aside>
  );
}
