/**
 * An element that owns the keyboard while focus is inside it: PPM's own shortcuts stand aside so
 * every key reaches it. The remote desktop viewers carry it (desktop window and phone sheet): a
 * key typed while controlling a machine belongs to that machine, and Ctrl+N there must not also
 * open an editor tab in PPM.
 */
export const KEYBOARD_OWNER_ATTR = "data-keyboard-owner";

/** True when `target` is inside an element marked with `KEYBOARD_OWNER_ATTR`. */
export function insideKeyboardOwner(target: EventTarget | null): boolean {
  return typeof Element !== "undefined" && target instanceof Element && target.closest(`[${KEYBOARD_OWNER_ATTR}]`) !== null;
}
