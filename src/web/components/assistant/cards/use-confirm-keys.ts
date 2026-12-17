/**
 * Keys for an open second step (see `@/lib/confirm-keys`): while the step is on screen, Y confirms and N or Esc cancels, from the
 * capture phase so the window's own keys (Esc leaving a selection, letters pressing buttons) do not also act. Focus moves to the
 * step's box when it opens, never to one of its buttons (Enter on a focused Yes would confirm), and goes back to where it was
 * when the step closes.
 */
import { useEffect, useRef, type RefObject } from "react";
import { confirmKeyAction, isTypingTarget } from "@/lib/confirm-keys";

export function useConfirmKeys({ boxRef, onConfirm, onCancel, buttons = 2, onPress, returnFocusRef }: {
  boxRef: RefObject<HTMLElement | null>;
  /**
   * Where focus goes when the step closes, when the element that had it at the opening is gone or was not one (a button that is
   * disabled while its request runs loses the focus before the question comes back): the button that opened the step.
   */
  returnFocusRef?: RefObject<HTMLElement | null>;
  /** Omitted while the step cannot be answered (an answer is on its way): its key is left alone. */
  onConfirm?: () => void;
  /** Omitted for a step with nothing to cancel. */
  onCancel?: () => void;
  buttons?: number;
  onPress?: (index: number) => void;
}) {
  const latest = useRef({ onConfirm, onCancel, onPress, buttons });
  latest.current = { onConfirm, onCancel, onPress, buttons };
  useEffect(() => {
    const openedAt = Date.now();
    const before = document.activeElement as HTMLElement | null;
    boxRef.current?.focus({ preventScroll: true });
    const onKeyDown = (e: KeyboardEvent) => {
      // Enter with nothing focused in particular (the step's own box, the page) is no answer, and must not reach the window's own
      // Enter (which sends the selected answer): a held or doubled Enter stops here. On a focused button it is that button's own press.
      const tag = (e.target as HTMLElement | null)?.tagName?.toUpperCase();
      if (e.key === "Enter" && !isTypingTarget(e.target) && tag !== "BUTTON" && tag !== "A") { e.preventDefault(); e.stopPropagation(); return; }
      const action = confirmKeyAction(e, { openedAt, now: Date.now(), inField: isTypingTarget(e.target), buttons: latest.current.buttons });
      if (!action) return;
      const run = action.type === "confirm" ? latest.current.onConfirm
        : action.type === "cancel" ? latest.current.onCancel
        : latest.current.onPress ? () => latest.current.onPress!(action.index) : undefined;
      if (!run) return;
      e.preventDefault();
      e.stopPropagation();
      run();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      const active = document.activeElement;
      // Back to where the user was, unless they moved on to something else in the meantime.
      if (active && active !== document.body && !boxRef.current?.contains(active) && active !== boxRef.current) return;
      const target = before && before !== document.body && before.isConnected ? before : returnFocusRef?.current;
      if (target?.isConnected) target.focus({ preventScroll: true });
    };
  }, [boxRef]);
}
