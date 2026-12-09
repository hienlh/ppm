/**
 * "⬇️ Bring the card down here" on the pinned desk moves the card to the bottom of the chat. A bot
 * cannot scroll the user's view and a private chat has no link to a message, so instead of sending
 * the user up to the card, the card comes down to where they are.
 *
 * The order is the whole point, one queue task for each step so a rate limit retries only its own:
 *
 * 1. **Send** the card again as it stands now (its text and its live buttons, the same codes, so
 *    either copy answers the same card). Nothing else changes until Telegram has the new message.
 *    A refused send, or one that may or may not have arrived, leaves the old message as it was.
 * 2. **Re-key** (`moved`): everything PPM keeps about the card now names the new message (the
 *    card's own record, its database refs, its reminder, the desk), and a reply to the old message
 *    is routed to the new one. The card's pictures and files follow it here (`moveCardMedia`).
 * 3. **Retire** the old message: deleted; or, when Telegram refuses (over 48 hours old), rewritten
 *    to say the card moved down, with no buttons left on it (`retired` says which).
 *
 * The desk holds one move per card at a time, so a double tap moves it once.
 */
import type { InlineKeyboardButton, InlineKeyboardMarkup } from "../telegram/telegram-types.ts";
import { createLogger } from "../logger.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { BUTTON_URL_INVALID, outcomeOf, type AssistantTelegramSendQueue } from "./assistant-telegram-send-queue.ts";

const log = createLogger("assistant-telegram");

/** The popup after a press that moved the card. */
export const CARD_MOVED_TOAST = "Đã chuyển thẻ xuống cuối chat";
/** The popup for a card that was answered (or withdrawn) before it could move. */
export const CARD_DONE_TOAST = "Thẻ này đã xong.";
/** The popup when Telegram would not take the new copy: the card stays where it was. */
export const CARD_MOVE_FAILED_TOAST = "Không chuyển được thẻ, thử lại sau.";
/** The popup when the move is still waiting in the chat's queue (a rate limit) as the popup is due. */
export const CARD_MOVING_TOAST = "Đang chuyển thẻ xuống cuối chat…";
/** What the old message says when Telegram will not delete it. */
export const CARD_MOVED_DOWN_HTML = "⬇️ <i>Thẻ đã chuyển xuống dưới.</i>";
/** What a copy says when the card was answered while it was on its way and Telegram kept it anyway. */
const CARD_COPY_DONE_HTML = "✅ <i>Thẻ này đã xong.</i>";

export type CardMoveResult = "moved" | "failed" | "ended";

export interface MovableCard {
  /** For the log. */
  key: string;
  /** The card's message now. */
  messageId: number;
  stillWaiting(): boolean;
  /** Its text and buttons as they stand when the new copy is sent. */
  view(): { html: string; rows: InlineKeyboardButton[][] };
}

export interface CardMoveHooks {
  /** The new message is there: name it wherever the old one was named. Runs before the old one goes. */
  moved(oldId: number, newId: number): void;
  /** The old message was deleted (true), or left saying the card moved down (false). */
  retired(oldId: number, deleted: boolean): void;
}

function withoutLinks(rows: InlineKeyboardButton[][]): InlineKeyboardButton[][] {
  return rows.map((r) => r.filter((b) => b.url === undefined)).filter((r) => r.length);
}

const markup = (rows: InlineKeyboardButton[][]): { replyMarkup?: InlineKeyboardMarkup } =>
  rows.length ? { replyMarkup: { inline_keyboard: rows } } : {};

/** Moves the card to the bottom of the chat; resolves once the new copy is there (or will not be). */
export function moveCardToBottom(
  queue: AssistantTelegramSendQueue, chatId: string, card: MovableCard, hooks: CardMoveHooks,
): Promise<CardMoveResult> {
  return new Promise((resolve) => {
    let settled = false;
    const settle = (r: CardMoveResult) => { if (!settled) { settled = true; resolve(r); } };
    const oldId = card.messageId;
    let attempts = 0;
    queue.enqueue(chatId, {
      final: true, label: "card move",
      run: async (client) => {
        if (!card.stillWaiting()) {
          settle("ended");
          return { kind: "done" };
        }
        attempts++;
        const view = card.view();
        let res = await client.sendMessage(chatId, view.html, { ...markup(view.rows), silent: true });
        if (!res.ok && res.errorCode === 400 && BUTTON_URL_INVALID.test(res.description)) {
          // A link Telegram will not take as a button goes in the text, as the card's first send did.
          const links = view.rows.flat().filter((b) => b.url !== undefined)
            .map((b) => `\n\n${escapeTelegramHtml(b.text)}: ${escapeTelegramHtml(b.url!)}`).join("");
          res = await client.sendMessage(chatId, view.html + links, { ...markup(withoutLinks(view.rows)), silent: true });
        }
        if (!res.ok) {
          // It may have arrived with only the answer lost: not sent again, the old copy still works.
          if ("maybeSent" in res && res.maybeSent) {
            log.warn(`card ${card.key} in chat ${chatId}: Telegram did not answer the moved copy (${res.description}); the old message stays`);
            settle("failed");
            return { kind: "done" };
          }
          const outcome = outcomeOf(res, attempts);
          if (outcome.kind === "failed") {
            log.warn(`card ${card.key} in chat ${chatId}: not moved (${outcome.why}); the old message stays`);
            settle("failed");
          }
          return outcome;
        }
        const newId = res.result.message_id;
        // Answered while the copy was on its way: the old message is the one its end is written
        // on (queued behind this task), so the copy goes and the old message stays.
        if (!card.stillWaiting()) {
          const del = await client.deleteMessage(chatId, newId);
          // Not deleted: no record names the copy, so it is told it is done here and keeps no buttons.
          if (!del.ok) await client.editMessageText(chatId, newId, CARD_COPY_DONE_HTML, { final: true });
          settle("ended");
          return { kind: "done" };
        }
        // Queued first, so the old message goes before anything the re-keying queues (the card's
        // files following it); it runs only after this task, and only if the re-keying worked.
        const rekeyed = { ok: false };
        retireOld(queue, chatId, card.key, oldId, hooks, rekeyed);
        try {
          hooks.moved(oldId, newId);
          rekeyed.ok = true;
        } catch (e) {
          // Both messages carry the same live buttons, so the card still answers from either.
          log.warn(`card ${card.key} in chat ${chatId}: copied to ${newId}, but its records still name ${oldId}, which is kept: ${(e as Error).message}`);
        }
        log.info(`card ${card.key} in chat ${chatId}: moved from message ${oldId} to ${newId}`);
        settle("moved");
        return { kind: "done" };
      },
      onDropped: () => settle("failed"),
    });
  });
}

/** Deletes the old message; when Telegram refuses, it says the card moved down and keeps no buttons. */
function retireOld(
  queue: AssistantTelegramSendQueue, chatId: string, key: string, oldId: number, hooks: CardMoveHooks, rekeyed: { ok: boolean },
): void {
  let attempts = 0;
  let deleteRefused = false;
  queue.enqueue(chatId, {
    final: true, label: "card move: old message",
    run: async (client) => {
      // The records still name the old message: it stays, and so does everything it shows.
      if (!rekeyed.ok) return { kind: "done" };
      attempts++;
      if (!deleteRefused) {
        const del = await client.deleteMessage(chatId, oldId);
        if (del.ok) {
          safely(() => hooks.retired(oldId, true), key);
          return { kind: "done" };
        }
        const outcome = outcomeOf(del, attempts);
        if (outcome.kind === "retry") return outcome;
        log.info(`card ${key} in chat ${chatId}: old message ${oldId} not deleted (${outcome.kind === "failed" ? outcome.why : del.description}); it says the card moved down`);
        deleteRefused = true;
        attempts = 1;
      }
      // An edit with no keyboard takes the buttons off as well.
      const edit = await client.editMessageText(chatId, oldId, CARD_MOVED_DOWN_HTML, { final: true });
      const outcome = outcomeOf(edit, attempts);
      if (outcome.kind === "retry") return outcome;
      if (outcome.kind === "failed") log.warn(`card ${key} in chat ${chatId}: old message ${oldId} could not be rewritten either (${outcome.why})`);
      safely(() => hooks.retired(oldId, false), key);
      return { kind: "done" };
    },
  });
}

function safely(fn: () => void, key: string): void {
  try { fn(); } catch (e) { log.warn(`card ${key}: ${(e as Error).message}`); }
}
