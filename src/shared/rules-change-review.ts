/**
 * A held rules change as the user reviews it, read fresh from the layer it belongs to rather than
 * from the card's stored copy (which keeps at most 40 lines, each cut to 500 characters). The card
 * in the Assistant and the page a Telegram card links to (`/rules-change/<card id>`) both show it.
 */

/** One line the change adds or removes, in file order. */
export interface RulesChangeReviewLine {
  op: "add" | "remove";
  line: string;
}

export interface RulesChangeReview {
  /**
   * Whether the card's change is still the one waiting on its layer. False once it was approved,
   * reverted, replaced by a newer change or overwritten by the user's own edit.
   */
  waiting: boolean;
  /** Every line the change adds and removes, in file order; null when it cannot be compared line by line. */
  changes: RulesChangeReviewLine[] | null;
  /** The whole proposed text, given only when `changes` is null, so the change can still be read. */
  proposed: string | null;
  /** Some line holds characters that draw nothing; they are shown as `⟨U+XXXX⟩`. */
  hiddenCharacters: boolean;
  /**
   * The rules in force moved after an agent proposed this change: approving it would undo that
   * move unseen, so it can only be reverted (and proposed again). Nothing is drawn then.
   */
  baseChanged: boolean;
}

/** The app address that opens one card's held change (the link on its Telegram copy). */
export const RULES_CHANGE_ROUTE = "/rules-change";

export function rulesChangeAppPath(cardId: string): string {
  return `${RULES_CHANGE_ROUTE}/${cardId}`;
}

/** The card id a `/rules-change/<id>` address names, or null when it is not one. */
export function rulesChangeCardIdFromLocation(pathname: string): string | null {
  const m = /^\/rules-change\/([0-9a-f-]{36})\/?$/i.exec(pathname);
  return m ? m[1]! : null;
}
