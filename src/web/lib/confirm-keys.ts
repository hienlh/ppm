/**
 * The keys of a second step ("This cannot be undone: Yes, do it / Cancel"): Y confirms, N or Esc cancels, and with more than two
 * buttons the digits 1, 2, … press them in order. Enter is never one of them: the second step exists to stop an accident, and a
 * held or doubled Enter would go straight through it. A key that repeats (held down), and any key within `CONFIRM_GRACE_MS` of the
 * step opening (the press that opened it can still be on its way up), does nothing. The buttons draw their caps from these
 * constants, so a cap and its key cannot differ.
 */

export const CONFIRM_KEY = "y";
export const CANCEL_KEYS = ["n", "Escape"] as const;
/** The key written on the cancel button's cap (N; Esc works too). */
export const CANCEL_CAP_KEY = CANCEL_KEYS[0];
export const CONFIRM_GRACE_MS = 300;

export interface ConfirmKeyEvent {
  key: string;
  repeat?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  isComposing?: boolean;
}

export interface ConfirmKeyContext {
  /** When the step opened and now, in ms. */
  openedAt: number;
  now: number;
  /** A text field has the focus: letters are typing. */
  inField: boolean;
  /** How many buttons the step has; more than two are pressed by their digit. */
  buttons?: number;
}

export type ConfirmKeyAction = { type: "confirm" } | { type: "cancel" } | { type: "press"; index: number };

/** What a key does to an open second step, or null when it does nothing (and is left to the rest of the page). */
export function confirmKeyAction(e: ConfirmKeyEvent, ctx: ConfirmKeyContext): ConfirmKeyAction | null {
  if (e.repeat || e.isComposing || ctx.inField) return null;
  if (e.ctrlKey || e.metaKey || e.altKey) return null;
  if (ctx.now - ctx.openedAt < CONFIRM_GRACE_MS) return null;
  const buttons = ctx.buttons ?? 2;
  if (buttons > 2) {
    const n = /^[1-9]$/.test(e.key) ? Number(e.key) : 0;
    if (n >= 1 && n <= buttons) return { type: "press", index: n - 1 };
    return e.key === "Escape" ? { type: "cancel" } : null;
  }
  if (e.shiftKey) return null;
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  if (key === CONFIRM_KEY) return { type: "confirm" };
  if ((CANCEL_KEYS as readonly string[]).includes(key)) return { type: "cancel" };
  return null;
}

/** Whether a keyboard event comes from somewhere text is typed. */
export function isTypingTarget(target: EventTarget | null): boolean {
  const el = target as { tagName?: string; isContentEditable?: boolean } | null;
  const tag = el?.tagName?.toUpperCase();
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || el?.isContentEditable === true;
}
