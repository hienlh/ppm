/**
 * Silent news for the main PPM Assistant session: the cards the user answered themselves since its
 * last turn (an OK, a choice, their own words forwarded to a manager chat, Allow or Deny on a card
 * asking to run a tool, a card they dismissed) and the tasks they wrote about. Nothing starts a turn for it; the entry rides on the session's next turn, whoever
 * starts it, so the Assistant knows which card the user means ("I pressed the wrong one") and does
 * not ask a manager about something the user already settled.
 *
 * Each answer is kept as what PPM saw happen (the card, the time, the channel, what was pressed or
 * typed); the entry is written when the turn starts, from the card as stored then
 * (`card-answer-notes-text.ts`). Kept in memory: after a restart the cards themselves still say
 * who answered them, and `card_lookup` lists the latest answers from the store.
 */
import { resolveMigratedSession } from "../db.service.ts";

/** What the user did on a card, as PPM recorded it when the answer left. */
export type NotedCardAnswer =
  /** OK on a needs-decision card; `draftTo` is the recipient of the draft it approved. */
  | { type: "ok"; draftTo?: string }
  /** One of the card's choices, by the id and label the card offered. */
  | { type: "choice"; id: string; label: string }
  /** Their own words; `text` is the reply (a voice message's transcript when `voice`). */
  | { type: "reply"; text: string; voice?: boolean; images?: number }
  /** Allow (`approved`) or Deny pressed on a card asking to run a tool (`card-answer-notes-listener.ts`). */
  | { type: "decision"; approved: boolean }
  /** The user dismissed the card. */
  | { type: "dismissed" };

export type CardAnswerNote =
  | {
    kind: "card"; cardId: string; at: number; channel: "ppm" | "telegram"; answer: NotedCardAnswer;
    projectName: string;
    /** Where the words went: the project's manager chat, or the (non-manager) chat the card came from. */
    to: "manager" | "chat";
  }
  | {
    kind: "task"; at: number; channel: "ppm" | "telegram"; taskRef: string; taskId: string; projectName: string;
    voice: boolean;
    /** The manager chat, or the chat the task was handed off to. */
    to: "manager" | "child";
  };

/** Most answers kept per session between two of its turns; the oldest go first. */
export const MAX_CARD_ANSWER_NOTES = 30;
const notes = new Map<string, CardAnswerNote[]>();

/** The same answer, noted twice (a change event heard again): it is told once. */
function sameAnswer(a: CardAnswerNote, b: CardAnswerNote): boolean {
  return a.kind === "card" && b.kind === "card" && a.cardId === b.cardId && a.at === b.at && a.answer.type === b.answer.type;
}

/** One answer for `assistantSessionId`'s next turn. */
export function noteCardAnswered(assistantSessionId: string, note: CardAnswerNote): void {
  const id = resolveMigratedSession(assistantSessionId);
  const list = notes.get(id) ?? [];
  if (list.some((n) => sameAnswer(n, note))) return;
  list.push(note);
  notes.set(id, list.slice(-MAX_CARD_ANSWER_NOTES));
}

/** The answers noted for this session since its last turn, oldest first, once; empty when none. */
export function takeCardAnswerNotes(sessionId: string): CardAnswerNote[] {
  const id = resolveMigratedSession(sessionId);
  const list = notes.get(id);
  if (!list?.length) return [];
  notes.delete(id);
  return list;
}

/** For tests. */
export function _clearCardAnswerNotes(): void {
  notes.clear();
}
