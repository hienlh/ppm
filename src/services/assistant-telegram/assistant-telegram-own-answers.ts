/**
 * Which of the bot's Telegram messages are the PPM Assistant's own answers, and whether the turn
 * that wrote each one stayed clear of outside text. The bot sends much else — a watched chat's
 * report, another chat's approval card, a database notice, picture captions, the backlog question,
 * `/sessions` titles — and all of that is someone else's text, so a reply that quotes a bot message
 * counts it as the Assistant's own words only when it is recorded here.
 *
 * Kept in memory and bounded: after a restart, or past the bound, an old answer is quoted as a
 * PPM message of unknown origin, which is the cautious side.
 */

/** How many answer messages are remembered, oldest forgotten first. */
export const OWN_ANSWERS_MAX = 5000;

/**
 * The turn an answer came from. Shared by every message of that turn, and turned untrusted in
 * place the moment the turn is: a page already sent stops counting as clean too.
 */
export interface AnswerTurn {
  sessionId: string;
  trusted: boolean;
  /** When the turn's renderer first needed it. */
  createdAt?: number;
  /** This turn's newest message per chat: what its voice reply is sent as a reply to. */
  newest?: Map<string, number>;
}

const answers = new Map<string, AnswerTurn>();
const key = (chatId: string, messageId: number): string => `${chatId}:${messageId}`;
/** Each session's newest answer turn, from the moment its renderer starts. */
const latestTurn = new Map<string, AnswerTurn>();
/** Answer turns named by a voice reply's anchor, oldest forgotten first. */
const anchors = new Map<string, AnswerTurn>();
const ANCHORS_MAX = 500;
let anchorSeq = 0;

/** A new answer turn of `turn.sessionId` has started. */
export function noteAnswerTurn(turn: AnswerTurn): void {
  turn.createdAt ??= Date.now();
  latestTurn.delete(turn.sessionId);
  latestTurn.set(turn.sessionId, turn);
  while (latestTurn.size > OWN_ANSWERS_MAX) latestTurn.delete(latestTurn.keys().next().value!);
}

/** A message the turn renderer sent for `turn`. */
export function recordAnswerMessage(chatId: string, messageId: number, turn: AnswerTurn): void {
  answers.delete(key(chatId, messageId));
  answers.set(key(chatId, messageId), turn);
  while (answers.size > OWN_ANSWERS_MAX) answers.delete(answers.keys().next().value!);
  turn.newest ??= new Map();
  if ((turn.newest.get(chatId) ?? 0) < messageId) turn.newest.set(chatId, messageId);
}

/**
 * Names the session's answer turn as its turn ends, for the voice reply that follows seconds
 * later — when the user's next message may already have an answer of its own. None when the
 * newest answer turn began before the message that opened this turn (`since`, with a little
 * slack: both are noted in the same delivery of that message).
 */
export function anchorAnswerTurn(sessionId: string, since: number): string | undefined {
  const turn = latestTurn.get(sessionId);
  if (!turn || (turn.createdAt ?? 0) < since - 2000) return undefined;
  const id = `a${++anchorSeq}`;
  anchors.set(id, turn);
  while (anchors.size > ANCHORS_MAX) anchors.delete(anchors.keys().next().value!);
  return id;
}

/** The newest message of the anchored answer turn in this chat; null when it sent none there or is forgotten. */
export function anchoredAnswerMessage(chatId: string, anchor: string | undefined): number | null {
  if (!anchor) return null;
  return anchors.get(anchor)?.newest?.get(chatId) ?? null;
}

/** The turn that wrote this message of this chat, when it is one of the Assistant's answers. */
export function answerMessage(chatId: string, messageId: number): AnswerTurn | null {
  return answers.get(key(chatId, messageId)) ?? null;
}

/** A session moved to a new id: its answers belong to the new one. */
export function renameAnswerSession(from: string, to: string): void {
  for (const turn of new Set(answers.values())) if (turn.sessionId === from) turn.sessionId = to;
  const latest = latestTurn.get(from);
  if (latest) {
    latest.sessionId = to;
    latestTurn.delete(from);
    latestTurn.set(to, latest);
  }
}

/** Tests only. */
export function clearOwnAnswers(): void {
  answers.clear();
  latestTurn.clear();
  anchors.clear();
}
