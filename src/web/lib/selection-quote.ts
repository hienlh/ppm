/**
 * Quoting the part of a message the person selected (ppm/152, Claude Code's "Quote Reply Text" and
 * "Ask Side Question About Reply Text"). The quote rides the same `<ppm-reply-v1>` block as a
 * whole-message Reply; only its `quote` is the excerpt.
 */
import { MAX_REPLY_QUOTE_LENGTH, type ReplyReference } from "../../shared/chat-reply";

export interface QuoteTarget {
  messageId: string;
  text: string;
  rect: { top: number; bottom: number; left: number; right: number };
}

const EDITABLE = "textarea, input, select, [contenteditable=''], [contenteditable='true']";

/**
 * What the selection quotes: text inside one message row of `root`. A selection across two
 * messages, inside a text field, or of whitespace only quotes nothing.
 */
export function quoteTargetOf(selection: Selection | null, root: HTMLElement | null): QuoteTarget | null {
  if (!root || !selection || selection.rangeCount === 0 || selection.isCollapsed) return null;
  const text = selection.toString().trim();
  if (!text) return null;
  const rowOf = (node: Node | null) => {
    const el = node instanceof Element ? node : node?.parentElement ?? null;
    if (!el || el.closest(EDITABLE)) return null;
    const row = el.closest<HTMLElement>("[data-msg-id]");
    return row && root.contains(row) ? row : null;
  };
  const row = rowOf(selection.anchorNode);
  if (!row || rowOf(selection.focusNode) !== row) return null;
  const messageId = row.dataset.msgId;
  if (!messageId) return null;
  const r = selection.getRangeAt(0).getBoundingClientRect();
  return { messageId, text, rect: { top: r.top, bottom: r.bottom, left: r.left, right: r.right } };
}

/** A Reply to `base`'s message that quotes only `text`, cut to the quote limit. */
export function excerptReply(base: ReplyReference, text: string): ReplyReference {
  const chars = Array.from(text);
  return { ...base, quote: chars.slice(0, MAX_REPLY_QUOTE_LENGTH).join(""), truncated: chars.length > MAX_REPLY_QUOTE_LENGTH };
}

/** The composer text for a side question about `text`: `/btw`, the quote, then room to ask. */
export function sideQuestionDraft(text: string): string {
  const quoted = text.split("\n").map((line) => (line ? `> ${line}` : ">")).join("\n");
  return `/btw About this part of your answer:\n${quoted}\n\n`;
}

/**
 * Where the toolbar goes, in viewport pixels: above the selection on a desktop, below it on a
 * phone, where the system's own copy menu sits above. Kept on screen.
 */
export function toolbarPosition(rect: QuoteTarget["rect"], view: { width: number; height: number }, phone: boolean, size = { width: 200, height: 32 }) {
  const gap = 8;
  let top = phone ? rect.bottom + gap : rect.top - size.height - gap;
  if (top < gap) top = rect.bottom + gap;
  if (top + size.height > view.height - gap) top = Math.max(gap, rect.top - size.height - gap);
  const center = (rect.left + rect.right) / 2;
  const left = Math.min(Math.max(gap, center - size.width / 2), Math.max(gap, view.width - size.width - gap));
  return { top: Math.round(top), left: Math.round(left) };
}
