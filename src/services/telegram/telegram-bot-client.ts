/**
 * One Telegram bot, as the rest of PPM talks to it: long-polling for messages and button
 * presses, sending and editing HTML messages, inline keyboards, and downloading what a person
 * sent.
 *
 * Telegram's limits are handled here so no caller has to: a 429 is waited out once (Telegram
 * says how long; an edit may ask for the 429 back instead), a message Telegram cannot parse as
 * HTML is resent as plain text rather than lost, and repeated edits of one message are spaced
 * out, because editing a streaming answer on every delta is exactly what draws a 429.
 *
 * The token is in every URL, so nothing here logs a URL or a raw fetch error: a failure is
 * logged as the method, Telegram's error code and its description.
 */
import { createLogger } from "../logger.ts";
import { turnSecretScrubber } from "../vault/turn-secret-scrubber.ts";
import { BOT_TOKEN_RE, botFileUrl, botMethodUrl, scrubToken } from "./telegram-api-base.ts";
import { scrubVaultForTelegramHtml, splitTelegramHtml, stripTelegramHtml } from "./telegram-html-format.ts";
import {
  MAX_TELEGRAM_ALBUM, MAX_TELEGRAM_CAPTION, MAX_TELEGRAM_PHOTO_BYTES, MAX_TELEGRAM_UPLOAD_BYTES, mediaFamily, type TelegramMediaAs,
} from "./telegram-media-limits.ts";
import type {
  InlineKeyboardMarkup,
  TelegramApiResult,
  TelegramBotCommand,
  TelegramChatAction,
  TelegramFile,
  TelegramMessage,
  TelegramUpdate,
} from "./telegram-types.ts";

const log = createLogger("telegram");

/** What every call resolves to. `errorCode` is null when Telegram was never reached. */
export type TelegramCallResult<T> =
  | { ok: true; result: T }
  | {
    ok: false; errorCode: number | null; description: string; retryAfter?: number;
    /**
     * Telegram was not heard from, but the request may well have reached it: the call timed out or
     * the connection dropped after it was opened. Sending the same message again can then deliver
     * it twice, because the Bot API has no idempotency key. A failure before any connection (refused,
     * no DNS) leaves this unset: nothing was sent.
     */
    maybeSent?: true;
  };

/** An edit skipped because the same message was edited less than the interval ago. */
export type TelegramEditResult = TelegramCallResult<true> | { ok: false; throttled: true };

export interface TelegramBotClientOptions {
  /** Least time between two edits of one message; a `final` edit ignores it. Default 1 s. */
  editIntervalMs?: number;
  /** Longest `retry_after` that is waited out; a longer one fails the call. Default 30 s. */
  maxRetryAfterS?: number;
  /** Per-request deadline for everything but `getUpdates`, `sendMessage` and downloads. Default 10 s. */
  requestTimeoutMs?: number;
  /**
   * Deadline for `sendMessage`. Longer than other calls (default 30 s): a send that times out may
   * still be delivered, and a slow Telegram answering late is better than a resend that duplicates.
   */
  sendTimeoutMs?: number;
  /** How a wait is slept; tests replace it to avoid real delays. */
  sleep?: (ms: number) => Promise<void>;
}

const UPDATE_TYPES = ["message", "callback_query"] as const;
const DOWNLOAD_TIMEOUT_MS = 30_000;
const UPLOAD_TIMEOUT_MS = 60_000;
// Telegram's own limits live in `telegram-media-limits.ts`; re-exported for the callers that read them here.
export { MAX_TELEGRAM_ALBUM, MAX_TELEGRAM_CAPTION, MAX_TELEGRAM_PHOTO_BYTES, MAX_TELEGRAM_UPLOAD_BYTES } from "./telegram-media-limits.ts";

/** One picture to upload: its bytes, a file name Telegram shows, and an HTML caption. */
export interface TelegramPhotoUpload {
  bytes: Uint8Array;
  filename: string;
  caption?: string;
}
/** One file to upload with the call that shows it best (`telegramFilePlan` picks it). */
export interface TelegramFileUpload {
  method: "sendPhoto" | "sendVideo" | "sendAudio" | "sendDocument";
  bytes: Uint8Array;
  filename: string;
  /** The file's type as sniffed; sent as the part's type. */
  mime: string;
  /** HTML; cut to Telegram's caption length. */
  caption?: string;
}

/** One file of a `sendMediaGroup`, with how Telegram is to show it. */
export interface TelegramMediaUpload {
  as: TelegramMediaAs;
  bytes: Uint8Array;
  filename: string;
  mime: string;
  /** HTML; cut to Telegram's caption length. */
  caption?: string;
}

/** Why Telegram would refuse this group, or null when it takes it. */
export function mediaGroupRefusal(items: readonly TelegramMediaUpload[]): string | null {
  if (items.length < 2 || items.length > MAX_TELEGRAM_ALBUM) return `between 2 and ${MAX_TELEGRAM_ALBUM} files per group`;
  if (new Set(items.map((i) => mediaFamily(i.as))).size > 1) return "photos and videos, documents, and audio cannot share a group";
  for (const item of items) {
    const limit = item.as === "photo" ? MAX_TELEGRAM_PHOTO_BYTES : MAX_TELEGRAM_UPLOAD_BYTES;
    if (item.bytes.byteLength === 0 || item.bytes.byteLength > limit) return `file must be 1 byte to ${limit / (1024 * 1024)} MB as ${item.as}`;
  }
  return null;
}

/**
 * How long an upload of `bytes` may take: a minute, plus a second for every 200 KB (a slow uplink
 * sends 50 MB in about four minutes), at most ten minutes.
 */
export function uploadTimeoutMs(bytes: number): number {
  return Math.min(10 * 60_000, UPLOAD_TIMEOUT_MS + Math.ceil(bytes / (200 * 1024)) * 1000);
}
/** Edit timestamps older than this are dropped once the map grows: the message is long done. */
const EDIT_MEMORY_MS = 60_000;
const EDIT_MEMORY_LIMIT = 500;
/** A path `getFile` returns looks like `photos/file_12.jpg`; anything else is not fetched. */
const FILE_PATH_RE = /^[\w-]+(?:\/[\w.-]+)*$/;


/**
 * Every text PPM sends to Telegram goes through the vault's scrubber: a value of the secure or
 * sealed tier an AI read in the last minutes is replaced by `[vault:<name>]`, whatever chat or
 * relay is sending it. A fallback; the vault's own rules keep those values off Telegram first.
 */
function scrubText(v: string): string {
  return scrubVaultForTelegramHtml(v);
}

/** A caption scrubbed of vault values, then cut whole where a tag or an entity closes. */
function captionHtml(caption?: string): string | undefined {
  return caption ? splitTelegramHtml(scrubText(caption), MAX_TELEGRAM_CAPTION)[0] : undefined;
}

/** The fields every upload carries: the chat, silence, and the message it answers. */
function uploadForm(chatId: number | string, options: { replyTo?: number; silent?: boolean }): FormData {
  const f = new FormData();
  f.set("chat_id", String(chatId));
  if (options.silent) f.set("disable_notification", "true");
  if (options.replyTo) f.set("reply_parameters", JSON.stringify({ message_id: options.replyTo, allow_sending_without_reply: true }));
  return f;
}

function withoutVaultValues(body: Record<string, unknown>): Record<string, unknown> {
  if (!turnSecretScrubber.any()) return body;
  let out = body;
  for (const key of ["text", "caption"] as const) {
    const v = out[key];
    if (typeof v !== "string") continue;
    const scrubbed = scrubText(v);
    if (scrubbed !== v) out = { ...out, [key]: scrubbed };
  }
  return out;
}

export class TelegramBotClient {
  private readonly token: string;
  private readonly editIntervalMs: number;
  private readonly maxRetryAfterS: number;
  private readonly requestTimeoutMs: number;
  private readonly sendTimeoutMs: number;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly lastEdit = new Map<string, number>();

  constructor(token: string, options: TelegramBotClientOptions = {}) {
    if (!BOT_TOKEN_RE.test(token)) throw new Error("Invalid Telegram bot token format");
    this.token = token;
    this.editIntervalMs = options.editIntervalMs ?? 1000;
    this.maxRetryAfterS = options.maxRetryAfterS ?? 30;
    this.requestTimeoutMs = options.requestTimeoutMs ?? 10_000;
    this.sendTimeoutMs = options.sendTimeoutMs ?? 30_000;
    this.sleep = options.sleep ?? ((ms) => Bun.sleep(ms));
  }

  /** The bot's id: the digits before the token's colon. Safe to log. */
  get botId(): string {
    return this.token.slice(0, this.token.indexOf(":"));
  }

  /**
   * Long-poll for messages and button presses. `offset` confirms every update before it.
   * Failures are returned, not logged: the poll loop decides how loudly to report a refusal.
   */
  getUpdates(offset: number, timeoutS: number, signal?: AbortSignal): Promise<TelegramCallResult<TelegramUpdate[]>> {
    const deadline = AbortSignal.timeout((timeoutS + 10) * 1000);
    return this.call<TelegramUpdate[]>(
      "getUpdates",
      { offset, timeout: timeoutS, allowed_updates: UPDATE_TYPES },
      { signal: signal ? AbortSignal.any([signal, deadline]) : deadline, quiet: true },
    );
  }

  sendMessage(
    chatId: number | string,
    html: string,
    options: { replyMarkup?: InlineKeyboardMarkup; replyTo?: number; silent?: boolean } = {},
  ): Promise<TelegramCallResult<TelegramMessage>> {
    return this.call<TelegramMessage>("sendMessage", {
      chat_id: chatId,
      text: html,
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
      ...(options.replyMarkup ? { reply_markup: options.replyMarkup } : {}),
      ...(options.replyTo ? { reply_parameters: { message_id: options.replyTo, allow_sending_without_reply: true } } : {}),
      // Delivered without a sound or vibration: the message is there, the phone stays still.
      ...(options.silent ? { disable_notification: true } : {}),
    }, { timeoutMs: this.sendTimeoutMs });
  }

  /**
   * Upload pictures: one as `sendPhoto`, two to ten as one album (`sendMediaGroup`), each with its
   * own HTML caption. Resolves with the messages Telegram made. A caption Telegram cannot parse
   * is not retried as plain text here: the caller writes captions from escaped text only.
   */
  sendPhotos(
    chatId: number | string,
    photos: TelegramPhotoUpload[],
    options: { silent?: boolean } = {},
  ): Promise<TelegramCallResult<TelegramMessage[]>> {
    if (photos.length === 0 || photos.length > MAX_TELEGRAM_ALBUM) {
      return Promise.resolve({ ok: false, errorCode: 400, description: `between 1 and ${MAX_TELEGRAM_ALBUM} photos per call` });
    }
    if (photos.some((p) => p.bytes.byteLength > MAX_TELEGRAM_PHOTO_BYTES)) {
      return Promise.resolve({ ok: false, errorCode: 400, description: "photo larger than 10 MB" });
    }
    // Cut where a tag or an entity is whole and closed again, never mid-`&amp;`: Telegram refuses
    // a caption it cannot parse, and the picture with it. Scrubbed of vault values first, so the
    // cut never splits one.
    const caption = (c?: string) => {
      const cut = c ? splitTelegramHtml(scrubText(c), MAX_TELEGRAM_CAPTION)[0] : undefined;
      return cut ? { caption: cut, parse_mode: "HTML" } : {};
    };
    const form = (): FormData => {
      const f = new FormData();
      f.set("chat_id", String(chatId));
      if (options.silent) f.set("disable_notification", "true");
      if (photos.length === 1) {
        const p = photos[0]!;
        f.set("photo", new Blob([new Uint8Array(p.bytes)], { type: "image/png" }), p.filename);
        const c = caption(p.caption);
        if (c.caption) { f.set("caption", c.caption); f.set("parse_mode", "HTML"); }
        return f;
      }
      f.set("media", JSON.stringify(photos.map((p, i) => ({ type: "photo", media: `attach://photo${i}`, ...caption(p.caption) }))));
      photos.forEach((p, i) => f.set(`photo${i}`, new Blob([new Uint8Array(p.bytes)], { type: "image/png" }), p.filename));
      return f;
    };
    const method = photos.length === 1 ? "sendPhoto" : "sendMediaGroup";
    return this.upload<TelegramMessage | TelegramMessage[]>(method, form).then((res) =>
      res.ok ? { ok: true as const, result: Array.isArray(res.result) ? res.result : [res.result] } : res);
  }

  /**
   * Upload one file of a card: a picture as a photo, an MP4 as a video Telegram plays in place, or
   * anything as a document, answering the card's message when `replyTo` is set. Refused here,
   * before anything is sent, when it is over the call's limit (10 MB a photo, 50 MB otherwise).
   */
  sendFile(
    chatId: number | string,
    file: TelegramFileUpload,
    options: { replyTo?: number; silent?: boolean } = {},
  ): Promise<TelegramCallResult<TelegramMessage>> {
    const limit = file.method === "sendPhoto" ? MAX_TELEGRAM_PHOTO_BYTES : MAX_TELEGRAM_UPLOAD_BYTES;
    if (file.bytes.byteLength === 0 || file.bytes.byteLength > limit) {
      return Promise.resolve({ ok: false, errorCode: 400, description: `file must be 1 byte to ${limit / (1024 * 1024)} MB for ${file.method}` });
    }
    const field = { sendPhoto: "photo", sendVideo: "video", sendAudio: "audio", sendDocument: "document" }[file.method];
    const form = (): FormData => {
      const f = uploadForm(chatId, options);
      if (file.method === "sendVideo") f.set("supports_streaming", "true");
      const caption = captionHtml(file.caption);
      if (caption) { f.set("caption", caption); f.set("parse_mode", "HTML"); }
      f.set(field, new Blob([new Uint8Array(file.bytes)], { type: file.mime || "application/octet-stream" }), file.filename);
      return f;
    };
    return this.upload<TelegramMessage>(file.method, form, uploadTimeoutMs(file.bytes.byteLength));
  }

  /**
   * Upload 2 to 10 files as one group (`sendMediaGroup`), each with its own caption: photos and
   * videos as one album, or documents only, or audio only (Telegram mixes no other way). Refused
   * here, before anything is sent, when the group breaks those rules or a file is over its call's
   * limit. Resolves with the messages Telegram made, one per file.
   */
  sendMediaGroup(
    chatId: number | string,
    items: TelegramMediaUpload[],
    options: { replyTo?: number; silent?: boolean } = {},
  ): Promise<TelegramCallResult<TelegramMessage[]>> {
    const refusal = mediaGroupRefusal(items);
    if (refusal) return Promise.resolve({ ok: false, errorCode: 400, description: refusal });
    const form = (): FormData => {
      const f = uploadForm(chatId, options);
      f.set("media", JSON.stringify(items.map((item, i) => {
        const caption = captionHtml(item.caption);
        return {
          type: item.as, media: `attach://file${i}`,
          ...(caption ? { caption, parse_mode: "HTML" } : {}),
          ...(item.as === "video" ? { supports_streaming: true } : {}),
        };
      })));
      items.forEach((item, i) => f.set(`file${i}`, new Blob([new Uint8Array(item.bytes)], { type: item.mime || "application/octet-stream" }), item.filename));
      return f;
    };
    const total = items.reduce((sum, item) => sum + item.bytes.byteLength, 0);
    return this.upload<TelegramMessage[]>("sendMediaGroup", form, uploadTimeoutMs(total));
  }

  /**
   * A voice note (`sendVoice`): Ogg/Opus, which Telegram shows with a waveform and a play button.
   * `durationSec` lets the client draw the length before it downloads anything.
   */
  sendVoice(
    chatId: number | string,
    voice: { bytes: Uint8Array; filename: string; durationSec?: number; caption?: string },
    options: { replyTo?: number; silent?: boolean } = {},
  ): Promise<TelegramCallResult<TelegramMessage>> {
    if (voice.bytes.byteLength === 0 || voice.bytes.byteLength > MAX_TELEGRAM_UPLOAD_BYTES) {
      return Promise.resolve({ ok: false, errorCode: 400, description: "voice note must be 1 byte to 50 MB" });
    }
    const form = (): FormData => {
      const f = uploadForm(chatId, options);
      if (voice.durationSec !== undefined) f.set("duration", String(Math.max(1, Math.round(voice.durationSec))));
      const caption = captionHtml(voice.caption);
      if (caption) { f.set("caption", caption); f.set("parse_mode", "HTML"); }
      f.set("voice", new Blob([new Uint8Array(voice.bytes)], { type: "audio/ogg" }), voice.filename);
      return f;
    };
    return this.upload<TelegramMessage>("sendVoice", form, uploadTimeoutMs(voice.bytes.byteLength));
  }

  /** A multipart call, with the same single 429 wait as {@link call}. */
  private async upload<T>(method: string, form: () => FormData, timeoutMs: number = UPLOAD_TIMEOUT_MS): Promise<TelegramCallResult<T>> {
    const once = async (): Promise<TelegramCallResult<T>> => {
      try {
        const res = await fetch(botMethodUrl(this.token, method), {
          method: "POST", body: form(), signal: AbortSignal.timeout(timeoutMs),
        });
        let json: TelegramApiResult<T>;
        try { json = (await res.json()) as TelegramApiResult<T>; } catch {
          // As for a message: a 2xx cut off mid-answer, or a gateway timeout, may have delivered it.
          if ((res.status >= 200 && res.status < 300) || res.status === 504) {
            return { ok: false, errorCode: null, description: `answer cut off (HTTP ${res.status})`, maybeSent: true };
          }
          return { ok: false, errorCode: res.status, description: `not a Bot API answer (HTTP ${res.status})` };
        }
        if (json.ok) return { ok: true, result: json.result as T };
        return {
          ok: false, errorCode: json.error_code ?? res.status, description: json.description ?? "no description",
          ...(json.parameters?.retry_after !== undefined ? { retryAfter: json.parameters.retry_after } : {}),
        };
      } catch (e) {
        return this.networkFailure(method, e);
      }
    };
    let res = await once();
    if (!res.ok && res.errorCode === 429 && res.retryAfter !== undefined && res.retryAfter <= this.maxRetryAfterS) {
      log.warn(`${method} rate-limited: retrying in ${res.retryAfter}s`);
      await this.sleep(res.retryAfter * 1000);
      res = await once();
    }
    if (!res.ok && res.errorCode !== null) log.warn(`${method} failed: ${res.errorCode} ${res.description}`);
    return res;
  }

  /**
   * Replace a message's text. An edit within `editIntervalMs` of the last one to the same
   * message is skipped (`throttled`) — the caller's next edit carries newer text anyway — unless
   * it is `final`, which always goes. "Message is not modified" counts as success: the message
   * already says this.
   */
  async editMessageText(
    chatId: number | string,
    messageId: number,
    html: string,
    options: {
      replyMarkup?: InlineKeyboardMarkup;
      final?: boolean;
      /**
       * A 429 is returned rather than waited out and the same text sent again: for a caller that
       * redraws after the wait, so what goes out is what is true by then.
       */
      returnRateLimit?: boolean;
    } = {},
  ): Promise<TelegramEditResult> {
    const key = `${chatId}:${messageId}`;
    const now = Date.now();
    if (!options.final && now - (this.lastEdit.get(key) ?? -Infinity) < this.editIntervalMs) {
      return { ok: false, throttled: true };
    }
    this.rememberEdit(key, now, options.final === true);
    const res = await this.call<unknown>("editMessageText", {
      chat_id: chatId,
      message_id: messageId,
      text: html,
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
      ...(options.replyMarkup ? { reply_markup: options.replyMarkup } : {}),
    }, { notModifiedIsOk: true, ...(options.returnRateLimit ? { returnRateLimit: true } : {}) });
    return res.ok ? { ok: true, result: true } : res;
  }

  /** Replace the buttons under a message; `null` removes them. */
  async editMessageReplyMarkup(
    chatId: number | string,
    messageId: number,
    replyMarkup: InlineKeyboardMarkup | null,
  ): Promise<TelegramCallResult<true>> {
    const res = await this.call<unknown>("editMessageReplyMarkup", {
      chat_id: chatId,
      message_id: messageId,
      reply_markup: replyMarkup ?? { inline_keyboard: [] },
    }, { notModifiedIsOk: true });
    return res.ok ? { ok: true, result: true } : res;
  }

  /**
   * Copy messages of this chat to its bottom, in order, without uploading anything again (an album
   * stays an album). The answer is the new messages' ids, in the same order; a message that could not
   * be copied (deleted meanwhile) is left out, so the count may be smaller.
   */
  async copyMessages(chatId: number | string, messageIds: number[], options: { silent?: boolean } = {}): Promise<TelegramCallResult<number[]>> {
    const res = await this.call<Array<{ message_id: number }>>("copyMessages", {
      chat_id: chatId,
      from_chat_id: chatId,
      message_ids: messageIds,
      ...(options.silent ? { disable_notification: true } : {}),
    });
    return res.ok ? { ok: true, result: res.result.map((m) => m.message_id) } : res;
  }

  /**
   * Delete one of the bot's messages. A message already gone counts as deleted: the caller wanted
   * it gone. Telegram refuses other deletions (a message over 48 hours old, say), and the caller
   * then has to say what the message became some other way.
   */
  async deleteMessage(chatId: number | string, messageId: number): Promise<TelegramCallResult<true>> {
    const res = await this.call<unknown>("deleteMessage", { chat_id: chatId, message_id: messageId }, { goneIsOk: true });
    return res.ok ? { ok: true, result: true } : res;
  }

  /**
   * Pin one of the chat's messages. In a private chat Telegram never notifies about a pin, but it
   * does leave a "pinned" service line the bot is not told about and so cannot delete: pin once.
   */
  pinChatMessage(chatId: number | string, messageId: number): Promise<TelegramCallResult<boolean>> {
    return this.call<boolean>("pinChatMessage", { chat_id: chatId, message_id: messageId, disable_notification: true });
  }

  /** Take one message off the chat's pinned list; one already unpinned or gone counts as done. */
  async unpinChatMessage(chatId: number | string, messageId: number): Promise<TelegramCallResult<true>> {
    const res = await this.call<unknown>("unpinChatMessage", { chat_id: chatId, message_id: messageId }, { goneIsOk: true });
    return res.ok ? { ok: true, result: true } : res;
  }

  /** Stop the spinner on the pressed button; `text` shows as a short toast. */
  answerCallbackQuery(callbackQueryId: string, text?: string): Promise<TelegramCallResult<boolean>> {
    return this.call<boolean>("answerCallbackQuery", {
      callback_query_id: callbackQueryId,
      ...(text ? { text } : {}),
    });
  }

  sendChatAction(chatId: number | string, action: TelegramChatAction = "typing"): Promise<TelegramCallResult<boolean>> {
    return this.call<boolean>("sendChatAction", { chat_id: chatId, action });
  }

  setMyCommands(commands: TelegramBotCommand[]): Promise<TelegramCallResult<boolean>> {
    return this.call<boolean>("setMyCommands", { commands });
  }

  getFile(fileId: string): Promise<TelegramCallResult<TelegramFile>> {
    return this.call<TelegramFile>("getFile", { file_id: fileId });
  }

  /**
   * Download a file `getFile` returned a path for, refusing anything over `maxBytes` — by its
   * declared length when the server sends one, and by counting otherwise, so a lying or absent
   * `Content-Length` cannot make PPM hold more than it agreed to.
   */
  async downloadFile(filePath: string, maxBytes: number, signal?: AbortSignal): Promise<TelegramCallResult<Uint8Array>> {
    if (!FILE_PATH_RE.test(filePath) || filePath.split("/").includes("..")) {
      return { ok: false, errorCode: null, description: "unexpected file path" };
    }
    const deadline = AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS);
    try {
      const res = await fetch(botFileUrl(this.token, filePath), { signal: signal ? AbortSignal.any([signal, deadline]) : deadline });
      if (!res.ok) {
        await res.body?.cancel();
        log.warn(`file download failed: ${res.status}`);
        return { ok: false, errorCode: res.status, description: `download failed (${res.status})` };
      }
      const declared = Number(res.headers.get("content-length"));
      if (declared > maxBytes) {
        await res.body?.cancel();
        return { ok: false, errorCode: null, description: "file too large" };
      }
      const parts: Uint8Array[] = [];
      let total = 0;
      if (res.body) {
        const reader = res.body.getReader();
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          total += value.byteLength;
          if (total > maxBytes) {
            await reader.cancel();
            return { ok: false, errorCode: null, description: "file too large" };
          }
          parts.push(value);
        }
      }
      const bytes = new Uint8Array(total);
      let at = 0;
      for (const part of parts) { bytes.set(part, at); at += part.byteLength; }
      return { ok: true, result: bytes };
    } catch (e) {
      return this.networkFailure("file download", e, signal?.aborted);
    }
  }

  private rememberEdit(key: string, at: number, final: boolean): void {
    if (final) {
      // The message is finished; nothing will edit it again soon.
      this.lastEdit.delete(key);
      return;
    }
    this.lastEdit.set(key, at);
    if (this.lastEdit.size > EDIT_MEMORY_LIMIT) {
      for (const [k, t] of this.lastEdit) if (at - t > EDIT_MEMORY_MS) this.lastEdit.delete(k);
    }
  }

  /**
   * The one place a Bot API request is made. A 429 within `maxRetryAfterS` is waited out and
   * the call made once more; an HTML message Telegram cannot parse is resent once as the same
   * text without markup, because a message that arrives plain beats one that never arrives.
   */
  private async call<T>(
    method: string,
    body: Record<string, unknown>,
    options: { signal?: AbortSignal; quiet?: boolean; notModifiedIsOk?: boolean; goneIsOk?: boolean; timeoutMs?: number; returnRateLimit?: boolean } = {},
  ): Promise<TelegramCallResult<T>> {
    body = withoutVaultValues(body);
    let res = await this.request<T>(method, body, options);

    if (!res.ok && res.errorCode === 429 && !options.returnRateLimit
      && res.retryAfter !== undefined && res.retryAfter <= this.maxRetryAfterS) {
      log.warn(`${method} rate-limited: retrying in ${res.retryAfter}s`);
      await this.sleep(res.retryAfter * 1000);
      if (options.signal?.aborted) return res;
      res = await this.request<T>(method, body, options);
    }

    if (!res.ok && res.errorCode === 400 && /can't parse entities/i.test(res.description)
      && body.parse_mode === "HTML" && typeof body.text === "string") {
      log.warn(`${method}: Telegram could not parse the HTML (${res.description}); resending as plain text`);
      const { parse_mode: _drop, ...plain } = body;
      res = await this.request<T>(method, { ...plain, text: stripTelegramHtml(body.text) }, options);
    }

    if (!res.ok && options.notModifiedIsOk && res.errorCode === 400 && /message is not modified/i.test(res.description)) {
      return { ok: true, result: true as T };
    }
    if (!res.ok && options.goneIsOk && res.errorCode === 400 && /message to (?:delete|unpin) not found/i.test(res.description)) {
      return { ok: true, result: true as T };
    }
    if (!res.ok && !options.quiet && res.errorCode !== null) {
      log.warn(`${method} failed: ${res.errorCode} ${res.description}`);
    }
    return res;
  }

  private async request<T>(
    method: string,
    body: Record<string, unknown>,
    { signal, quiet, timeoutMs }: { signal?: AbortSignal; quiet?: boolean; timeoutMs?: number },
  ): Promise<TelegramCallResult<T>> {
    try {
      const res = await fetch(botMethodUrl(this.token, method), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
        signal: signal ?? AbortSignal.timeout(timeoutMs ?? this.requestTimeoutMs),
      });
      let json: TelegramApiResult<T>;
      try {
        json = (await res.json()) as TelegramApiResult<T>;
      } catch {
        // A 2xx cut off mid-body (the deadline fired while it was read) was carried out; a gateway
        // timeout may have been. Either may have delivered a message, so neither is a plain refusal.
        if ((res.status >= 200 && res.status < 300) || res.status === 504) {
          return { ok: false, errorCode: null, description: `answer cut off (HTTP ${res.status})`, maybeSent: true };
        }
        return { ok: false, errorCode: res.status, description: `not a Bot API answer (HTTP ${res.status})` };
      }
      if (json.ok) return { ok: true, result: json.result as T };
      return {
        ok: false,
        errorCode: json.error_code ?? res.status,
        description: json.description ?? "no description",
        ...(json.parameters?.retry_after !== undefined ? { retryAfter: json.parameters.retry_after } : {}),
      };
    } catch (e) {
      return this.networkFailure(method, e, quiet || signal?.aborted);
    }
  }

  /** Telegram was not reached. Logged unless `silent` (cancelled, or a poll that reports for itself); never with the token. */
  private networkFailure(what: string, e: unknown, silent?: boolean): { ok: false; errorCode: null; description: string; maybeSent?: true } {
    const description = scrubToken(e instanceof Error ? e.message : String(e), this.token);
    if (!silent) log.warn(`${what} could not reach Telegram: ${description}`);
    return { ok: false, errorCode: null, description, ...(neverConnected(e) ? {} : { maybeSent: true as const }) };
  }
}

/**
 * A network error raised before any request could have been sent: the address did not resolve or
 * nothing accepted the connection. Anything else (a timeout, a connection dropped mid-way) leaves
 * open whether Telegram received the request.
 */
const NEVER_CONNECTED = /ECONNREFUSED|ENOTFOUND|EAI_AGAIN|getaddrinfo|Unable to connect|ConnectionRefused|FailedToOpenSocket|DNS|ENETUNREACH|EHOSTUNREACH|ENETDOWN|network is unreachable/i;

function neverConnected(e: unknown): boolean {
  const text = e instanceof Error ? `${e.name} ${(e as { code?: string }).code ?? ""} ${e.message}` : String(e);
  return NEVER_CONNECTED.test(text);
}
