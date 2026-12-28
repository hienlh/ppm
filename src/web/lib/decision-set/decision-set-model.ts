/**
 * The PPM Assistant's set of decisions, as data: which cards it holds, what the user picked on
 * each, and what "Send all" would send. Pure, so it is tested without a browser or a store.
 *
 * A pick remembers the card as it was when picked (`cardVersion`): the draft's hash, the choices
 * offered, the card's last change. A card that changes afterwards loses its pick, so an OK never
 * goes out for a draft the user did not see — the server checks the hash too, this keeps the
 * screen from offering it in the first place.
 */
import { STALE_REPLY_MS } from "../../../shared/assistant-limits";
import { escapeHiddenCharacters } from "../../../shared/reveal-hidden-characters";
import { multiSelectLimits, okDoes, okIrreversible, type AssistantCard } from "../../../shared/assistant-cards";
import type { HeldVoice } from "../card-voice-reply";

/** Most pictures one reply carries; the server refuses more. */
export const MAX_REPLY_IMAGES = 5;

/** A picture attached to a reply, ready to send (base64 without the `data:` prefix). */
export interface ReplyImage {
  id: string;
  name: string;
  data: string;
  mediaType: string;
}

export type DecisionAnswer =
  | { kind: "ok"; draftSha256: string | null }
  | { kind: "choose"; optionId: string }
  /** The options ticked on a multi-select card, in the card's order. */
  | { kind: "choose_many"; optionIds: string[] }
  /** `voice`: the words are the transcript of a recording, sent as a voice message. */
  | { kind: "reply"; text: string; images: ReplyImage[]; voice?: HeldVoice };

export interface DecisionPick {
  answer: DecisionAnswer;
  /** `cardVersion` of the card when it was picked. */
  version: string;
}

/** One pressable answer on a card: its choices, or one OK. */
export interface DecisionTile {
  key: string;
  label: string;
  description: string;
  /** PPM's line about the settings a press changes. */
  effectsText?: string;
  answer: Extract<DecisionAnswer, { kind: "ok" | "choose" }>;
  /** The OK names this draft hash. */
  draftSha256?: string;
  /** Pressing it cannot be undone: it is sent only after the user confirms what it does. */
  irreversible?: boolean;
}

export const isDecisionCard = (card: Pick<AssistantCard, "kind">): boolean =>
  card.kind === "needs_decision" || card.kind === "urgent";

/**
 * What a pick depends on, and only that: the words the user read, the draft and who it goes to,
 * the choices, and whether the server lets them be pressed. Not `updatedAt`: the server moves it
 * for things the user never sees (the Telegram copy's state, a wake flag), and a pick taken back
 * over those would wipe a typed reply for nothing.
 */
export function cardVersion(card: AssistantCard): string {
  const options = (card.payload.options ?? []).map((o) => [o.id, o.label, o.description ?? "", o.irreversible === true]);
  const draft = card.payload.draft;
  return JSON.stringify([card.title, card.body, draft ? [draft.sha256, draft.to] : null, options, card.okOffered === true,
    card.payload.does ?? null, card.payload.irreversible === true, card.payload.rev ?? 0,
    card.payload.multiple === true ? [card.payload.min ?? 1, card.payload.max ?? null] : null]);
}

/** Whether the card takes a set of its options rather than one. */
export const isMultiSelect = (card: AssistantCard): boolean => multiSelectLimits(card.payload) !== null;

/** Ticks `optionId` on or off a multi-select card's pick: the new answer, in the card's own order, or undefined when none is ticked. */
export function toggleOption(card: AssistantCard, current: DecisionAnswer | undefined, optionId: string): DecisionAnswer | undefined {
  const options = card.payload.options ?? [];
  if (!options.some((o) => o.id === optionId)) return current;
  const ticked = new Set(current?.kind === "choose_many" ? current.optionIds : []);
  if (!ticked.delete(optionId)) ticked.add(optionId);
  const optionIds = options.filter((o) => ticked.has(o.id)).map((o) => o.id);
  return optionIds.length ? { kind: "choose_many", optionIds } : undefined;
}

/** Whether `answer` has this option ticked. */
export const isTicked = (answer: DecisionAnswer | undefined, optionId: string): boolean =>
  answer?.kind === "choose_many" && answer.optionIds.includes(optionId);

/**
 * An Overnight card PPM asks itself (ppm/162: the evening card, a level change): no manager chat behind it, but
 * its choices can be pressed. It takes no words: there is no chat to send them to.
 */
export const isOvernightCard = (card: Pick<AssistantCard, "sessionId" | "payload">): boolean =>
  !card.sessionId && !!card.payload?.overnight && !!card.payload.options?.length;

/**
 * Whether an answer written on the card has a chat to go to. A card with no manager chat (the handed-off work
 * checker's, in a project that has none) has nowhere to send words, so the set offers Dismiss there and no answer box.
 */
export const cardHasManager = (card: Pick<AssistantCard, "sessionId">): boolean => !!card.sessionId;

/**
 * Whether the set draws the card's answers at all: a card with a manager chat, or an Overnight card PPM asks itself,
 * whose pressed choice PPM reads from the card. Anything else (the handed-off checker's card with no manager chat)
 * gets the "No manager chat" line and Dismiss instead.
 */
export const cardOffersAnswers = (card: Pick<AssistantCard, "sessionId" | "payload">): boolean =>
  cardHasManager(card) || isOvernightCard(card);

/**
 * The tiles a card offers. None when the server says the card is not shown whole here
 * (`okOffered` false): such a card is answered in words or in its chat.
 */
/**
 * Whether a press or a reply on this card can be sent: an Overnight card while its choices are shown here, any other
 * card while it has a manager chat to send to (one without, the handed-off checker's, offers only Dismiss).
 */
export function cardTakesAnswer(card: AssistantCard): boolean {
  return isOvernightCard(card) ? decisionTiles(card).length > 0 : cardHasManager(card);
}

export function decisionTiles(card: AssistantCard): DecisionTile[] {
  if (card.okOffered !== true) return [];
  const options = card.payload.options ?? [];
  if (options.length) {
    return options.map((o) => ({
      key: `choose:${o.id}`, label: o.label, description: o.description ?? "", answer: { kind: "choose", optionId: o.id },
      ...(o.irreversible ? { irreversible: true } : {}),
      ...(o.effectsText ? { effectsText: o.effectsText } : {}),
    }));
  }
  const effects = card.payload.effectsText ? { effectsText: card.payload.effectsText } : {};
  const draft = card.payload.draft;
  if (draft) {
    return [{
      key: "ok", label: "OK, send this draft",
      description: `Sends the draft above to ${escapeHiddenCharacters(draft.to)}, character for character.`,
      answer: { kind: "ok", draftSha256: draft.sha256 }, draftSha256: draft.sha256,
      ...(okIrreversible(card.payload) ? { irreversible: true } : {}),
      ...effects,
    }];
  }
  return [{
    key: "ok", label: "OK, go ahead", description: okDoes(card.payload) ?? "Tells the manager to go ahead as the card describes.",
    answer: { kind: "ok", draftSha256: null }, ...(okIrreversible(card.payload) ? { irreversible: true } : {}), ...effects,
  }];
}

export function sameAnswer(a: DecisionAnswer | undefined, b: DecisionAnswer | undefined): boolean {
  if (!a || !b || a.kind !== b.kind) return false;
  if (a.kind === "ok" && b.kind === "ok") return a.draftSha256 === b.draftSha256;
  if (a.kind === "choose" && b.kind === "choose") return a.optionId === b.optionId;
  if (a.kind === "choose_many" && b.kind === "choose_many") return a.optionIds.length === b.optionIds.length && a.optionIds.every((id, i) => id === b.optionIds[i]);
  return false;
}

/** Whether `answer` can be sent for `card` as the card is now. */
export function answerIsReady(card: AssistantCard, answer: DecisionAnswer | undefined): answer is DecisionAnswer {
  if (!answer) return false;
  if (answer.kind === "reply") return (answer.text.trim().length > 0 || answer.images.length > 0) && !!card.sessionId;
  if (answer.kind === "choose_many") {
    // A set is ready when the card is shown whole, takes sets, offers every ticked option and the count fits its limits.
    const limits = multiSelectLimits(card.payload);
    const offered = new Set((card.payload.options ?? []).map((o) => o.id));
    const unique = new Set(answer.optionIds);
    return card.okOffered === true && !!limits && unique.size === answer.optionIds.length && answer.optionIds.every((id) => offered.has(id))
      && answer.optionIds.length >= limits.min && answer.optionIds.length <= limits.max;
  }
  // A multi-select card is not answered by one option.
  if (isMultiSelect(card)) return false;
  return decisionTiles(card).some((t) => sameAnswer(t.answer, answer));
}

/** The pick for `card`, if it was made on the card as it is now. */
export function currentPick(card: AssistantCard, picks: Readonly<Record<string, DecisionPick>>): DecisionPick | null {
  const pick = picks[card.id];
  return pick && pick.version === cardVersion(card) ? pick : null;
}

/**
 * The picks that no longer fit their card (it changed since), to be cleared with a word to the
 * user. Picks for cards that are not in `cards` are left alone: the card may just be filtered out.
 */
export function outdatedPicks(cards: readonly AssistantCard[], picks: Readonly<Record<string, DecisionPick>>): string[] {
  return cards.filter((c) => picks[c.id] && picks[c.id]!.version !== cardVersion(c)).map((c) => c.id);
}

/** What "Send all" sends: every waiting card with a ready pick, in the set's order. */
export function sendPlan(cards: readonly AssistantCard[], picks: Readonly<Record<string, DecisionPick>>): Array<{ card: AssistantCard; answer: DecisionAnswer }> {
  const plan: Array<{ card: AssistantCard; answer: DecisionAnswer }> = [];
  for (const card of cards) {
    if (card.status !== "open") continue;
    const pick = currentPick(card, picks);
    if (pick && answerIsReady(card, pick.answer)) plan.push({ card, answer: pick.answer });
  }
  return plan;
}

/** A reply to a card this old asks "send anyway?" on the server; the review step says so first. */
export const isStaleForReply = (card: Pick<AssistantCard, "createdAt">, now: number): boolean => now - card.createdAt > STALE_REPLY_MS;

/** The answer in a few words, as the review step and a sent tab name it. */
export function answerLabel(card: AssistantCard, answer: DecisionAnswer): string {
  if (answer.kind === "choose") {
    const label = card.payload.options?.find((o) => o.id === answer.optionId)?.label ?? answer.optionId;
    return `Chose “${label}”`;
  }
  if (answer.kind === "choose_many") {
    const labels = answer.optionIds.map((id) => card.payload.options?.find((o) => o.id === id)?.label ?? id);
    return `Chose ${labels.map((l) => `“${l}”`).join(", ")}`;
  }
  if (answer.kind === "ok") return card.payload.draft ? `OK — send the draft to ${escapeHiddenCharacters(card.payload.draft.to)}` : "OK — go ahead";
  const pictures = answer.images.length ? ` + ${answer.images.length} picture${answer.images.length === 1 ? "" : "s"}` : "";
  const text = answer.text.trim();
  if (answer.voice) return `Voice reply: “${text}”`;
  return text ? `Reply: “${text}”${pictures}` : `Reply with ${answer.images.length} picture${answer.images.length === 1 ? "" : "s"}`;
}

/** "alpha 2 · beta 1": where the waiting cards come from, for the folded bar. */
export function projectCounts(cards: readonly AssistantCard[]): string {
  const counts = new Map<string, number>();
  for (const c of cards) {
    const name = c.projectName ?? "Assistant";
    counts.set(name, (counts.get(name) ?? 0) + 1);
  }
  return [...counts].map(([name, n]) => `${name} ${n}`).join(" · ");
}

/**
 * The order the set's tabs keep: the order it had, with cards that arrived since added at the end
 * (a new card never moves the tab the user is on), and ids that are neither waiting nor kept (a
 * card being sent from here) dropped.
 */
export function nextTabOrder(previous: readonly string[], waitingInOrder: readonly string[], keep: ReadonlySet<string>): string[] {
  const waiting = new Set(waitingInOrder);
  const kept = previous.filter((id) => waiting.has(id) || keep.has(id));
  const known = new Set(kept);
  for (const id of waitingInOrder) if (!known.has(id)) kept.push(id);
  return kept;
}

/**
 * The set's tabs: every card that still waits, plus a card whose answer is on its way from here.
 * That one leaves the waiting list the moment the server marks it answered, before the answer
 * comes back, and keeps its tab until the send says how it went (a failed forward puts it back).
 * A card answered anywhere else — Telegram, another window, dismissed, closed by its manager — is
 * simply gone: what happened to it is told where the conversation is, never in the set.
 */
export function decisionTabs(
  order: readonly string[],
  waiting: readonly AssistantCard[],
  inFlight: Readonly<Record<string, AssistantCard>>,
  scope: (card: AssistantCard) => boolean,
): AssistantCard[] {
  const byId = new Map(waiting.map((c) => [c.id, c]));
  const tabs: AssistantCard[] = [];
  const placed = new Set<string>();
  for (const id of order) {
    const card = byId.get(id) ?? inFlight[id];
    if (card && !placed.has(id) && scope(card)) tabs.push(card);
    placed.add(id);
  }
  // The order catches up an effect later; a card shown before that still gets its tab.
  for (const card of waiting) if (!placed.has(card.id) && scope(card)) { tabs.push(card); placed.add(card.id); }
  return tabs;
}

/**
 * Which tab is open. The card the user chose while it is still there; else the tab now standing
 * where the open one stood — the next waiting card, or the last one when it was at the end —
 * so a card answered elsewhere under the user's eyes moves them on rather than back to the start;
 * else (a set just shown) the first.
 */
export function activeTabIndex(tabIds: readonly string[], activeId: string | null, lastIndex: number): number {
  if (tabIds.length === 0) return -1;
  const at = activeId ? tabIds.indexOf(activeId) : -1;
  if (at >= 0) return at;
  if (activeId === null) return 0;
  return Math.min(Math.max(0, lastIndex), tabIds.length - 1);
}
