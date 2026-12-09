/**
 * The desktop chart's canvas: the tree on a surface that pans (drag the background, or scroll)
 * and zooms (the buttons, or ctrl/cmd + wheel, around the pointer). It fits the whole tree in
 * view when it opens and whenever `fitKey` changes (another project chosen), never on a plain
 * refresh, so a change arriving from elsewhere does not pull the chart out from under the reader.
 */
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { Maximize, ZoomIn, ZoomOut } from "@/lib/icons";
import { ICON_BUTTON } from "@/components/schedules/schedules-ui";
import {
  fitTransform, panBy, wheelFactor, zoomAt, ZOOM_STEP, type CanvasTransform,
} from "@/lib/org/org-canvas-math";
import { OrgTreeView, type NodeDragProps } from "./org-tree-view";
import type { OrgNode, OrgTreeModel } from "@/lib/org/org-tree";

export function OrgTreeCanvas({ model, openChats, onToggleChats, selectedId, onSelect, fitKey, dragPropsFor }: {
  model: OrgTreeModel;
  openChats: ReadonlySet<string>;
  onToggleChats: (id: string) => void;
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  fitKey: string;
  dragPropsFor?: (node: OrgNode) => NodeDragProps | undefined;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [t, setT] = useState<CanvasTransform>({ x: 0, y: 0, scale: 1 });
  const fittedFor = useRef<string | null>(null);
  /** The last fit ran while the canvas had no size (opened or restored minimised): do it again at its first size. */
  const fitWasEmpty = useRef(false);

  const fit = useCallback(() => {
    const v = viewport.current;
    const c = content.current;
    if (!v || !c) return;
    fitWasEmpty.current = v.clientWidth === 0 || v.clientHeight === 0 || c.offsetWidth === 0;
    setT(fitTransform({ w: c.offsetWidth, h: c.offsetHeight }, { w: v.clientWidth, h: v.clientHeight }));
  }, []);

  // Fit once the tree has laid out (and again for a new `fitKey`), before the first paint of it.
  useLayoutEffect(() => {
    if (fittedFor.current === fitKey) return;
    fittedFor.current = fitKey;
    fit();
  }, [fitKey, fit]);

  useEffect(() => {
    const el = viewport.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => { if (fitWasEmpty.current && el.clientWidth > 0 && el.clientHeight > 0) fit(); });
    observer.observe(el);
    return () => observer.disconnect();
  }, [fit]);

  // A wheel needs a non-passive listener: React's `onWheel` cannot cancel the browser's page zoom.
  useEffect(() => {
    const el = viewport.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      if (e.ctrlKey || e.metaKey) {
        const box = el.getBoundingClientRect();
        setT((cur) => zoomAt(cur, wheelFactor(e.deltaY), { x: e.clientX - box.left, y: e.clientY - box.top }));
      } else {
        setT((cur) => panBy(cur, -e.deltaX, -e.deltaY));
      }
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, []);

  const drag = useRef<{ x: number; y: number; moved: boolean } | null>(null);
  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("[data-org-node], [data-org-controls], [data-org-chats-pill]")) return;
    drag.current = { x: e.clientX, y: e.clientY, moved: false };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    const dx = e.clientX - d.x;
    const dy = e.clientY - d.y;
    if (!d.moved && Math.abs(dx) + Math.abs(dy) < 4) return;
    d.moved = true;
    d.x = e.clientX;
    d.y = e.clientY;
    setT((cur) => panBy(cur, dx, dy));
  };
  const onPointerUp = () => {
    // A press that did not move is a click on the background: it clears the selection.
    if (drag.current && !drag.current.moved) onSelect(null);
    drag.current = null;
  };

  const zoomFromCenter = (factor: number) => {
    const v = viewport.current;
    if (v) setT((cur) => zoomAt(cur, factor, { x: v.clientWidth / 2, y: v.clientHeight / 2 }));
  };

  return (
    <div
      ref={viewport}
      data-org-canvas=""
      data-org-scale={t.scale.toFixed(2)}
      className="relative min-h-0 min-w-0 flex-1 cursor-grab touch-none overflow-hidden bg-bg active:cursor-grabbing"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={() => { drag.current = null; }}
    >
      <div
        ref={content}
        className="absolute left-0 top-0 w-max origin-top-left p-1"
        style={{ transform: `translate(${t.x}px, ${t.y}px) scale(${t.scale})` }}
      >
        <OrgTreeView model={model} openChats={openChats} onToggleChats={onToggleChats} selectedId={selectedId} onSelect={onSelect} dragPropsFor={dragPropsFor} />
      </div>
      <div data-org-controls="" className="absolute bottom-3 right-3 flex items-center gap-0.5 rounded-full border border-border bg-panel px-1 py-0.5 shadow-sm">
        <button type="button" className={ICON_BUTTON} aria-label="Zoom out" onClick={() => zoomFromCenter(1 / ZOOM_STEP)}><ZoomOut /></button>
        <span data-org-zoom="" className="w-9 text-center text-[10.5px] tabular-nums text-text-2">{Math.round(t.scale * 100)}%</span>
        <button type="button" className={ICON_BUTTON} aria-label="Zoom in" onClick={() => zoomFromCenter(ZOOM_STEP)}><ZoomIn /></button>
        <button type="button" className={ICON_BUTTON} aria-label="Fit to screen" onClick={fit}><Maximize /></button>
      </div>
    </div>
  );
}
