import { getDb } from "../db.service.ts";
import { WAITING_CARD_KINDS } from "../../shared/assistant-cards.ts";
import { CARD_COLUMNS, rowFromDb, type CardOutbound, type CardRow, type TelegramCardRef } from "./assistant-cards-db.ts";

/**
 * Where each card stands on its way to the user's phone (`outbound`), and which Telegram messages
 * show it (`telegram_refs_json`). A Telegram message id is counted per chat, so a ref is always
 * the pair, and a reply is matched on both.
 */

const OUTBOUNDS: readonly CardOutbound[] = ["pending", "held", "sent", "skipped"];
/** Copies of one card kept at most: one per connected chat, and a phone rarely has more than a few. */
const MAX_REFS = 20;
/**
 * The manager's answers to replies on one card kept at most, counted apart from the card's own
 * copies: a card replied to many times must not lose its copies, or a reply to the card itself
 * stops finding it and its copies stop being rewritten when it ends.
 */
const MAX_FOLLOWUP_REFS = 5;

export function setCardOutbound(id: string, outbound: CardOutbound, at: number): boolean {
  if (!OUTBOUNDS.includes(outbound)) throw new Error(`Unknown outbound "${String(outbound)}"`);
  return getDb().query("UPDATE assistant_cards SET outbound = ?, updated_at = ? WHERE id = ?").run(outbound, at, id).changes > 0;
}

/**
 * Telegram refused the card for good (it is not retried): kept with the reason, so a card that
 * never reached the phone is on record. A later successful copy in another chat does not clear it.
 */
export function setCardOutboundError(id: string, why: string, at: number): boolean {
  return getDb().query("UPDATE assistant_cards SET outbound_error = ?, updated_at = ? WHERE id = ?").run(why.slice(0, 300), at, id).changes > 0;
}

/** Why Telegram refused the card, when it did. */
export function getCardOutboundError(id: string): string | null {
  const row = getDb().query("SELECT outbound_error FROM assistant_cards WHERE id = ?").get(id) as { outbound_error: string | null } | null;
  return row?.outbound_error ?? null;
}

/** Records that `ref` shows the card; the same pair twice is kept once. */
export function addCardTelegramRef(id: string, ref: TelegramCardRef): void {
  const db = getDb();
  db.transaction(() => {
    const row = db.query(`SELECT ${CARD_COLUMNS} FROM assistant_cards WHERE id = ?`).get(id);
    if (!row) return;
    const refs = rowFromDb(row).telegramRefs.filter((r) => !(r.chatId === ref.chatId && r.messageId === ref.messageId));
    refs.push({ chatId: ref.chatId, messageId: ref.messageId, ...(ref.followUp ? { followUp: true as const } : {}) });
    const copies = refs.filter((r) => !r.followUp).slice(-MAX_REFS);
    const followUps = refs.filter((r) => r.followUp).slice(-MAX_FOLLOWUP_REFS);
    db.query("UPDATE assistant_cards SET telegram_refs_json = ? WHERE id = ?").run(JSON.stringify([...copies, ...followUps]), id);
  })();
}

/**
 * The card a Telegram message in `chatId` shows, or answers a reply on (a follow-up ref), if any:
 * the same message id in another chat is another message.
 */
export function findCardByTelegramRef(chatId: string, messageId: number): CardRow | null {
  if (!Number.isInteger(messageId)) return null;
  const row = getDb().query(`SELECT ${CARD_COLUMNS} FROM assistant_cards
    WHERE telegram_refs_json IS NOT NULL AND EXISTS (
      SELECT 1 FROM json_each(assistant_cards.telegram_refs_json) AS r
      WHERE json_extract(r.value, '$.chatId') = ? AND json_extract(r.value, '$.messageId') = ?
    ) ORDER BY created_at DESC LIMIT 1`).get(chatId, messageId);
  return row ? rowFromDb(row) : null;
}

/**
 * Open cards waiting on the user that never reached the phone because nothing could carry them
 * when they were made (`pending`: the Telegram bridge was not running; `skipped`: it ran with no
 * chat connected), oldest first. Every waiting kind, not only a chat's approvals and questions: a
 * held rules change or a decision skipped this way was otherwise never sent and never listed on
 * the pinned desk, so it waited unseen for as long as nobody opened PPM.
 */
export function listUnsentWaitingCardRows(): CardRow[] {
  const kinds = WAITING_CARD_KINDS.map(() => "?").join(", ");
  return getDb().query(`SELECT ${CARD_COLUMNS} FROM assistant_cards
    WHERE outbound IN ('pending', 'skipped') AND status = 'open' AND kind IN (${kinds})
      AND COALESCE(json_extract(payload_json, '$.queued'), 0) = 0
    ORDER BY created_at, rowid`).all(...WAITING_CARD_KINDS).map(rowFromDb);
}

/** Cards held for the end of quiet hours, oldest first. */
export function listHeldCardRows(): CardRow[] {
  return getDb().query(`SELECT ${CARD_COLUMNS} FROM assistant_cards WHERE outbound = 'held' ORDER BY created_at, rowid`).all().map(rowFromDb);
}
