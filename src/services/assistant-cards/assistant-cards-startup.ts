/**
 * Starts PPM Assistant's cards: what PPM sees in manager chats (and the cards other chats wait on),
 * the rules and budget events, the
 * two manager news sources of the wake queue, and the restart sweep. Called by the Assistant hub's
 * startup, after the watch service, so every unattended turn goes through the one wake queue.
 */
import { startCardTaskClosure } from "./card-task-closure.ts";
import { chatLifecycle } from "../chat-control/chat-lifecycle.ts";
import { chatControl } from "../chat-control/chat-control.ts";
import { addNotificationSuppressor } from "../chat-control/notification-suppressor.ts";
import { managerChats } from "../assistant-managers/manager-chats.service.ts";
import { managerRulesEvents } from "../assistant-managers/manager-rules-events.ts";
import { assistantBudgetEvents } from "../assistant/assistant-budget-events.ts";
import { getMainSession } from "../assistant/assistant-main-session.ts";
import { assistantClock } from "../assistant-wake/assistant-clock.ts";
import { assistantWakeQueue } from "../assistant-wake/assistant-wake-queue.ts";
import { createCardWakeSource, createLateReplySource } from "../assistant-wake/manager-wake-sources.ts";
import { memoryWaitNews } from "../assistant-wake/memory-wait-news-source.ts";
import { createLogger } from "../logger.ts";
import { assistantCards, setCardOpenChatResolver } from "./assistant-cards.service.ts";
import { resolveCardOpenChat } from "./card-open-chat.ts";
import { CARD_RETENTION_MS, countSessionCardsSince, findOpenCardsBy, findOpenRequestCard, listOpenCardRows, pruneOldCardRows } from "./assistant-cards-db.ts";
import { sweepStaleRulesCards } from "./rules-card-sweep.ts";
import { budgetEventCard, rulesEventCard, type EventCardsDeps } from "./assistant-event-cards.ts";
import { orgChangeCard } from "./org-change-cards.ts";
import { orgChangeEvents } from "../org/org-change-events.ts";
import { sweepGoneRequestCards } from "./assistant-card-actions.ts";
import { startCardDelivery } from "./card-delivery.ts";
import { startCardReplyFollowups } from "./card-reply-followup.ts";
import { startTaskWordsFollowups } from "./task-words-followup.ts";
import { startCardAnswerNotes } from "./card-answer-notes-listener.ts";
import { closeLegacyMcpSignInCards, startMcpSignInCardSweep } from "./mcp-sign-in-card-sweep-schedule.ts";
import { isMcpSignInCard, MCP_SIGN_IN_NOTICE_KIND } from "../../shared/mcp-sign-in-card.ts";
import { repliesBeingAnswered } from "./replies-being-answered.ts";
import { createManagerSignals, type ManagerSignals } from "./manager-signals.ts";
import { setManagerAskedHook } from "./manager-reply-expectations.ts";
import { ordinaryChatFor, type OrdinaryChatDeps } from "./ordinary-chat-cards.ts";
import { configService } from "../config.service.ts";
import { mcpOAuthFlows } from "../mcp-oauth/mcp-oauth-flows.ts";
import { getSessionDesignSlug, getSessionTitle, resolveMigratedSession } from "../db.service.ts";
import { turnSecretScrubber } from "../vault/turn-secret-scrubber.ts";
import { chatService } from "../chat.service.ts";
import { isAssistantSession } from "../assistant/assistant-session.ts";

const log = createLogger("assistant-cards");

/** Where the chats whose cards the Assistant shows are told apart and named (`ordinary-chat-cards.ts`). */
const ordinaryChatDeps: OrdinaryChatDeps = {
  projects: () => configService.get("projects"),
  isAssistant: (sessionId) => isAssistantSession(sessionId),
  isManager: (sessionId) => managerChats.forSession(sessionId) !== null,
  designSlug: (sessionId) => getSessionDesignSlug(resolveMigratedSession(sessionId)),
  turnOrigin: (sessionId) => chatControl()?.liveState(sessionId)?.turnOrigin,
  // The user's rename, else the title the chat shows (its provider's, from the first message).
  title: (sessionId) => getSessionTitle(sessionId) || chatService.getSession(sessionId)?.title || null,
};

let stops: Array<() => void> = [];
let signals: ManagerSignals | null = null;

const mainSessionId = (): string | null => {
  try {
    return getMainSession()?.sessionId ?? null;
  } catch {
    return null;
  }
};

/**
 * Closes the rules cards whose change their layer no longer holds (`rules-card-sweep.ts`). The live
 * layer readers are loaded on use: they reach the manager and org rules services, which load after
 * this module.
 */
async function runRulesCardSweep(): Promise<void> {
  try {
    const { heldHashFor } = await import("./rules-change-review-live.ts");
    const closed = sweepStaleRulesCards({
      openRulesCards: () => listOpenCardRows(["rules_change"]).map((row) => assistantCards.toCard(row)),
      heldHash: heldHashFor,
      close: (id, note) => { assistantCards.transition(id, "resolved", { by: "ppm", channel: "ppm", at: assistantClock.now(), note }); },
    });
    if (closed > 0) log.info(`${closed} rules card(s) closed: their layer no longer holds the change`);
  } catch (e) {
    log.warn(`could not check the open rules cards: ${(e as Error).message}`);
  }
}

export function startAssistantCards(): void {
  if (signals) return;
  // A report card names the chat doing its work: worked out from the live sessions and tasks.
  setCardOpenChatResolver((row) => resolveCardOpenChat(row));
  const lateReplies = createLateReplySource((id) => assistantWakeQueue.schedule(id));
  const eventDeps: EventCardsDeps = {
    cards: assistantCards, now: () => assistantClock.now(), openBy: (kind, field, value) => findOpenCardsBy(kind, field, value),
  };
  signals = createManagerSignals({
    lifecycle: chatLifecycle,
    cards: assistantCards,
    clock: assistantClock,
    managerFor: (sessionId) => managerChats.forSession(sessionId),
    chatFor: (p) => ordinaryChatFor(p, ordinaryChatDeps),
    // A vault value the turn read never reaches the card store, its broadcast or a backup.
    scrub: (value, sessionId) => turnSecretScrubber.scrubIn(value, sessionId),
    openRequestCard: findOpenRequestCard,
    openMcpSignInCard: (server) => findOpenCardsBy(MCP_SIGN_IN_NOTICE_KIND, "mcpServer", server)[0] ?? null,
    reportsSince: (sessionId, kinds, since) => countSessionCardsSince([sessionId], kinds, since),
    lateReply: (reply) => lateReplies.add(reply),
    // Started before the follow-ups below, so a turn's reply is still known when it ends.
    answersCardReply: (sessionId) => repliesBeingAnswered(sessionId).length > 0,
  });
  signals.start();
  const live = signals;
  setManagerAskedHook((assistant, manager, project, queued) => live.expectReply(assistant, manager, project, queued));
  // Memory waits that last, found by the handed-off work checker: one line each for the main session.
  memoryWaitNews.bind({ mainSession: mainSessionId, onNews: (id) => assistantWakeQueue.schedule(id) });
  stops = [
    assistantWakeQueue.addSource(memoryWaitNews),
    assistantWakeQueue.addSource(createCardWakeSource({
      mainSession: mainSessionId,
      projectNameOf: (row) => assistantCards.toCard(row).projectName ?? "a project",
      setWake: (id, wake) => assistantCards.setWake(id, wake),
    })),
    assistantWakeQueue.addSource(lateReplies),
    // A new card may carry news: the main session hears of it as soon as the queue lets it.
    assistantCards.onChange((_card, change) => {
      const main = mainSessionId();
      if (change === "created" && main) assistantWakeQueue.schedule(main);
    }),
    // A server signed in to from any screen: every notice about that sign-in is settled.
    mcpOAuthFlows.onAuthorized((server) => {
      try {
        for (const row of [...findOpenCardsBy(MCP_SIGN_IN_NOTICE_KIND, "mcpServer", server), ...findOpenCardsBy("approval", "mcpServer", server)]) {
          if (!isMcpSignInCard(row)) continue;
          assistantCards.transition(row.id, "resolved", { by: "user", channel: "ppm", at: assistantClock.now(), note: `Signed in to ${server}` });
        }
      } catch (e) {
        log.warn(`could not settle the sign-in cards of ${server}: ${(e as Error).message}`);
      }
    }),
    managerRulesEvents.on((e) => {
      rulesEventCard(eventDeps, e);
      // Whatever path changed a layer, a card whose change it no longer holds goes with it.
      if (e.type !== "rules_layer_foreign") void runRulesCardSweep();
    }),
    // An agent an AI created or changed without asking: said after the fact, in PPM and on Telegram.
    orgChangeEvents.on((e) => orgChangeCard(assistantCards, e)),
    assistantBudgetEvents.on((e) => budgetEventCard(eventDeps, e)),
    // A turn that only carries manager news needs no "Chat completed": its cards are the news.
    // A watch report keeps its own push (the watch service's), so a batch with one is left alone.
    addNotificationSuppressor((sessionId, kind) => {
      const sources = assistantWakeQueue.carrying(sessionId);
      return kind === "done" && sources.length > 0 && !sources.includes("watch");
    }),
  ];
  // An answer whose words never reached its manager chat opens its card again (now, for a restart).
  stops.push(startCardDelivery());
  // A card about a task follows the task: told it was closed, and kept until the user dismisses it.
  stops.push(startCardTaskClosure());
  // The manager's answer to a reply on a card goes back to where the user replied.
  stops.push(startCardReplyFollowups());
  // So does the answer to words the user sent a task's chat from Telegram.
  stops.push(startTaskWordsFollowups());
  // Allow or Deny on a tool card, and a dismissal: news for the Assistant's next turn.
  stops.push(startCardAnswerNotes(assistantCards, mainSessionId));
  // A sign-in card for a server its chats' projects no longer configure, or that works again, closes.
  stops.push(startMcpSignInCardSweep());
  try {
    const pruned = pruneOldCardRows(assistantClock.now() - CARD_RETENTION_MS);
    if (pruned > 0) log.info(`${pruned} card(s) older than 90 days and no longer waiting removed`);
  } catch (e) {
    log.warn(`could not prune old cards: ${(e as Error).message}`);
  }
  try {
    // Sign-in cards an older PPM filed as approvals: signing in never waits on the user, so they close.
    const legacy = closeLegacyMcpSignInCards(assistantCards, () => assistantClock.now());
    if (legacy > 0) log.info(`${legacy} MCP sign-in card(s) closed: signing in no longer waits on the user`);
  } catch (e) {
    log.warn(`could not close the old MCP sign-in cards: ${(e as Error).message}`);
  }
  try {
    sweepGoneRequestCards({ cards: assistantCards, control: chatControl, now: () => assistantClock.now() });
  } catch (e) {
    log.warn(`could not settle the cards a restart left: ${(e as Error).message}`);
  }
  // A rules card left open by an older PPM whose change its layer no longer holds closes now.
  void runRulesCardSweep();
  // News a restart left pending goes out on the queue's first tick.
  assistantWakeQueue.start();
  assistantWakeQueue.tick();
  log.info("Assistant cards started");
}

export function stopAssistantCards(): void {
  for (const stop of stops) stop();
  stops = [];
  signals?.stop();
  signals = null;
  memoryWaitNews.bind(null);
  setManagerAskedHook(null);
  setCardOpenChatResolver(null);
}
