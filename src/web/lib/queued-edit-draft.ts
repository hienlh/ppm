/**
 * Which queued message a composer's text is an edit of, kept with the composer's draft. A reload, a closed tab or
 * another device opening the chat then still knows the text edits a queued message: it takes the edit back if that
 * message is still queued, and otherwise says the original went out, so the chat never gets both texts unannounced.
 *
 * Draft-only: a line in front of the stored draft text that `use-draft` adds and takes off. It is never part of a
 * message, and nothing else reads drafts.
 */

export interface QueuedEditLink {
  /** The queued message's id (`QueuedMessage.id`). */
  id: string;
  /** When the edit began (epoch ms), so an edit past the time limit is not taken back by itself. */
  since: number;
}

/** How long an edit stays open without Send before the server puts the message back to waiting; as the server's. */
export const QUEUED_EDIT_LIMIT_MS = 15 * 60 * 1000;

const START = "<ppm-queued-edit-v1>";
const END = "</ppm-queued-edit-v1>\n";

export function withQueuedEditLink(stored: string, link: QueuedEditLink | null | undefined): string {
  return link ? `${START}${JSON.stringify({ id: link.id, since: link.since })}${END}${stored}` : stored;
}

export function splitQueuedEditLink(stored: string): { content: string; link: QueuedEditLink | null } {
  if (!stored.startsWith(START)) return { content: stored, link: null };
  const end = stored.indexOf(END);
  if (end < 0) return { content: stored, link: null };
  const content = stored.slice(end + END.length);
  try {
    const value = JSON.parse(stored.slice(START.length, end));
    if (typeof value?.id === "string" && value.id && typeof value?.since === "number") return { content, link: { id: value.id, since: value.since } };
  } catch { /* An unreadable link is dropped; the text stays. */ }
  return { content, link: null };
}

/** Why Edit does nothing while the composer holds text: the edit would mix two messages into one. */
export const QUEUED_EDIT_BLOCKED = "Send or clear what you are typing first";

/** Edit begins only in an empty composer. */
export function queuedEditBlocked(composerText: string): boolean {
  return composerText.trim().length > 0;
}
