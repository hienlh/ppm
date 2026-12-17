/**
 * Sending the set's answers: one card ("Send this one"), or every ready card after the review step
 * ("Send all"), one request per card through the card's own route — OK, choose or reply. The
 * server checks each on its own (still open, the draft's hash, the choice offered) and the first
 * answer on any surface wins, so a card answered on Telegram meanwhile is skipped and named, and
 * never stops the cards after it.
 *
 * A reply to a card older than a day is asked about on the server ("send anyway?"). The review
 * step shows that before anything leaves, so "Send all" confirms it; a single send asks in the card
 * instead. Either way the confirmation is `confirmAge`, which the server honours only while the
 * card still waits: a card someone answered meanwhile is refused, never answered twice.
 */
import { CONFIRM_IRREVERSIBLE, IRREVERSIBLE_QUESTION_PREFIX, type AssistantCard } from "../../../shared/assistant-cards";
import type { DecisionAnswer, ReplyImage } from "./decision-set-model";
import type { HeldVoice } from "../card-voice-reply";

export interface DecisionSendApi {
  /** `rev`: the card's version the answer was picked on. `confirmed`: the user confirmed a button that cannot be undone. */
  ok(cardId: string, draftSha256: string | null, rev?: number, confirmed?: boolean): Promise<{ card: AssistantCard }>;
  choose(cardId: string, optionId: string, rev?: number, confirmed?: boolean): Promise<{ card: AssistantCard }>;
  /** A multi-select card's ticked set. */
  chooseMany(cardId: string, optionIds: readonly string[], rev?: number, confirmed?: boolean): Promise<{ card: AssistantCard }>;
  /**
   * `confirmAge`: the user confirmed the card's age (it must still wait). `voice`: the words were spoken.
   * `force`: the words go to the card's manager whatever the card's state ("Send anyway" on a card that no longer waits).
   */
  reply(cardId: string, text: string, confirmAge: boolean, images: readonly ReplyImage[], voice?: HeldVoice, force?: boolean): Promise<{ card: AssistantCard }>;
  /** What a refused request said: the error, the question to ask, the card as it is now. */
  refusal(e: unknown): { error: string; question?: string; card?: AssistantCard };
}

export type SendOutcome =
  | { status: "sent"; card: AssistantCard }
  /** Someone answered first (another device, Telegram), or the card stopped waiting. */
  | { status: "elsewhere"; message: string; card?: AssistantCard }
  /**
   * The server asks before sending: a day-old card (confirming its age answers it) or, for words, a card that no
   * longer waits (`force`: "Send anyway" then sends the words regardless).
   */
  | { status: "confirm"; question: string; force?: boolean; card?: AssistantCard }
  /** The card is not as it was picked (a new draft): look again. */
  | { status: "changed"; message: string; card?: AssistantCard }
  | { status: "failed"; message: string; card?: AssistantCard };

const ELSEWHERE = "This card was already answered elsewhere.";
const CHANGED = /not the one this OK was given for|not one of this card's choices|not shown in full|updated after you saw it/i;

/**
 * `confirm` is the user's yes to what the server asked: a day-old card's age for a reply, or a
 * button that cannot be undone for an OK or a choice. Neither is ever given without the user.
 */
function call(card: AssistantCard, answer: DecisionAnswer, api: DecisionSendApi, confirm: boolean, force: boolean): Promise<{ card: AssistantCard }> {
  const rev = card.payload.rev ?? 0;
  if (answer.kind === "ok") return api.ok(card.id, answer.draftSha256, rev, confirm);
  if (answer.kind === "choose") return api.choose(card.id, answer.optionId, rev, confirm);
  if (answer.kind === "choose_many") return api.chooseMany(card.id, answer.optionIds, rev, confirm);
  return api.reply(card.id, answer.text, confirm, answer.images, answer.voice, force);
}

/**
 * Sends one card's answer and says how it went. Never throws. `force` is for words only: they go to the manager
 * whatever the card's state (a button's answer is never forced onto a card that stopped waiting).
 */
export async function sendDecision(
  card: AssistantCard, answer: DecisionAnswer, api: DecisionSendApi, opts: { confirmAge?: boolean; confirmStale?: boolean; force?: boolean } = {},
): Promise<SendOutcome> {
  try {
    return { status: "sent", card: (await call(card, answer, api, opts.confirmAge === true, opts.force === true && answer.kind === "reply")).card };
  } catch (e) {
    const refusal = api.refusal(e);
    const now = refusal.card;
    if (refusal.error === "already_answered") return { status: "elsewhere", message: refusal.question ?? ELSEWHERE, ...(now ? { card: now } : {}) };
    // A button that cannot be undone: asked again with what it does; never confirmed for the user, not even by "Send all".
    if (refusal.error === CONFIRM_IRREVERSIBLE) {
      return { status: "confirm", question: refusal.question ?? IRREVERSIBLE_QUESTION_PREFIX, ...(now ? { card: now } : {}) };
    }
    if (refusal.error === "confirm") {
      // The question is about the card's age only while it still waits; otherwise it was answered.
      if (now && now.status !== "open") {
        // Words can still go to the manager: ask, and "Send anyway" sends them regardless (`force`). "Send all" never forces
        // anything on the user's behalf: there the card is named as answered elsewhere, as before. A button's answer is never forced.
        if (answer.kind === "reply" && !opts.confirmStale) return { status: "confirm", question: refusal.question ?? "Send anyway?", force: true, card: now };
        return { status: "elsewhere", message: refusal.question ?? ELSEWHERE, card: now };
      }
      // Asked again only on the server's word that the card still waits; the server checks again.
      if (opts.confirmStale && !opts.confirmAge && answer.kind === "reply" && now?.status === "open") {
        return sendDecision(card, answer, api, { confirmAge: true });
      }
      return { status: "confirm", question: refusal.question ?? "Send anyway?", ...(now ? { card: now } : {}) };
    }
    // Too few or too many ticked: say how many the card takes (the card is still waiting, the pick stays).
    if (refusal.error === "choice_count") return { status: "failed", message: refusal.question ?? "That is not the number of choices this card takes.", ...(now ? { card: now } : {}) };
    if (CHANGED.test(refusal.error)) return { status: "changed", message: refusal.error, ...(now ? { card: now } : {}) };
    return { status: "failed", message: refusal.error, ...(now ? { card: now } : {}) };
  }
}

/**
 * Sends every planned answer, one after another (a manager chat takes them in order), reporting
 * each as it lands. One that fails does not stop the rest.
 */
export async function sendAllDecisions(
  plan: ReadonlyArray<{ card: AssistantCard; answer: DecisionAnswer }>,
  api: DecisionSendApi,
  onEach: (cardId: string, outcome: SendOutcome) => void,
): Promise<Map<string, SendOutcome>> {
  const results = new Map<string, SendOutcome>();
  for (const { card, answer } of plan) {
    const outcome = await sendDecision(card, answer, api, { confirmStale: true });
    results.set(card.id, outcome);
    onEach(card.id, outcome);
  }
  return results;
}
