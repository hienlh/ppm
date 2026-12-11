/**
 * The place a manager's draft replies into (a Slack thread, a PR, a GitHub issue, a Jira ticket),
 * as a link the user can open from the card's "to" line.
 *
 * Only an `https:` URL with a host is ever a link: anything else a manager writes (`javascript:`,
 * `http:`, a bare id, text) is not, so a card can never carry a link that runs script or leaves
 * TLS. The address is the parsed `URL.href`, never the manager's raw string.
 *
 * PPM does not build a Slack permalink from a channel id and a message ts: it does not know the
 * workspace's domain, so the manager passes the permalink itself (`draft_link`), and when it
 * forgets, a URL already written in `draft_to` is linked instead.
 */
import type { CardDraft } from "./assistant-cards.ts";

/** The longest `draft_link` a report takes. */
export const DRAFT_LINK_MAX = 2000;

/** A URL inside running text, without the punctuation that usually follows one in a sentence. */
const HTTPS_IN_TEXT = /\bhttps:\/\/[^\s<>()"'`]*[^\s<>().,;:!?'"`]/i;

/** `raw` as a safe https link, or null when it is not one. */
export function safeHttpsUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const text = raw.trim();
  if (!text || text.length > DRAFT_LINK_MAX || /\s/.test(text)) return null;
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    return null;
  }
  // A user name or password in a link is a credential, or a trick to show one host and open another.
  if (url.protocol !== "https:" || !url.hostname || url.username || url.password) return null;
  return url.href;
}

/** One stretch of the "to" line: plain text, or text that opens `href`. */
export interface DraftToPart {
  text: string;
  href?: string;
}

/**
 * The draft's "to" line in parts: the whole recipient as one link when the report gave
 * `draft_link`, else the first https URL written in the recipient as a link, else plain text.
 */
export function draftToParts(draft: Pick<CardDraft, "to" | "link">): DraftToPart[] {
  const link = safeHttpsUrl(draft.link);
  if (link) return [{ text: draft.to, href: link }];
  const found = HTTPS_IN_TEXT.exec(draft.to);
  const href = found ? safeHttpsUrl(found[0]) : null;
  if (!found || !href) return [{ text: draft.to }];
  const before = draft.to.slice(0, found.index);
  const after = draft.to.slice(found.index + found[0].length);
  return [
    ...(before ? [{ text: before }] : []),
    { text: found[0], href },
    ...(after ? [{ text: after }] : []),
  ];
}
