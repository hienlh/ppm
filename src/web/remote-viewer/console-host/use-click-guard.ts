/**
 * Keeps a page that embeds the viewer from tricking someone into clicking the machine: drawing
 * a fake picture over the viewer, or making it see-through, while the real clicks land on a UAC
 * prompt underneath.
 *
 * - Chromium: IntersectionObserver v2 reports whether the viewer is actually *visible* (not
 *   covered, not transparent, not transformed oddly). Input only goes out while it is.
 *   Chromium decides "covered" for a cross-origin frame as a whole: anything of the embedding
 *   page painted over any part of the frame, even a badge in a corner far from the picture,
 *   makes every element inside it not visible. Nothing in here can narrow that, so the page
 *   holding the viewer must keep its own chrome off the frame, and the notice says so.
 *   Clipping by the window is not covering: a frame partly off screen stays visible.
 * - Browsers without it (WebKit): when the console shows a UAC prompt, input waits for one
 *   explicit tap on a confirmation the viewer draws itself, and the confirmation lapses when the
 *   prompt goes away.
 * - Full screen: Keyboard Lock, so Alt+Tab and the Windows key reach the machine instead of the
 *   local desktop. Only where the browser offers it.
 */
import { useEffect, useState } from "react";
import type { SurfaceKind } from "../transport/sealed-channel-format";

export function supportsVisibilityTracking(): boolean {
  return typeof IntersectionObserverEntry !== "undefined" && "isVisible" in IntersectionObserverEntry.prototype;
}

export interface ClickGuard {
  /** Whether input may be sent right now. */
  allowed: boolean;
  /** The viewer is covered or see-through (Chromium only). */
  obscured: boolean;
  /** A UAC prompt is up and this browser cannot prove the viewer is visible: one tap confirms. */
  needsConfirm: boolean;
  confirm: () => void;
}

export function useClickGuard(rootRef: React.RefObject<HTMLElement | null>, surface: SurfaceKind, embedded: boolean): ClickGuard {
  const tracking = supportsVisibilityTracking();
  const [visible, setVisible] = useState(true);
  const [confirmedFor, setConfirmedFor] = useState<SurfaceKind | null>(null);

  useEffect(() => {
    const el = rootRef.current;
    if (!embedded || !tracking || !el) return;
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) setVisible((e as IntersectionObserverEntry & { isVisible?: boolean }).isVisible === true);
      },
      // 0 as well as 1, so a frame moving partly off screen is reported rather than leaving the
      // last state in place. `trackVisibility` needs a delay of at least 100 ms.
      { threshold: [0, 1.0], trackVisibility: true, delay: 100 } as IntersectionObserverInit,
    );
    io.observe(el);
    return () => io.disconnect();
  }, [rootRef, embedded, tracking]);

  // A confirmation is for the prompt it was given on.
  useEffect(() => { if (surface !== confirmedFor) setConfirmedFor(null); }, [surface, confirmedFor]);

  const needsConfirm = embedded && !tracking && surface === "uac" && confirmedFor !== "uac";
  const obscured = embedded && tracking && !visible;
  return { allowed: !obscured && !needsConfirm, obscured, needsConfirm, confirm: () => setConfirmedFor(surface) };
}

/** Keyboard Lock while the viewer is full screen. */
export function useFullscreenKeyboardLock(): void {
  useEffect(() => {
    const kb = (navigator as Navigator & { keyboard?: { lock?: () => Promise<void>; unlock?: () => void } }).keyboard;
    if (!kb?.lock) return;
    const onChange = () => {
      if (document.fullscreenElement) void kb.lock!().catch(() => { /* not allowed here; keys stay local */ });
      else kb.unlock?.();
    };
    document.addEventListener("fullscreenchange", onChange);
    return () => { document.removeEventListener("fullscreenchange", onChange); kb.unlock?.(); };
  }, []);
}
