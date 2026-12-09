/**
 * While the Console Host's page is shown in a frame, nothing of PPM may paint over it. Chromium's
 * IntersectionObserver v2, which the viewer's click guard relies on, calls a cross-origin frame
 * covered as a whole when anything of the embedding page is drawn over any part of it — the BETA
 * ribbon's corner, a toast, a tooltip, another window — and every click is then held back.
 *
 * For as long as a frame is on screen:
 * - `<html data-console-host-frame>` is set; `globals.css` then keeps the Remote Desktop window
 *   above other windows and, on a phone, hides the BETA ribbon and device badge over the sheet.
 * - Toasts move to a corner clear of the frame (`useToastPositionClearOfConsoleHost`). They are
 *   notifications the person has to see, so they are never hidden wholesale.
 * - Each animation frame, a toast or tooltip that still lands on the frame (a maximized window or
 *   the phone sheet leaves no clear corner) is marked `data-over-console-host`, which hides it
 *   with `visibility` (out of hit testing, keeps its box, so it does not flicker). A hidden toast's
 *   text is handed to `onToastHiddenOverConsoleHost` listeners, which say it on PPM's strip.
 * Menus and popovers the person opens are left alone: they are short-lived and theirs.
 *
 * Frames are counted: the desktop window and the phone sheet could both hold one for a moment.
 */
import { useEffect, useSyncExternalStore, type RefObject } from "react";
import { intersects, toastPositionClearOf, type Box, type ToastPosition } from "./console-host-overlay-placement";

export const CONSOLE_HOST_FRAME_ATTR = "data-console-host-frame";
export const OVER_FRAME_ATTR = "data-over-console-host";
const CANDIDATES = "[data-sonner-toast], [data-radix-popper-content-wrapper]";

export interface HiddenToast { text: string; tone: "info" | "error" }

const frames = new Set<RefObject<Element | null>>();
let loop = 0;
let toastBase: ToastPosition = "bottom-left";
let toastOverride: ToastPosition | null = null;
const positionListeners = new Set<() => void>();
const hiddenListeners = new Set<(toast: HiddenToast) => void>();
const announced = new WeakMap<Element, string>();

function frameBoxes(): Box[] {
  const out: Box[] = [];
  for (const ref of frames) {
    const r = ref.current?.getBoundingClientRect();
    if (r && r.width > 0 && r.height > 0) out.push(r);
  }
  return out;
}

function setToastOverride(next: ToastPosition | null): void {
  if (next === toastOverride) return;
  toastOverride = next;
  for (const l of positionListeners) l();
}

/** Toasts and tooltips only: other popper content (menus, popovers) is opened by the person. */
function guarded(el: Element): boolean {
  return el.hasAttribute("data-sonner-toast") || !!el.querySelector('[data-slot="tooltip-content"]');
}

function announce(toast: Element): void {
  if (toast.getAttribute("data-removed") === "true") return;
  const title = toast.querySelector("[data-title]")?.textContent?.trim() ?? "";
  const description = toast.querySelector("[data-description]")?.textContent?.trim() ?? "";
  const text = [title, description].filter(Boolean).join(": ");
  if (!text || announced.get(toast) === text) return;
  announced.set(toast, text);
  const tone = toast.getAttribute("data-type") === "error" ? "error" : "info";
  for (const l of hiddenListeners) l({ text, tone });
}

function tick(): void {
  loop = 0;
  if (frames.size === 0) return;
  const boxes = frameBoxes();
  const position = toastPositionClearOf(toastBase, boxes, window.innerWidth, window.innerHeight);
  setToastOverride(position === toastBase ? null : position);
  for (const el of document.querySelectorAll(CANDIDATES)) {
    if (!guarded(el)) continue;
    const r = el.getBoundingClientRect();
    const over = r.width > 0 && r.height > 0 && boxes.some((b) => intersects(r, b));
    if (over !== el.hasAttribute(OVER_FRAME_ATTR)) {
      if (over) el.setAttribute(OVER_FRAME_ATTR, "");
      else el.removeAttribute(OVER_FRAME_ATTR);
    }
    if (over && el.hasAttribute("data-sonner-toast")) announce(el);
  }
  loop = requestAnimationFrame(tick);
}

function apply(): void {
  if (typeof document === "undefined") return;
  if (frames.size > 0) {
    document.documentElement.setAttribute(CONSOLE_HOST_FRAME_ATTR, "");
    if (!loop && typeof requestAnimationFrame === "function") loop = requestAnimationFrame(tick);
    return;
  }
  document.documentElement.removeAttribute(CONSOLE_HOST_FRAME_ATTR);
  if (loop) cancelAnimationFrame(loop);
  loop = 0;
  for (const el of document.querySelectorAll(`[${OVER_FRAME_ATTR}]`)) el.removeAttribute(OVER_FRAME_ATTR);
  setToastOverride(null);
}

/** Guards `frame` (the iframe) while `active` is true and the component is mounted. */
export function useConsoleHostFrameMark(active: boolean, frame?: RefObject<Element | null>): void {
  useEffect(() => {
    if (!active) return;
    const ref: RefObject<Element | null> = frame ?? { current: null };
    frames.add(ref);
    apply();
    return () => {
      frames.delete(ref);
      apply();
    };
  }, [active, frame]);
}

/** The toaster's position: `base`, or a corner clear of a framed Console Host page. */
export function useToastPositionClearOfConsoleHost(base: ToastPosition): ToastPosition {
  useEffect(() => { toastBase = base; }, [base]);
  const override = useSyncExternalStore(
    (cb) => { positionListeners.add(cb); return () => positionListeners.delete(cb); },
    () => toastOverride,
    () => null,
  );
  return override ?? base;
}

/** Called with each toast hidden because it would land on the frame (once per text). */
export function onToastHiddenOverConsoleHost(listener: (toast: HiddenToast) => void): () => void {
  hiddenListeners.add(listener);
  return () => { hiddenListeners.delete(listener); };
}

/** For tests. */
export function consoleHostFrameMarkCount(): number {
  return frames.size;
}
