/**
 * The browser's decisions about a next-message suggestion (`src/shared/next-message-suggestions.ts`):
 * whether one is shown, which keys take it, and whether one that arrives is already out of date.
 * Pure, with no store or DOM import, so it runs under `bun:test` on its own.
 */

/** A suggestion as the chat holds it: the id feedback names, the turn it follows, the text. */
export interface ChatSuggestion {
  id: string;
  turnId?: string;
  text: string;
}

/** The settings route: GET answers `{ settings, spentTodayUsd }`, PUT takes any subset of the settings. */
export const NEXT_MESSAGE_SUGGESTIONS_PATH = "/api/settings/next-message-suggestions";

/** How many turn ids a chat remembers to tell an old suggestion from a new one. */
export const SEEN_TURN_IDS_KEPT = 20;

/**
 * A suggestion read off the wire (`next_message_suggestion` or `session_state.suggestion`), or
 * null when it is missing or malformed. The text is trimmed: a suggestion made of whitespace is
 * nothing to show.
 */
export function suggestionFromWire(raw: unknown): ChatSuggestion | null {
  if (!raw || typeof raw !== "object") return null;
  const { id, turnId, text } = raw as { id?: unknown; turnId?: unknown; text?: unknown };
  if (typeof id !== "string" || !id || typeof text !== "string" || !text.trim()) return null;
  return { id, ...(typeof turnId === "string" && turnId ? { turnId } : {}), text: text.trim() };
}

/** `seen` with `turnId` as its newest entry, keeping the last `SEEN_TURN_IDS_KEPT`. */
export function rememberTurnId(seen: readonly string[], turnId: string): string[] {
  const next = seen.filter((id) => id !== turnId);
  next.push(turnId);
  return next.length > SEEN_TURN_IDS_KEPT ? next.slice(next.length - SEEN_TURN_IDS_KEPT) : next;
}

/**
 * A suggestion follows a turn this tab has already seen a newer turn after. A turn the tab never
 * saw start (another device's, one from before the tab connected) is not evidence of anything,
 * so a suggestion naming one — or naming none — is kept.
 */
export function isSuggestionStale(turnId: string | undefined, seenTurnIds: readonly string[]): boolean {
  if (!turnId) return false;
  const at = seenTurnIds.indexOf(turnId);
  return at !== -1 && at !== seenTurnIds.length - 1;
}

export interface SuggestionVisibility {
  suggestion: ChatSuggestion | null;
  /**
   * The id of a suggestion this tab hid for good (suggestions were turned off from its chip).
   * Typing over a suggestion or taking it does not hide it: like Claude Code's, it comes back
   * whenever the box is empty again, until the next message is sent.
   */
  hiddenId: string | null;
  /** The chat runs no turn. */
  idle: boolean;
  /** The composer's text box holds nothing at all (whitespace counts as something). */
  composerEmpty: boolean;
  /** The composer cannot take input (a first send still preparing). */
  disabled?: boolean;
}

/** The suggestion to draw (ghost text on a desktop, a chip on a phone), or null for none. */
export function suggestionToShow(v: SuggestionVisibility): ChatSuggestion | null {
  const s = v.suggestion;
  if (!s || !v.idle || !v.composerEmpty || v.disabled) return null;
  if (s.id === v.hiddenId) return null;
  return s;
}

/** The feedback this tab already sent for one suggestion. */
export interface SuggestionFeedbackSent {
  id: string;
  used: boolean;
  dismissed: boolean;
}

/**
 * Whether `action` on suggestion `id` should be told to the server: the new record when it should,
 * null when not. A suggestion stays on offer while it is current, so the same one can be typed
 * over, come back, and be taken: each action goes out once, and nothing after `used`.
 */
export function feedbackToSend(
  sent: SuggestionFeedbackSent | null, id: string, action: "used" | "dismissed",
): SuggestionFeedbackSent | null {
  const prev = sent && sent.id === id ? sent : { id, used: false, dismissed: false };
  if (prev.used || prev[action]) return null;
  return { ...prev, [action]: true };
}

export interface SuggestionKey {
  key: string;
  shiftKey?: boolean;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  /** An IME composition is in progress: its keys belong to it. */
  isComposing?: boolean;
  /** A suggestion is on screen right now. */
  shown: boolean;
  /** The text box holds nothing at all. */
  boxEmpty: boolean;
  /** The caret sits at the end of the text. */
  caretAtEnd: boolean;
  /** The `/` or `@` picker is open and owns Tab and the arrows. */
  pickerOpen: boolean;
}

/**
 * Whether this key puts the suggestion in the box. Tab, or → with the caret at the end, and only
 * with no modifier: Shift+Tab keeps cycling the permission mode, and Enter never takes a
 * suggestion — an empty box sends nothing, as it always has.
 */
export function acceptsSuggestionKey(k: SuggestionKey): boolean {
  if (!k.shown || !k.boxEmpty || k.pickerOpen || k.isComposing) return false;
  if (k.shiftKey || k.altKey || k.ctrlKey || k.metaKey) return false;
  if (k.key === "Tab") return true;
  if (k.key === "ArrowRight") return k.caretAtEnd;
  return false;
}

/** Typing into the box while a suggestion is shown turns it down; it hides until the box is empty again. */
export function typingDismissesSuggestion(shown: boolean, nextValue: string): boolean {
  return shown && nextValue !== "";
}

/** What a screen reader is told about the suggestion, through the textarea's `aria-describedby`. */
export function suggestionDescription(text: string): string {
  return `Suggestion: ${text}, press Tab to use it`;
}
