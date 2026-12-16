/**
 * Select first, then Enter. In the "Waiting on you" inbox a key never sends an answer on its own:
 * a digit (1–9) selects a choice that sends when pressed, `A` / `D` select Allow / Approve change or
 * Deny / Revert, and only Enter sends what is selected. Esc drops the selection. One selection at a time,
 * so a second key moves it, and it never outlives its request: the window clears it whenever the open
 * request changes. A mouse or touch press still answers at once, and the keys that do not answer
 * (C, X, O, E, R, ↑↓ j k) act at once as before.
 *
 * The selection lives in a tiny store so the tile or the button that is selected can draw it and the
 * hint line can show itself, wherever in the window they are. `selectKeyStep` is the pure half: given a
 * key and what the window can see, what should happen.
 */
import { useSyncExternalStore } from "react";
import type { ShortcutAction } from "./waiting-inbox-model";

export type KeySelection = { kind: "choice"; index: number } | { kind: "act"; act: "approve" | "decline" };

let current: KeySelection | null = null;
const listeners = new Set<() => void>();
const same = (a: KeySelection | null, b: KeySelection | null) =>
  a === b || (!!a && !!b && a.kind === b.kind && (a.kind === "choice" ? a.index === (b as typeof a).index : a.act === (b as typeof a).act));

export const getKeySelection = (): KeySelection | null => current;
export function setKeySelection(next: KeySelection | null): void {
  if (same(current, next)) return;
  current = next;
  for (const listener of listeners) listener();
}
export const clearKeySelection = (): void => setKeySelection(null);
const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };
export const useKeySelection = (): KeySelection | null => useSyncExternalStore(subscribe, getKeySelection, getKeySelection);

export type SelectKeyStep =
  | { type: "arm"; selection: KeySelection }
  /** A digit on a tile that only ticks or picks (a multi-select, one question of several): it never sends, so it is pressed as is. */
  | { type: "toggle"; index: number }
  | { type: "press-selected" }
  | { type: "send-answers" }
  | { type: "cancel" };

export interface SelectKeyKey { key: string; ctrlKey?: boolean; metaKey?: boolean; altKey?: boolean; shiftKey?: boolean; isComposing?: boolean }
export interface SelectKeyContext {
  /** A text field has the focus: letters and digits type, Enter is the field's own. */
  inField: boolean;
  /** The focus is on nothing in particular (the window, or a row of the list): plain Enter is ours. On a button of the detail it is that button's. */
  neutral: boolean;
  selection: KeySelection | null;
  /** The Send answer button of a multi-select (or several questions) exists and is on. */
  sendReady: boolean;
  /** Whether tile `index` sends when pressed: `true` sends, `false` only ticks or picks, `null` there is no such tile or it is off. */
  choiceSends: (index: number) => boolean | null;
  /** Whether the Approve/Allow or Deny/Revert button exists and is on. */
  actReady: (act: "approve" | "decline") => boolean;
}

/**
 * What a key does to the selection, or `null` when it is none of this module's business (the window then
 * runs its other keys: ↑↓ j k, C X O E R). Enter and Ctrl/Cmd+Enter send; Esc cancels; a digit or A / D selects.
 */
export function selectKeyStep(e: SelectKeyKey, ctx: SelectKeyContext, action: ShortcutAction | null): SelectKeyStep | null {
  if (e.isComposing) return null;
  if (e.key === "Enter") {
    const chord = Boolean(e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey;
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
    // The chord works anywhere, a field included. Plain Enter is only ours with the focus on nothing in particular.
    if (chord) return ctx.selection ? { type: "press-selected" } : ctx.sendReady ? { type: "send-answers" } : null;
    if (!plain || ctx.inField || !ctx.neutral) return null;
    return ctx.selection ? { type: "press-selected" } : ctx.sendReady ? { type: "send-answers" } : null;
  }
  if (e.key === "Escape") return !ctx.inField && ctx.selection ? { type: "cancel" } : null;
  if (!action) return null;
  if (action.type === "choose") {
    const sends = ctx.choiceSends(action.index);
    if (sends === null) return null;
    return sends ? { type: "arm", selection: { kind: "choice", index: action.index } } : { type: "toggle", index: action.index };
  }
  if (action.type === "act" && (action.act === "approve" || action.act === "decline")) {
    return ctx.actReady(action.act) ? { type: "arm", selection: { kind: "act", act: action.act } } : null;
  }
  return null;
}

/** The hint under the selection: what Enter and Esc do now. */
export const KEY_SELECTION_HINT = "Enter to send · Esc to cancel";
