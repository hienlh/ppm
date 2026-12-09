/**
 * What the Telegram bridge must remember across a restart, in the `assistant_telegram_state`
 * config row (one JSON value, so no migration):
 *
 * - `offset`: the first update not yet handed on. Telegram forgets an update once a poll asks
 *   past it, so the bridge never asks past one still waiting in its debounce.
 * - `handled`: updates at or past `offset` that were handed on already. The offset cannot pass
 *   them while an older one still waits, so after a restart Telegram returns them again; without
 *   this list each would reach the Assistant a second time. Dropped once the offset passes them.
 * - `messages`: `<chat>:<message id>` of the last messages handed on, so the same message
 *   arriving under another update id is not handled twice either.
 * - per chat, the messages it was still writing (`render`) and the cards whose buttons were
 *   live (`cards`). After a restart nothing will finish them: the answers are marked as cut off
 *   and the buttons taken away, rather than left looking alive.
 */
import { getConfigValue, setConfigValue } from "../db.service.ts";
import type { TelegramUpdate } from "../telegram/telegram-types.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("assistant-telegram");

export const BRIDGE_STATE_ROW = "assistant_telegram_state";

/** Bounds a corrupt or runaway row: no chat has this many messages in flight. */
const MAX_IDS_PER_CHAT = 200;
/** Handed-on updates kept past the offset; past this the oldest go (the offset passes them soon). */
export const MAX_HANDLED_UPDATES = 500;
/** Handed-on messages remembered by chat and message id. */
export const MAX_HANDLED_MESSAGES = 200;

export interface ChatMessages {
  render: number[];
  cards: number[];
}

export interface BridgeState {
  /**
   * The bot the rest belongs to. Update ids count per bot, so another bot's offset would skip (or
   * re-read) this one's updates, and its message ids name messages this bot cannot edit.
   */
  botId?: string;
  offset: number;
  chats: Record<string, ChatMessages>;
  /** Update ids at or past `offset` already handed on, ascending. */
  handled?: number[];
  /** `<chat>:<message id>` of the messages handed on most recently, oldest first. */
  messages?: string[];
}

const MESSAGE_KEY_RE = /^-?\d+:\d+$/;

/** The key a message is remembered by, or null for an update that carries no new message. */
export function messageKeyOf(update: TelegramUpdate): string | null {
  const m = update.message;
  return m ? `${m.chat.id}:${m.message_id}` : null;
}

const ids = (value: unknown): number[] =>
  Array.isArray(value) ? value.filter((n): n is number => Number.isSafeInteger(n) && n > 0).slice(-MAX_IDS_PER_CHAT) : [];

/**
 * The stored state, or an empty one when the row is missing or not what this file writes. Given
 * `botId`, a state another bot left (the token was changed) is set aside the same way.
 */
export function readBridgeState(botId?: string): BridgeState {
  const empty = (): BridgeState => ({ ...(botId ? { botId } : {}), offset: 0, chats: {} });
  const raw = getConfigValue(BRIDGE_STATE_ROW);
  if (!raw) return empty();
  try {
    const parsed = JSON.parse(raw) as Partial<BridgeState>;
    const stored = typeof parsed.botId === "string" ? parsed.botId : undefined;
    if (botId && stored && stored !== botId) {
      log.info(`${BRIDGE_STATE_ROW} belongs to another bot; starting this one from an empty state`);
      return empty();
    }
    const chats: Record<string, ChatMessages> = {};
    for (const [chatId, value] of Object.entries(parsed.chats ?? {})) {
      if (!/^-?\d+$/.test(chatId)) continue;
      const v = value as Partial<ChatMessages>;
      chats[chatId] = { render: ids(v?.render), cards: ids(v?.cards) };
    }
    const offset = Number.isSafeInteger(parsed.offset) && (parsed.offset as number) >= 0 ? parsed.offset as number : 0;
    const owner = botId ?? stored;
    const handled = [...new Set(Array.isArray(parsed.handled) ? parsed.handled : [])]
      .filter((n): n is number => Number.isSafeInteger(n) && (n as number) >= offset)
      .sort((a, b) => a - b).slice(-MAX_HANDLED_UPDATES);
    const messages = (Array.isArray(parsed.messages) ? parsed.messages : [])
      .filter((k): k is string => typeof k === "string" && MESSAGE_KEY_RE.test(k)).slice(-MAX_HANDLED_MESSAGES);
    return {
      ...(owner ? { botId: owner } : {}), offset, chats,
      ...(handled.length ? { handled } : {}), ...(messages.length ? { messages } : {}),
    };
  } catch {
    log.warn(`${BRIDGE_STATE_ROW} is not valid JSON; starting from an empty state`);
    return empty();
  }
}

/** Holds the state in memory and writes the row on every change (each is a handful of bytes). */
export class BridgeStateStore {
  private state: BridgeState;

  constructor(initial: BridgeState = readBridgeState()) {
    this.state = initial;
  }

  get offset(): number {
    return this.state.offset;
  }

  setOffset(offset: number): void {
    if (offset === this.state.offset) return;
    this.state.offset = offset;
    // The offset confirms everything before it to Telegram: nothing there comes back to skip.
    if (this.state.handled?.length) this.state.handled = this.state.handled.filter((id) => id >= offset);
    this.save();
  }

  /** Whether this update, or the message it carries, was handed on already (before a restart too). */
  wasHandled(update: TelegramUpdate): boolean {
    if (this.state.handled?.includes(update.update_id)) return true;
    const key = messageKeyOf(update);
    return key !== null && !!this.state.messages?.includes(key);
  }

  /** The update was handed on: never hand it on again. Both lists are bounded. */
  markHandled(updateId: number, messageKey: string | null): void {
    if (updateId >= this.state.offset && !this.state.handled?.includes(updateId)) {
      this.state.handled = [...(this.state.handled ?? []), updateId].sort((a, b) => a - b).slice(-MAX_HANDLED_UPDATES);
    }
    if (messageKey && !this.state.messages?.includes(messageKey)) {
      this.state.messages = [...(this.state.messages ?? []), messageKey].slice(-MAX_HANDLED_MESSAGES);
    }
    this.save();
  }

  add(chatId: string, kind: keyof ChatMessages, messageId: number): void {
    const chat = this.state.chats[chatId] ??= { render: [], cards: [] };
    if (chat[kind].includes(messageId)) return;
    chat[kind] = [...chat[kind], messageId].slice(-MAX_IDS_PER_CHAT);
    this.save();
  }

  remove(chatId: string, kind: keyof ChatMessages, messageId: number): void {
    const chat = this.state.chats[chatId];
    if (!chat?.[kind].includes(messageId)) return;
    chat[kind] = chat[kind].filter((id) => id !== messageId);
    if (!chat.render.length && !chat.cards.length) delete this.state.chats[chatId];
    this.save();
  }

  /** Every chat's unfinished messages, removed from the state. */
  takeAll(): Record<string, ChatMessages> {
    const chats = this.state.chats;
    this.state.chats = {};
    this.save();
    return chats;
  }

  /** Drops what is remembered for one chat (it was disconnected). */
  forgetChat(chatId: string): void {
    if (!(chatId in this.state.chats)) return;
    delete this.state.chats[chatId];
    this.save();
  }

  private save(): void {
    try {
      setConfigValue(BRIDGE_STATE_ROW, JSON.stringify(this.state));
    } catch (e) {
      // Losing this costs a message that stays "…" after a crash, never a message or an answer.
      log.warn(`Could not save ${BRIDGE_STATE_ROW}: ${(e as Error).message}`);
    }
  }
}
