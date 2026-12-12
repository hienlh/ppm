import { useEffect, useRef, useState, type ReactNode } from "react";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { useVisualViewport } from "@/hooks/use-visual-viewport";

export function findTourTarget(target: string): HTMLElement | undefined {
  return Array.from(document.querySelectorAll<HTMLElement>(`[data-onboarding="${target}"]`))
    .find((node) => node.getClientRects().length > 0 && node.getBoundingClientRect().width > 0);
}

/**
 * Where the Assistant's side panel (or the strip it leaves when hidden) starts on a desktop, in
 * viewport pixels from the left; null when there is none. The panel is a column beside the editor,
 * so a card pinned to the screen's right edge would sit on top of it and its buttons.
 */
function useAssistantPanelEdge(mobile: boolean): number | null {
  const [edge, setEdge] = useState<number | null>(null);
  useEffect(() => {
    if (mobile) { setEdge(null); return; }
    const measure = () => {
      const panel = document.querySelector<HTMLElement>("aside[data-assistant-dock], aside[data-assistant-dock-strip]");
      const box = panel?.getBoundingClientRect();
      setEdge(box && box.width > 0 ? Math.round(box.left) : null);
    };
    measure();
    // The panel opens, hides and is resized without a window resize, so it is polled like the target.
    const timer = window.setInterval(measure, 500);
    window.addEventListener("resize", measure);
    return () => { clearInterval(timer); window.removeEventListener("resize", measure); };
  }, [mobile]);
  return edge;
}

/** Nonmodal: the real app stays interactive throughout a guided action. */
export function OnboardingHint({ target, children, collapsed }: { target?: string; children: ReactNode; collapsed: boolean }) {
  const mobile = useIsMobile();
  const panelEdge = useAssistantPanelEdge(mobile);
  const viewport = useVisualViewport(mobile);
  const [rect, setRect] = useState<DOMRect | null>(null);
  const card = useRef<HTMLElement>(null);
  const [height, setHeight] = useState(360);
  useEffect(() => {
    if (!card.current) return;
    const observer = new ResizeObserver(() => setHeight(card.current?.getBoundingClientRect().height ?? 360));
    observer.observe(card.current);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    if (!target || collapsed) { setRect(null); return; }
    const measure = () => setRect(findTourTarget(target)?.getBoundingClientRect() ?? null);
    measure();
    const timer = window.setInterval(measure, 500);
    window.addEventListener("resize", measure);
    window.addEventListener("scroll", measure, true);
    return () => { clearInterval(timer); window.removeEventListener("resize", measure); window.removeEventListener("scroll", measure, true); };
  }, [target, collapsed]);
  // The usable right edge: the screen's, or where the Assistant's side panel starts.
  const edge = panelEdge ?? window.innerWidth;
  const left = !mobile && rect && rect.right + 380 < edge ? rect.right + 12 : undefined;
  const right = mobile || left !== undefined ? undefined : window.innerWidth - edge + 20;
  const top = collapsed ? 48 : !mobile && rect
    ? Math.max(16, Math.min(left !== undefined ? rect.top : rect.top - height - 12, window.innerHeight - height - 44)) : undefined;
  return <>
    {rect && !mobile && !collapsed && <div aria-hidden className="fixed pointer-events-none z-[59] rounded-md border-2 border-primary" style={{ left: rect.left, top: rect.top, width: rect.width, height: rect.height }} />}
    <aside ref={card} aria-label="PPM guided tour" className="fixed z-[60] overflow-x-hidden rounded-xl border border-border bg-background text-foreground shadow-xl"
      style={{ width: mobile ? "calc(100% - 24px)" : 352, maxWidth: "calc(100vw - 24px)", left: mobile ? 12 : left, right,
        top, bottom: top !== undefined ? undefined : mobile ? (viewport?.keyboardInset ?? 0) + 60 : 44, maxHeight: mobile ? "min(48dvh, 370px)" : "calc(100dvh - 80px)", overflowY: "auto" }}>
      {children}
    </aside>
  </>;
}
