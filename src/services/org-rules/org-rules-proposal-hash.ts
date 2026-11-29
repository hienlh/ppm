/**
 * The hash an agent's held proposal carries (`pending_hash`). It covers the layer and the rules the
 * proposal was written against as well as the proposed text, so:
 *
 * - two layers holding the same proposed text have different hashes, and a card is found by layer
 *   and text, never by text alone;
 * - approving is refused once the rules in force have moved since (`heldBaseChanged`): the card's
 *   diff was drawn against the old rules, and approving would put back whatever the user removed
 *   meanwhile without them ever seeing it.
 *
 * The `b:` prefix marks such a hash. A hold made from a manager's rules file keeps its plain hash of
 * the file text and is not checked this way: that text is the whole file, base included.
 */
import { createHash } from "node:crypto";

const PREFIX = "b:";

interface Held {
  approved: string | null;
  accepted: string | null;
  proposed: string | null;
  pendingHash: string | null;
}

/** The rules a change is written against: those in force, which are the approved ones until an AI adds a line. */
export const baseOf = (v: Pick<Held, "approved" | "accepted"> | null): string => v?.accepted ?? v?.approved ?? "";

export const proposalHash = (scopeKey: string, base: string, next: string): string =>
  `${PREFIX}${createHash("sha256").update(`${scopeKey}\u0000${base}\u0000${next}`).digest("hex")}`;

/** Whether the held change is a proposal whose base is no longer the rules in force. */
export function heldBaseChanged(scopeKey: string, v: Held): boolean {
  if (!v.pendingHash?.startsWith(PREFIX) || v.proposed === null) return false;
  return v.pendingHash !== proposalHash(scopeKey, baseOf(v), v.proposed);
}

export const HELD_BASE_CHANGED_MESSAGE =
  "The rules changed after this was proposed, so approving it would undo that change. Keep the rules as they are and have it proposed again.";
