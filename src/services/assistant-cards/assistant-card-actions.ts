import { createLogger } from "../logger.ts";
import { chatControl, type ChatControl } from "../chat-control/chat-control.ts";
import { answersByIdError, type NormalizedQuestion } from "../../shared/approval-questions.ts";
import { ANSWERABLE_CARD_KINDS, type AssistantCard } from "../../shared/assistant-cards.ts";
import { cardDismissable, isMcpSignInCard } from "../../shared/mcp-sign-in-card.ts";
import { assistantClock } from "../assistant-wake/assistant-clock.ts";
import { assistantCards, type AssistantCards } from "./assistant-cards.service.ts";
import { listOpenCardRows } from "./assistant-cards-db.ts";
import { userDevices } from "../open-for-user/user-device-registry.ts";
import { chatClientIdFrom } from "../../shared/chat-client-id.ts";

/**
 * What the user can do to a card from PPM: answer a manager chat's approval or question it mirrors,
 * or dismiss a report. Each checks the card's kind and status on the server, and acts only on the
 * exact request the card mirrors. Allow is refused when the card does not show everything that
 * would run. The first answer on any surface wins; a later one learns the card is already answered.
 */

export type CardActionResult =
  | { ok: true; card: AssistantCard; stale?: true }
  | { ok: false; status: 400 | 404 | 409 | 503; error: string; card?: AssistantCard };

export interface CardActionDeps {
  cards: AssistantCards;
  control: () => ChatControl | null;
  now: () => number;
  /**
   * The user answered the chat's card from this PPM tab (its id, when it sent one): where that
   * chat's `open_for_user` opens next. Absent where devices are not recorded.
   */
  answeredFrom?: (sessionId: string, clientId: string | undefined) => void;
}

const realDeps: CardActionDeps = {
  cards: assistantCards, control: chatControl, now: () => assistantClock.now(),
  answeredFrom: (sessionId, clientId) => userDevices.answeredFromTab(sessionId, clientId, Date.now()),
};
const log = createLogger("assistant-cards");

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

function openCard(deps: CardActionDeps, id: string): CardActionResult {
  const card = deps.cards.get(id);
  if (!card) return { ok: false, status: 404, error: "No such card" };
  if (card.status !== "open") return { ok: false, status: 409, error: "already_answered", card };
  return { ok: true, card };
}

/** Why a card is answered only in PPM, by why. */
const ANSWER_IN_PPM_ERRORS: Record<NonNullable<AssistantCard["payload"]["answerInPpm"]>, string> = {
  db_execute: "Answer this in the chat in PPM: it needs a password typed there.",
  vault: "Answer this in the chat in PPM: it needs a password typed there.",
  design: "Answer this in the design in PPM: a Design chat is answered where its canvas is.",
  mcp_sign_in: "Sign in from the chat in PPM, or skip the card.",
  review_in_ppm: "Allow this in the chat in PPM, where the whole script is shown; it can be denied there too.",
};

export function answerCard(id: string, body: unknown, deps: CardActionDeps = realDeps): CardActionResult {
  const found = openCard(deps, id);
  if (!found.ok) return found;
  const { card } = found;
  if (!ANSWERABLE_CARD_KINDS.includes(card.kind)) return { ok: false, status: 400, error: "This card is not answered here" };
  const b = isObj(body) ? body : {};
  const decision = b.decision;
  if (decision !== undefined && decision !== "allow" && decision !== "deny") return { ok: false, status: 400, error: "decision must be allow or deny" };
  const requestId = card.payload.requestId;
  if (!requestId || !card.sessionId) return { ok: false, status: 400, error: "This card mirrors no request" };
  // A password typed into PPM is the only answer: never Allow, and never a Deny from here either.
  if (card.payload.answerInPpm) return { ok: false, status: 400, error: ANSWER_IN_PPM_ERRORS[card.payload.answerInPpm] };
  // Not in front of its chat yet: the chat's provider has not even been asked for it.
  if (card.payload.queued) return { ok: false, status: 409, error: "This request waits behind another card of the chat: answer that one first." };

  let answer: { approved: boolean; answersById?: Record<string, string[]>; remember?: boolean };
  if (card.kind === "approval") {
    if (decision === undefined) return { ok: false, status: 400, error: "decision is required" };
    // The same bar as Telegram: Allow only where the whole request is on the card.
    if (decision === "allow" && card.payload.deciding?.complete !== true) {
      return { ok: false, status: 400, error: `This request is not shown in full here; open the ${card.payload.chat ? "chat" : "manager chat"} to answer it.` };
    }
    // "Allow, and approve this kind next time": only on a card that offers it, and only with Allow.
    const remember = b.remember === true && decision === "allow" && !!card.payload.remember;
    answer = { approved: decision === "allow", ...(remember ? { remember: true } : {}) };
  } else if (decision === "deny") {
    answer = { approved: false };
  } else {
    const questions = (card.payload.questions ?? []) as NormalizedQuestion[];
    const invalid = answersByIdError(questions, b.answersById, { requireAll: true });
    if (invalid) return { ok: false, status: 400, error: invalid };
    answer = { approved: true, answersById: b.answersById as Record<string, string[]> };
  }

  const control = deps.control();
  if (!control) return { ok: false, status: 503, error: "Chats are not available in this PPM process" };
  const outcome = control.answerApproval(card.sessionId, requestId, answer, "assistant_card");
  const at = deps.now();
  if (outcome === "answered") {
    // The tab the user answered from is the device a manager's `open_for_user` opens on — for the
    // chat whose card this is (a manager's own card names the manager; a mirror, its own chat).
    deps.answeredFrom?.(card.sessionId, chatClientIdFrom(typeof b.clientId === "string" ? b.clientId : undefined));
    const moved = deps.cards.transition(card.id, "answered", { by: "user", channel: "ppm", at, approved: answer.approved });
    if (moved.ok) return { ok: true, card: moved.card };
    return { ok: false, status: 409, error: "already_answered", ...(moved.card ? { card: moved.card } : {}) };
  }
  // Nothing waits on that request any more: the card says so, and nothing ran.
  const moved = deps.cards.transition(card.id, "resolved", { by: "ppm", channel: "ppm", at, note: "No longer waiting" });
  if (!moved.ok) return { ok: false, status: 409, error: "already_answered", ...(moved.card ? { card: moved.card } : {}) };
  return { ok: true, card: moved.card, stale: true };
}

export function dismissCard(id: string, deps: CardActionDeps = realDeps): CardActionResult {
  const found = openCard(deps, id);
  if (!found.ok) return found;
  if (!cardDismissable(found.card)) return { ok: false, status: 400, error: "This card cannot be dismissed" };
  // A sign-in card holds no chat up: skipping it leaves its chats going on without the server.
  const server = isMcpSignInCard(found.card) ? found.card.payload.mcpServer : undefined;
  const moved = deps.cards.transition(id, "dismissed", {
    by: "user", channel: "ppm", at: deps.now(), ...(server ? { note: `Skipped: the chats go on without ${server}` } : {}),
  });
  if (!moved.ok) return { ok: false, status: 409, error: "already_answered", ...(moved.card ? { card: moved.card } : {}) };
  return { ok: true, card: moved.card };
}

/**
 * Brings back a card its author withdrew: the user's Restore, from PPM. A card the user dismissed
 * themselves, or one that waits already, is refused.
 */
export function restoreCard(id: string, deps: CardActionDeps = realDeps): CardActionResult {
  const card = deps.cards.get(id);
  if (!card) return { ok: false, status: 404, error: "No such card" };
  if (card.status !== "dismissed" || !card.answer?.withdrawn) return { ok: false, status: 409, error: "This card was not withdrawn", card };
  const moved = deps.cards.restore(id);
  if (!moved.ok) return { ok: false, status: 409, error: "This card changed meanwhile", ...(moved.card ? { card: moved.card } : {}) };
  return { ok: true, card: moved.card };
}

/**
 * After a restart: an approval or question card whose request no live chat shows is gone. A chat
 * with cards queued behind its shown one keeps its cards, since the queue's ids are not visible.
 */
export function sweepGoneRequestCards(deps: CardActionDeps = realDeps): number {
  const control = deps.control();
  let gone = 0;
  for (const row of listOpenCardRows(ANSWERABLE_CARD_KINDS)) {
    // A deferred card (a script schedule) is never in a chat's slot and outlives a restart: its
    // own store closes its mirror when it ends (`startDeferredApprovals`).
    if (row.payload.answerInPpm === "review_in_ppm") continue;
    const live = row.sessionId ? control?.liveState(row.sessionId) ?? null : null;
    if (live && (live.card?.requestId === row.payload.requestId || live.queuedCards > 0)) continue;
    if (deps.cards.transition(row.id, "gone", { by: "ppm", channel: "ppm", at: deps.now(), note: "No longer waiting" }).ok) gone++;
  }
  if (gone) log.info(`${gone} approval or question card(s) no longer waiting after a restart`);
  return gone;
}
