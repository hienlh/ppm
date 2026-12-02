/**
 * The live half of the "Cards the user answered" entry: takes the answers noted for an Assistant
 * session since its last turn, writes the entry from the cards as stored now, and marks the turn as
 * having read a manager's words when it quotes any (its messages to manager chats then say so).
 * Loaded by the chat service on use, which keeps the card and Telegram modules out of its imports.
 */
import { createLogger } from "../logger.ts";
import { assistantCards } from "./assistant-cards.service.ts";
import { takeCardAnswerNotes } from "./card-answer-notes.ts";
import { cardAnswersEntry } from "./card-answer-notes-text.ts";
import { projectTelegramDetail } from "../assistant-managers/manager-chats-db.ts";
import { getAssistantSettings } from "../assistant/assistant-settings.service.ts";
import { turnSecretScrubber } from "../vault/turn-secret-scrubber.ts";
import { assistantTurnProvenance } from "../assistant/assistant-turn-provenance.ts";
import { telegramChatsBoundTo } from "../assistant-hub/assistant-hub-db.ts";

const log = createLogger("assistant-cards");

/** As Telegram decides it: a card of no project is shown whole, one of a project PPM has no setting for, by title. */
export function cardTelegramDetail(card: { projectKey: string | null }): "full" | "title" {
  if (!card.projectKey) return "full";
  try {
    return projectTelegramDetail(card.projectKey) ?? "title";
  } catch {
    return "title";
  }
}

/** The user's time zone from the Assistant's settings; undefined when it cannot be read. */
export function assistantZone(): string | undefined {
  try {
    return getAssistantSettings().timezone;
  } catch {
    return undefined;
  }
}

/**
 * Whether what this Assistant session answers can reach the phone: the turn came from Telegram (or
 * PPM started it), or a Telegram chat is linked to the session; the bridge mirrors every turn of a
 * linked session to Telegram, those typed in PPM included. Unknown counts as yes. The one rule the
 * answered-cards entry and `card_lookup` both keep a title-only project's details out by.
 */
export function answersReachPhone(sessionId: string, turnFromPhone: boolean): boolean {
  if (turnFromPhone) return true;
  try {
    return telegramChatsBoundTo(sessionId).length > 0;
  } catch {
    return true;
  }
}

/**
 * The entry for this session's turn, once; undefined when the user answered nothing since its last
 * turn. `turnFromPhone`: the turn came from Telegram, or PPM started it.
 */
export function takeCardAnswersEntry(sessionId: string, turnFromPhone: boolean): string | undefined {
  const noted = takeCardAnswerNotes(sessionId);
  if (!noted.length) return undefined;
  const onPhone = answersReachPhone(sessionId, turnFromPhone);
  try {
    const entry = cardAnswersEntry(noted, {
      card: (id) => assistantCards.get(id),
      detail: cardTelegramDetail,
      zone: assistantZone(),
      onPhone,
      scrub: (text) => turnSecretScrubber.scrub(text),
    });
    if (entry?.quotesManagers) assistantTurnProvenance.markUntrusted(sessionId, "cards");
    return entry?.text;
  } catch (e) {
    log.warn(`could not write the answered cards for ${sessionId}: ${(e as Error).message}`);
    return undefined;
  }
}
