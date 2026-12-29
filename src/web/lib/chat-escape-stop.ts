import { useEffect, useRef, type RefObject } from "react";
import { ownsGlobalShortcut } from "@/lib/owns-global-shortcut";
import { useSettingsStore } from "@/stores/settings-store";

/** Marks the composer's textareas: the one text field where Escape may stop the turn. */
export const CHAT_COMPOSER_ATTR = "data-chat-composer";

/**
 * Anything open over the chat that Escape should close instead: a menu, a picker, a popover, a
 * sheet or a dialog. Several of PPM's own menus close on Escape without `preventDefault`, so the
 * press alone cannot tell they used it.
 */
const OVERLAY_SELECTOR = [
  "[data-radix-popper-content-wrapper]",
  "[role=dialog]",
  "[role=alertdialog]",
  "[role=listbox]",
  "[role=menu]",
  "[data-footer-popover]",
].join(", ");

export interface EscapeStopInput {
  key: string;
  defaultPrevented: boolean;
  isComposing: boolean;
  modifiers: boolean;
  enabled: boolean;
  isStreaming: boolean;
  /** This chat is the active tab of the focused panel. */
  owns: boolean;
  /** Focus is on the page itself or in this chat's composer. */
  focusFree: boolean;
  overlayOpen: boolean;
}

/**
 * Whether an Escape press stops this chat's running turn. Something that used the press first
 * (a picker, a recording, a menu) keeps it; so does focus in any other text field, where Escape
 * already means "cancel this edit".
 */
export function escapeStopsTurnNow(i: EscapeStopInput): boolean {
  if (i.key !== "Escape" || i.defaultPrevented || i.isComposing || i.modifiers) return false;
  return i.enabled && i.isStreaming && i.owns && i.focusFree && !i.overlayOpen;
}

/** Focus on the page itself, or in a composer textarea inside `root`. */
export function focusIsFree(root: HTMLElement, active: Element | null): boolean {
  if (!active || active === active.ownerDocument?.body) return true;
  return active.hasAttribute(CHAT_COMPOSER_ATTR) && root.contains(active);
}

function overlayOpen(doc: Document): boolean {
  for (const el of doc.querySelectorAll<HTMLElement>(OVERLAY_SELECTOR)) {
    // A closed Radix dialog stays in the DOM, and so does a listbox in a parked tab (every
    // tab stays mounted), hidden by `display: none` or by `visibility`.
    if (el.getAttribute("data-state") === "closed") continue;
    if (typeof el.checkVisibility === "function" && !el.checkVisibility({ visibilityProperty: true })) continue;
    return true;
  }
  return false;
}

/**
 * Escape stops the turn of the chat `root` belongs to (Settings → General → "Escape stops the AI").
 * Listens on the document in the bubble phase, so the pickers and the recording bar, which take
 * Escape in the capture phase, always come first.
 */
export function useEscapeStopsTurn(root: RefObject<HTMLElement | null>, isStreaming: boolean, onStop: () => void): void {
  const live = useRef({ isStreaming, onStop });
  live.current = { isStreaming, onStop };

  useEffect(() => {
    const doc = root.current?.ownerDocument ?? document;
    const onKey = (e: KeyboardEvent) => {
      const el = root.current;
      if (!el || e.key !== "Escape") return;
      const { isStreaming: streaming, onStop: stop } = live.current;
      // Read at the key press: the switch can change in another tab of Settings with no re-render here.
      const on = useSettingsStore.getState().escapeStopsTurn;
      const go = escapeStopsTurnNow({
        key: e.key,
        defaultPrevented: e.defaultPrevented,
        isComposing: e.isComposing,
        modifiers: e.ctrlKey || e.metaKey || e.altKey || e.shiftKey,
        enabled: on,
        isStreaming: streaming,
        owns: ownsGlobalShortcut(el),
        focusFree: focusIsFree(el, doc.activeElement),
        overlayOpen: overlayOpen(doc),
      });
      if (!go) return;
      e.preventDefault();
      stop();
    };
    doc.addEventListener("keydown", onKey);
    return () => doc.removeEventListener("keydown", onKey);
  }, [root]);
}
