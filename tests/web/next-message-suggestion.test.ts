/**
 * The browser's rules for a next-message suggestion (`src/web/lib/next-message-suggestion.ts`):
 * when one is drawn, which keys take it, and when one that arrives is already out of date.
 */
import { describe, expect, it } from "bun:test";
import {
  acceptsSuggestionKey, isSuggestionStale, rememberTurnId, SEEN_TURN_IDS_KEPT, suggestionDescription,
  feedbackToSend, suggestionFromWire, suggestionToShow, typingDismissesSuggestion, type SuggestionKey,
} from "../../src/web/lib/next-message-suggestion";

const s = { id: "sug-1", turnId: "t-1", text: "Run the tests" };

describe("suggestionFromWire", () => {
  it("reads a well-formed suggestion and trims its text", () => {
    expect(suggestionFromWire({ type: "next_message_suggestion", sessionId: "x", id: "a", turnId: "t", text: "  go on \n" }))
      .toEqual({ id: "a", turnId: "t", text: "go on" });
  });

  it("drops what is missing an id or text, or whose text is blank", () => {
    expect(suggestionFromWire(null)).toBeNull();
    expect(suggestionFromWire("text")).toBeNull();
    expect(suggestionFromWire({ text: "x" })).toBeNull();
    expect(suggestionFromWire({ id: "a" })).toBeNull();
    expect(suggestionFromWire({ id: "a", text: "   " })).toBeNull();
    expect(suggestionFromWire({ id: 5, text: "x" })).toBeNull();
  });

  it("leaves out a turn id that is not a non-empty string", () => {
    expect(suggestionFromWire({ id: "a", turnId: 3, text: "x" })).toEqual({ id: "a", text: "x" });
    expect(suggestionFromWire({ id: "a", turnId: "", text: "x" })).toEqual({ id: "a", text: "x" });
  });
});

describe("stale turns", () => {
  it("keeps a suggestion for the newest turn seen", () => {
    expect(isSuggestionStale("t-2", ["t-1", "t-2"])).toBe(false);
  });

  it("drops one for a turn this tab has seen superseded", () => {
    expect(isSuggestionStale("t-1", ["t-1", "t-2"])).toBe(true);
  });

  it("keeps one for a turn never seen, or with no turn id", () => {
    expect(isSuggestionStale("t-9", ["t-1", "t-2"])).toBe(false);
    expect(isSuggestionStale(undefined, ["t-1", "t-2"])).toBe(false);
    expect(isSuggestionStale("t-1", [])).toBe(false);
  });

  it("remembers turns newest last, without repeats, and only the last few", () => {
    expect(rememberTurnId(["a", "b"], "a")).toEqual(["b", "a"]);
    let seen: string[] = [];
    for (let i = 0; i < SEEN_TURN_IDS_KEPT + 5; i++) seen = rememberTurnId(seen, `t-${i}`);
    expect(seen.length).toBe(SEEN_TURN_IDS_KEPT);
    expect(seen.at(-1)).toBe(`t-${SEEN_TURN_IDS_KEPT + 4}`);
    expect(seen[0]).toBe("t-5");
  });
});

describe("suggestionToShow", () => {
  const base = { suggestion: s, hiddenId: null, idle: true, composerEmpty: true };

  it("shows a suggestion in an idle chat with an empty box", () => {
    expect(suggestionToShow(base)).toBe(s);
  });

  it("hides it while a turn runs, once something is typed, or while the composer is disabled", () => {
    expect(suggestionToShow({ ...base, idle: false })).toBeNull();
    expect(suggestionToShow({ ...base, composerEmpty: false })).toBeNull();
    expect(suggestionToShow({ ...base, disabled: true })).toBeNull();
  });

  it("never offers one this tab hid by turning suggestions off", () => {
    expect(suggestionToShow({ ...base, hiddenId: "sug-1" })).toBeNull();
    expect(suggestionToShow({ ...base, hiddenId: "older" })).toBe(s);
  });

  it("shows nothing when there is no suggestion", () => {
    expect(suggestionToShow({ ...base, suggestion: null })).toBeNull();
  });
});

describe("acceptsSuggestionKey", () => {
  const key = (over: Partial<SuggestionKey>): SuggestionKey =>
    ({ key: "Tab", shown: true, boxEmpty: true, caretAtEnd: true, pickerOpen: false, ...over });

  it("takes it on Tab", () => {
    expect(acceptsSuggestionKey(key({}))).toBe(true);
  });

  it("takes it on the right arrow only with the caret at the end", () => {
    expect(acceptsSuggestionKey(key({ key: "ArrowRight" }))).toBe(true);
    expect(acceptsSuggestionKey(key({ key: "ArrowRight", caretAtEnd: false }))).toBe(false);
  });

  it("leaves Shift+Tab to the permission mode, and every other modifier alone", () => {
    expect(acceptsSuggestionKey(key({ shiftKey: true }))).toBe(false);
    expect(acceptsSuggestionKey(key({ ctrlKey: true }))).toBe(false);
    expect(acceptsSuggestionKey(key({ altKey: true }))).toBe(false);
    expect(acceptsSuggestionKey(key({ metaKey: true }))).toBe(false);
  });

  it("never takes it on Enter: an empty box still sends nothing", () => {
    expect(acceptsSuggestionKey(key({ key: "Enter" }))).toBe(false);
  });

  it("leaves Tab to an open picker", () => {
    expect(acceptsSuggestionKey(key({ pickerOpen: true }))).toBe(false);
  });

  it("does nothing without a suggestion on screen, with text in the box, or mid-composition", () => {
    expect(acceptsSuggestionKey(key({ shown: false }))).toBe(false);
    expect(acceptsSuggestionKey(key({ boxEmpty: false }))).toBe(false);
    expect(acceptsSuggestionKey(key({ isComposing: true }))).toBe(false);
  });

  it("ignores other keys", () => {
    expect(acceptsSuggestionKey(key({ key: "a" }))).toBe(false);
    expect(acceptsSuggestionKey(key({ key: "ArrowDown" }))).toBe(false);
  });
});

describe("dismissal and description", () => {
  it("a character typed over a shown suggestion dismisses it", () => {
    expect(typingDismissesSuggestion(true, "a")).toBe(true);
    expect(typingDismissesSuggestion(true, "")).toBe(false);
    expect(typingDismissesSuggestion(false, "a")).toBe(false);
  });

  it("tells a screen reader the text and the key", () => {
    expect(suggestionDescription("Run the tests")).toBe("Suggestion: Run the tests, press Tab to use it");
  });
});

describe("feedbackToSend", () => {
  it("sends each action once per suggestion", () => {
    const first = feedbackToSend(null, "sug-1", "dismissed");
    expect(first).toEqual({ id: "sug-1", used: false, dismissed: true });
    expect(feedbackToSend(first, "sug-1", "dismissed")).toBeNull();
  });

  it("still sends used after the suggestion was typed over, and nothing after used", () => {
    const dismissed = feedbackToSend(null, "sug-1", "dismissed");
    const used = feedbackToSend(dismissed, "sug-1", "used");
    expect(used).toEqual({ id: "sug-1", used: true, dismissed: true });
    expect(feedbackToSend(feedbackToSend(null, "sug-1", "used"), "sug-1", "dismissed")).toBeNull();
    expect(feedbackToSend(used, "sug-1", "used")).toBeNull();
  });

  it("starts afresh for a new suggestion", () => {
    const old = feedbackToSend(null, "sug-1", "used");
    expect(feedbackToSend(old, "sug-2", "used")).toEqual({ id: "sug-2", used: true, dismissed: false });
  });
});
