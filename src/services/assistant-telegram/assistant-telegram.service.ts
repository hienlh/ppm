/**
 * The bridge between Telegram and the PPM Assistant: a Telegram chat is a second window onto
 * one Assistant session. Messages from the phone go into the session; its answers, its approval
 * cards and what is typed in PPM come back out.
 *
 * One reader per bot (Telegram answers a second `getUpdates` with 409), so the bridge tells the
 * connect-link poller it is reading this bot, and passes `/start <token>` to the connect code
 * before any access check — that message is how a chat becomes allowed at all.
 *
 * It also carries what the user asked to hear about other chats (`assistant-telegram-relay.ts`):
 * a watched chat's cards, and watch reports from Assistant sessions no chat is bound to. And
 * it tells the user when a chat's database tool waits on them (`assistant-telegram-db-notices.ts`):
 * notices only, since the answer needs a password that is never taken on Telegram.
 *
 * Nothing here runs on its own: `startAssistantHub()` starts it when the Telegram side of the
 * Assistant is switched on.
 */
import { findCardByTelegramRef } from "../assistant-cards/assistant-cards-outbound-db.ts";
import { assistantCards } from "../assistant-cards/assistant-cards.service.ts";
import { assistantTurnProvenance } from "../assistant/assistant-turn-provenance.ts";
import { answerMessage } from "./assistant-telegram-own-answers.ts";
import { boundSession } from "./assistant-telegram-binding.ts";
import { TelegramBotClient, type TelegramBotClientOptions } from "../telegram/telegram-bot-client.ts";
import { BOT_TOKEN_RE } from "../telegram/telegram-api-base.ts";
import type { TelegramCallbackQuery } from "../telegram/telegram-types.ts";
import { assistantBridgeReading } from "../telegram-connect.service.ts";
import { getPPMBotBot } from "../telegram-bots.ts";
import { configService } from "../config.service.ts";
import { clearSessionUnread, getSessionTitle } from "../db.service.ts";
import { addNotificationSuppressor } from "../chat-control/notification-suppressor.ts";
import { telegramChatsBoundTo } from "../assistant-hub/assistant-hub-db.ts";
import { broadcastGlobalEvent } from "../../server/ws/global.ts";
import { ASSISTANT_PROJECT_NAME } from "../../shared/assistant-project.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { redactForTelegram } from "../telegram/telegram-html-format.ts";
import type { PPMBotConfig } from "../../types/config.ts";
import { canSendTo, reachableChats } from "./assistant-telegram-access.ts";
import { assistantSessionTitle, BindingError, bindChat, onBindingChanged, unbindChat } from "./assistant-telegram-binding.ts";
import { botCommands } from "./assistant-telegram-commands.ts";
import { AssistantTelegramTeam, type TeamDeps } from "./assistant-telegram-team.ts";
import { ButtonCodes } from "./assistant-telegram-button-codes.ts";
import type { BridgeAction, CardPress } from "./assistant-telegram-actions.ts";
import { AssistantTelegramInbound } from "./assistant-telegram-inbound.ts";
import { AssistantTelegramCards } from "./assistant-telegram-cards.ts";
import { assistantSessionLink, chatLink, placeLink } from "./assistant-telegram-links.ts";
import { AssistantTelegramMirror, type MirrorCardSink } from "./assistant-telegram-mirror.ts";
import { AssistantTelegramRelay } from "./assistant-telegram-relay.ts";
import { AssistantTelegramDbNotices } from "./assistant-telegram-db-notices.ts";
import type { RelayedCard } from "./assistant-telegram-cards.ts";
import type { TypedAnswerMessage } from "./assistant-telegram-typed-answers.ts";
import { AssistantTelegramPoller } from "./assistant-telegram-poller.ts";
import { telegramReadLease } from "./assistant-telegram-read-lease.ts";
import { AssistantTelegramSendQueue, EDIT_INTERVAL_MS, outcomeOf, sendMessageTask } from "./assistant-telegram-send-queue.ts";
import { BridgeStateStore, readBridgeState } from "./assistant-telegram-state.ts";
import { AssistantTelegramManagerCards } from "./assistant-telegram-manager-cards.ts";
import { AssistantTelegramCardReplies } from "./assistant-telegram-card-replies.ts";
import { cardOutbound } from "../assistant-cards/card-outbound.ts";
import { attachCardFollowupSink, detachCardFollowupSink } from "../assistant-cards/card-reply-followup.ts";
import { AssistantTelegramCardFollowups } from "./assistant-telegram-card-followups.ts";
import { managerChats } from "../assistant-managers/manager-chats.service.ts";
import { currentQuietWindowEnd } from "../assistant-wake/wake-quiet-hours.ts";
import type { InlineKeyboardMarkup } from "../telegram/telegram-types.ts";
import type { AssistantClock } from "../assistant-wake/assistant-clock.ts";
import { CardReminders, quietWhileInPpm, TelegramSilence } from "./assistant-telegram-silence.ts";
import { cardReminderSettings } from "./assistant-telegram-card-reminders.ts";
import { AssistantTelegramTasks, type TaskTelegramDeps } from "./assistant-telegram-task-actions.ts";
import { AssistantTelegramTaskCreated, type TaskCreatedDeps } from "./assistant-telegram-task-created.ts";
import { AssistantTelegramSettingsChanges } from "./assistant-telegram-settings-changes.ts";
import { AssistantTelegramTaskMessages, type TaskMessageDeps } from "./assistant-telegram-task-message.ts";
import { AssistantTelegramTaskFollowups } from "./assistant-telegram-task-followups.ts";
import { attachTaskFollowupSink, detachTaskFollowupSink } from "../assistant-cards/task-words-followup.ts";
import { pressTaskCardUndo } from "./assistant-telegram-task-card-extras.ts";
import { defaultTelegramVoiceDeps, type TelegramVoiceDeps } from "./assistant-telegram-voice-deps.ts";
import { AssistantTelegramCardsDesk, type CardsDeskDeps } from "./assistant-telegram-cards-desk.ts";
import { configCardDeskStore } from "./assistant-telegram-cards-desk-store.ts";
import { chatLifecycle } from "../chat-control/chat-lifecycle.ts";
import { createLogger } from "../logger.ts";
import { onVoiceReplyReady } from "../voice-reply/voice-reply-bus.ts";
import { deliverTelegramVoiceReply } from "./assistant-telegram-voice-reply.ts";

const log = createLogger("assistant-telegram");

export const POLL_TIMEOUT_S = 25;
/** A push about a bound session is held back only if the chat got a message this recently. */
export const SUPPRESS_WINDOW_MS = 60_000;
export const RESTARTED_TEXT = "⚠️ PPM restarted — this answer was cut off.";

/** Approval and question cards on Telegram (the cards module). */
export interface BridgeCards extends MirrorCardSink {
  /** Another chat's card (a watched chat's, or one `/status` lists), answered from here. */
  relayed(chatId: string, card: RelayedCard): void;
  /** Whether this chat already shows (or is about to show) that card. */
  isShowing(chatId: string, requestId: string): boolean;
  /** Acts on a pressed card button; the toast to show. */
  press(chatId: string, press: CardPress, group: string, cq: TelegramCallbackQuery): string;
  /** Words that may answer a question card in the user's own words: what to reply, or null when not for a card. */
  typed?(chatId: string, m: TypedAnswerMessage): string | null;
  /** Whether words in a message arriving now would answer a question card (`typed` without acting). */
  wantsWords?(chatId: string, replyToMessageId?: number): boolean;
  /** The chat's next message is meant for something else now: it stops waiting for a typed answer. */
  stopTyped?(chatId: string): void;
  forgetChat(chatId: string): void;
}

export interface BridgeDeps {
  queue: AssistantTelegramSendQueue;
  state: BridgeStateStore;
  codes: ButtonCodes<BridgeAction>;
  now: () => number;
  /** The link that opens an Assistant session in PPM. */
  sessionLink: (providerId: string, sessionId: string) => Promise<string>;
  /** The link that opens any chat of a project in PPM. */
  chatLink: (project: string, providerId: string | null, sessionId: string) => Promise<string>;
  /** Whether the user is at PPM, so a card goes out without a sound. */
  silence?: TelegramSilence;
  /** The one reminder with a sound for a card sent silently and left unanswered. */
  reminders?: CardReminders;
  /** The pinned card desk, where every card shown here is listed while it waits. */
  desk?: AssistantTelegramCardsDesk;
}

export interface BridgeStartOptions {
  /** Defaults to the Assistant's bot (`ppmbot_telegram`). */
  token?: string;
  client?: TelegramBotClientOptions;
  /** Tests shrink retry waits. */
  scaleDelay?: (ms: number) => number;
  /** Defaults to `clawbot.debounce_ms`. */
  debounceMs?: number;
  pollTimeoutS?: number;
  now?: () => number;
  /** Builds the card handler; tests replace it. */
  cards?: (deps: BridgeDeps) => BridgeCards;
  /** Defaults to the tunnel / Tailscale / localhost link notifications use; tests pin it. */
  sessionLink?: (providerId: string, sessionId: string) => Promise<string>;
  /** The same, for a chat of any project (a watched chat's card, `/status`). */
  chatLink?: (project: string, providerId: string | null, sessionId: string) => Promise<string>;
  /** Whether the user is at PPM; tests pass one with their own clock and presence. */
  silence?: TelegramSilence;
  /** When a silent card's reminder is due, and whether quiet hours are on then (tests). */
  reminders?: { clock?: AssistantClock; quietEnd?: () => number | null; delayMs?: number };
  /** `/tasks` and the created-task cards: their clock, the manager wake, the task link (tests). */
  tasks?: Partial<Pick<TaskTelegramDeps, "clock" | "wake" | "hasManager">> & Partial<Pick<TaskCreatedDeps, "taskLink" | "chatsOf">>
    & Partial<Pick<TaskMessageDeps, "forward">>;
  /** `/team`: the chart, the feature switch and the member link (tests stand in for them). */
  team?: Partial<Pick<TeamDeps, "enabled" | "loadView" | "chatLink" | "detail">>;
  /** Voice messages: Whisper, the clean-up and the feature switch; tests stand in for all three. */
  voice?: TelegramVoiceDeps;
  /** The pinned card desk: its switch, where its message ids are kept and its clock (tests). */
  desk?: Partial<Pick<CardsDeskDeps, "enabled" | "store" | "clock" | "timing">>;
}

function bridgeConfig(): Pick<PPMBotConfig, "enabled" | "show_tool_calls" | "debounce_ms">
  & { quiet_while_in_ppm: boolean; card_reminders: boolean; card_reminder_minutes: number; card_desk?: boolean } {
  const c = configService.get("clawbot") as Partial<PPMBotConfig> | undefined;
  const reminders = cardReminderSettings();
  return {
    enabled: c?.enabled === true,
    show_tool_calls: c?.show_tool_calls !== false,
    debounce_ms: typeof c?.debounce_ms === "number" ? c.debounce_ms : 2000,
    quiet_while_in_ppm: quietWhileInPpm(),
    card_reminders: reminders.enabled,
    card_reminder_minutes: reminders.minutes,
    // Only once chosen: an unset switch is a question still to be asked, not an answer of "off".
    ...(typeof c?.card_desk === "boolean" ? { card_desk: c.card_desk } : {}),
  };
}

/** Everything one running bridge holds; gone when it stops. */
interface Running {
  poller: AssistantTelegramPoller;
  queue: AssistantTelegramSendQueue;
  state: BridgeStateStore;
  inbound: AssistantTelegramInbound;
  mirror: AssistantTelegramMirror;
  relay: AssistantTelegramRelay;
  dbNotices: AssistantTelegramDbNotices;
  cards: BridgeCards;
  codes: ButtonCodes<BridgeAction>;
  reminders: CardReminders;
  desk: AssistantTelegramCardsDesk;
  tasks: AssistantTelegramTasks;
  team: AssistantTelegramTeam;
  client: TelegramBotClient;
  taskCreated: AssistantTelegramTaskCreated;
  settingsChanges: AssistantTelegramSettingsChanges;
  taskMessages: AssistantTelegramTaskMessages;
  offs: Array<() => void>;
}

export class AssistantTelegramBridge {
  private run: Running | null = null;

  get running(): boolean {
    return this.run !== null;
  }

  /** Why the bot could not be read, for Settings. */
  get lastError(): string | null {
    return this.run?.poller.lastError ?? null;
  }

  async start(opts: BridgeStartOptions = {}): Promise<void> {
    if (this.run) return;
    const token = opts.token ?? getPPMBotBot().bot_token;
    if (!BOT_TOKEN_RE.test(token)) throw new Error("PPM Assistant has no Telegram bot token");
    const now = opts.now ?? Date.now;
    const client = new TelegramBotClient(token, { editIntervalMs: EDIT_INTERVAL_MS, ...opts.client });
    const queue = new AssistantTelegramSendQueue(client, { canSend: canSendTo, now, ...(opts.scaleDelay ? { scaleDelay: opts.scaleDelay } : {}) });
    const state = new BridgeStateStore(readBridgeState(client.botId));
    const codes = new ButtonCodes<BridgeAction>({ now });
    const links = { sessionLink: opts.sessionLink ?? assistantSessionLink, chatLink: opts.chatLink ?? chatLink };
    const silence = opts.silence ?? new TelegramSilence();
    let restoreDesk: (chatId: string) => Promise<void> = async () => {};
    const desk = new AssistantTelegramCardsDesk({
      queue, codes, store: configCardDeskStore(client.botId), restore: (chatId) => restoreDesk(chatId), ...opts.desk,
    });
    const reminders = new CardReminders({ queue, deskMessage: (chatId) => desk.messageOf(chatId), ...opts.reminders });
    const cards = (opts.cards ?? ((deps) => new AssistantTelegramCards(deps)))({ queue, state, codes, now, ...links, silence, reminders, desk });
    const relay = new AssistantTelegramRelay({
      queue, chatLink: links.chatLink, relayCard: (chatId, card) => cards.relayed(chatId, card), silence,
    });
    const dbNotices = new AssistantTelegramDbNotices({ queue, chatLink: links.chatLink, silence, reminders, desk });
    const mirror = new AssistantTelegramMirror({
      queue, state, codes, now, cards, silence,
      showToolCalls: () => bridgeConfig().show_tool_calls,
      onTurnDelivered: (sessionId) => markRead(sessionId),
      turnUntrusted: (sessionId) => assistantTurnProvenance.provenance(sessionId).untrusted,
    });
    const managerCards = new AssistantTelegramManagerCards({
      queue, codes, ...links, silence, reminders, desk,
      relayCard: (chatId, card) => cards.relayed(chatId, card),
      isShowing: (chatId, requestId) => cards.isShowing(chatId, requestId),
    });
    restoreDesk = (chatId) => managerCards.restoreDesk(chatId);
    const cardFollowups = new AssistantTelegramCardFollowups({
      queue, chatLink: links.chatLink, silence,
      // A new card that went under the user's reply is the whole answer there.
      threadedIn: (cardId, chatId) => managerCards.threadedIn(cardId, chatId),
    });
    const replyTo = (chatId: string, html: string, markup?: InlineKeyboardMarkup) =>
      queue.enqueue(chatId, sendMessageTask(queue, chatId, { html, ...(markup ? { markup } : {}) }, { label: "card reply" }));
    const cardReplies = new AssistantTelegramCardReplies({ codes, reply: replyTo });
    const tasks = new AssistantTelegramTasks({ queue, codes, ...opts.tasks });
    const taskCreated = new AssistantTelegramTaskCreated({ queue, codes, ...opts.tasks });
    const settingsChanges = new AssistantTelegramSettingsChanges({ queue, codes });
    const team = new AssistantTelegramTeam({ queue, codes, chatLink: links.chatLink, ...opts.team });
    const taskMessages = new AssistantTelegramTaskMessages({
      queue, codes, ...(opts.tasks?.clock ? { clock: opts.tasks.clock } : {}), ...(opts.tasks?.forward ? { forward: opts.tasks.forward } : {}),
      taskAt: (chatId, messageId) => tasks.taskAt(chatId, messageId) ?? taskCreated.taskAt(chatId, messageId),
    });
    // The chat's answer to those words comes back under the user's message.
    const taskFollowups = new AssistantTelegramTaskFollowups({
      queue, chatLink: links.chatLink, silence,
      remember: (chatId, messageId, taskId, to) => taskMessages.remember(chatId, messageId, taskId, to),
      threadedIn: (cardId, chatId) => managerCards.threadedIn(cardId, chatId),
    });
    let poller: AssistantTelegramPoller | null = null;
    const inbound = new AssistantTelegramInbound({
      client, token, queue, codes, now,
      debounceMs: () => opts.debounceMs ?? bridgeConfig().debounce_ms,
      delivered: (id) => poller?.delivered(id),
      pressCard: (chatId, press, group, cq) => cards.press(chatId, press, group, cq),
      typedAnswer: (chatId, m) => cards.typed?.(chatId, m) ?? null,
      wantsTypedAnswer: (chatId, replyTo) => cards.wantsWords?.(chatId, replyTo) ?? false,
      switchSession: (chatId, sessionId) => this.switchSession(chatId, sessionId),
      relayCard: (chatId, card) => cards.relayed(chatId, card),
      pressManagerCard: (chatId, press, group) => cardReplies.press(chatId, press, group),
      pressTask: async (chatId, press, group, cq) => {
        if (press.op === "undo_history") return pressTaskCardUndo(chatId, press, group, cq, { codes, queue });
        // Not the card's own buttons: the card stays as it is, and its buttons keep working.
        // The newest "your next message goes to…" wins: a task's chat takes it from a question card's Other.
        if (press.op === "about" || press.op === "ask") cards.stopTyped?.(chatId);
        if (press.op === "about" || press.op === "ask" || press.op === "about_cancel") return taskMessages.press(chatId, press, group);
        if (taskCreated.owns(press.ref)) return taskCreated.press(chatId, press, group);
        return tasks.press(chatId, press, group, cq);
      },
      pressSettings: (chatId, press, group) => settingsChanges.press(chatId, press, group),
      showTasks: (chatId, args, reply) => tasks.showDeck(chatId, args, reply),
      pressTeam: (chatId, press, group) => team.press(chatId, press, group),
      showTeam: (chatId, args, reply) => team.show(chatId, args, reply),
      desk: {
        press: (chatId, press, group) => desk.press(chatId, press, group),
        movedMessage: (chatId, messageId) => desk.movedMessage(chatId, messageId),
        replyFor: (chatId, messageId, input) => desk.replyFor(chatId, messageId, input),
        cardMessage: (chatId, key) => desk.cardMessage(chatId, key),
        resend: (chatId) => desk.resend(chatId),
        pressedOn: (chatId, messageId) => desk.pressedOn(chatId, messageId),
        redraw: (chatId) => desk.redraw(chatId),
      },
      taskWords: { wants: (chatId, replyTo) => taskMessages.wants(chatId, replyTo), take: (chatId, m, aim) => taskMessages.take(chatId, m, aim) },
      replyToCard: (chatId, m) => cardReplies.reply(chatId, m),
      isCardMessage: (chatId, messageId) => cardReplies.isCardMessage(chatId, messageId),
      cardOf: (chatId, messageId) => {
        const row = findCardByTelegramRef(chatId, messageId);
        return row ? assistantCards.toCard(row) : null;
      },
      answerOf: (chatId, messageId) => answerMessage(chatId, messageId),
      boundSessionOf: (chatId) => boundSession(chatId)?.sessionId ?? null,
      voice: opts.voice ?? defaultTelegramVoiceDeps,
    });
    poller = new AssistantTelegramPoller(client, state, (update) => inbound.dispatch(update), undefined, telegramReadLease(client.botId));
    const offs = [
      // A chat just connected or bound: a manager chat's card made before it could be reached goes now.
      onBindingChanged(() => { mirror.invalidate(); cardOutbound.catchUp(); }),
      addNotificationSuppressor((sessionId) => mirror.telling(sessionId) || recentlyTold(queue, sessionId)),
      // A manager chat's approval or question is on the phone as a card already (unless quiet
      // hours hold it): its push would say the same thing twice. Nothing else is held back.
      addNotificationSuppressor((sessionId, kind) => kind === "approval" && managerCardReachesPhone(sessionId, managerCards)),
      () => cardOutbound.detach(managerCards),
      // A database change's notice has no end of its own here: its card's end is the chat's.
      chatLifecycle.on("approval_resolved", (p) => desk.removeEverywhere(`db:${p.requestId}`)),
      () => taskCreated.detach(),
      () => settingsChanges.detach(),
      () => tasks.stop(),
      () => team.stop(),
      () => taskMessages.stop(),
      () => detachTaskFollowupSink(taskFollowups),
      () => detachCardFollowupSink(cardFollowups),
      // The Assistant's answer to a voice note, read aloud on this host, goes back as a voice note.
      onVoiceReplyReady((e) => { deliverTelegramVoiceReply(e, { queue }); }),
    ];
    cardOutbound.attach(managerCards);
    attachCardFollowupSink(cardFollowups);
    attachTaskFollowupSink(taskFollowups);
    taskCreated.attach();
    settingsChanges.attach();
    this.run = { poller, queue, state, inbound, mirror, relay, dbNotices, cards, codes, reminders, desk, tasks, team, client, taskCreated, settingsChanges, taskMessages, offs };

    recoverInterrupted(queue, state);
    mirror.attach();
    relay.attach();
    dbNotices.attach();
    assistantBridgeReading(token);
    void desk.start(reachableChats().map((c) => c.chatId).filter(canSendTo))
      .catch((e) => log.warn(`card desk not started: ${(e as Error).message}`));
    void client.setMyCommands(botCommands());
    log.info(`Reading Telegram bot ${client.botId}`);
    poller.start(opts.pollTimeoutS ?? POLL_TIMEOUT_S);
  }

  async stop(): Promise<void> {
    const run = this.run;
    if (!run) return;
    this.run = null;
    for (const off of run.offs) off();
    run.relay.detach();
    run.dbNotices.detach();
    run.mirror.detach();
    run.reminders.clear();
    run.desk.stop();
    run.inbound.stop();
    await run.poller.stop();
    run.queue.stop();
    assistantBridgeReading(null);
    log.info("Stopped reading Telegram");
  }

  /** The chat was disconnected: unbound, and nothing more is sent to it — not even what was queued. */
  forgetChat(chatId: string): void {
    unbindChat(chatId);
    const run = this.run;
    if (!run) return;
    run.queue.forget(chatId, "chat disconnected");
    run.mirror.forgetChat(chatId);
    run.cards.forgetChat(chatId);
    run.desk.forgetChat(chatId);
    run.tasks.forgetChat(chatId);
    run.team.forgetChat(chatId);
    run.taskCreated.forgetChat(chatId);
    run.settingsChanges.forgetChat(chatId);
    run.taskMessages.forgetChat(chatId);
    run.codes.dropChat(chatId);
    run.inbound.forgetChat(chatId);
    run.state.forgetChat(chatId);
  }

  /**
   * A manager's `open_for_user` when the user answered it from Telegram: one message with the link
   * (a button when the address is public https, else in the text). False when the bot is not
   * running or that chat is not connected, so nothing was queued.
   */
  sendLink(chatId: string, label: string, url: string): boolean {
    const run = this.run;
    if (!run || !canSendTo(chatId)) return false;
    const link = placeLink(url, label);
    const html = link.inline ?? `<b>${escapeTelegramHtml(label)}</b>`;
    run.queue.enqueue(chatId, sendMessageTask(run.queue, chatId, {
      html, ...(link.button ? { markup: { inline_keyboard: [[link.button]] } } : {}),
    }, { label: "open for user", ifMaybeSent: "drop" }));
    return true;
  }

  /** The agent org chart's switch moved: the bot's menu gains or loses `/team` now. */
  refreshCommands(): void {
    const client = this.run?.client;
    if (client) void client.setMyCommands(botCommands()).catch(() => {});
  }

  /** The pinned card desk's switch moved (Settings, or the feature's question): applied now. */
  refreshCardDesk(): void {
    void this.run?.desk.refresh();
  }

  /** Test hook: resolves once what has arrived was handled and what was queued was sent. */
  async settle(): Promise<void> {
    await this.run?.inbound.settle();
    await this.run?.queue.whenIdle();
  }

  private switchSession(chatId: string, sessionId: string): string {
    const queue = this.run?.queue;
    try {
      const binding = bindChat(chatId, sessionId);
      // The name `/sessions` showed: the user's rename, else the provider's title (its first message).
      void assistantSessionTitle(binding.sessionId, binding.providerId).catch(() => null).then((found) => {
        const title = redactForTelegram(found || getSessionTitle(sessionId) || "that conversation");
        queue?.enqueue(chatId, sendMessageTask(queue, chatId, { html: `Now talking to <b>${escapeTelegramHtml(title)}</b>.` }, { label: "switched" }));
      });
      return "Switched.";
    } catch (e) {
      return e instanceof BindingError ? e.message : "Could not switch.";
    }
  }
}

/**
 * A push for a bound session says nothing the phone was not just told. The answer being written
 * right now is the mirror's to know (`telling`); this covers what was sent a moment ago.
 */
function recentlyTold(queue: AssistantTelegramSendQueue, sessionId: string): boolean {
  const now = Date.now();
  return telegramChatsBoundTo(sessionId).some((chatId) =>
    canSendTo(chatId) && now - (queue.lastSentAt(chatId) ?? -Infinity) < SUPPRESS_WINDOW_MS);
}

/** Whether a manager chat's request goes to the phone as a card right now. */
function managerCardReachesPhone(sessionId: string, sink: AssistantTelegramManagerCards): boolean {
  return managerChats.isManagerChat(sessionId) && sink.ready() && currentQuietWindowEnd() === null;
}

/** The answer is on the phone: the session is read. */
function markRead(sessionId: string): void {
  try {
    clearSessionUnread(sessionId);
    broadcastGlobalEvent({ type: "session:unread_changed", sessionId, unreadCount: 0, unreadType: null, projectName: ASSISTANT_PROJECT_NAME });
  } catch (e) {
    log.warn(`Could not mark session ${sessionId} read: ${(e as Error).message}`);
  }
}

/** Answers PPM was writing and cards it was showing when it stopped: nothing will finish them. */
function recoverInterrupted(queue: AssistantTelegramSendQueue, state: BridgeStateStore): void {
  for (const [chatId, msgs] of Object.entries(state.takeAll())) {
    for (const id of msgs.render) {
      let attempts = 0;
      queue.enqueue(chatId, {
        final: true, label: "restart note",
        run: async (c) => outcomeOf(await c.editMessageText(chatId, id, RESTARTED_TEXT, { final: true }), ++attempts),
      });
    }
    for (const id of msgs.cards) {
      let attempts = 0;
      queue.enqueue(chatId, {
        final: true, label: "expired card",
        run: async (c) => outcomeOf(await c.editMessageReplyMarkup(chatId, id, null), ++attempts),
      });
    }
  }
}

/** The one bridge this server runs. */
export const assistantTelegramBridge = new AssistantTelegramBridge();

export { bridgeConfig as assistantTelegramConfig };
