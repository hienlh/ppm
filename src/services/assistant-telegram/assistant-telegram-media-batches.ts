/**
 * The send-queue task for one message that carries a card's files: a group of up to ten
 * (`groupTelegramMedia` decides the groups), one file alone, or one line of text. A card with
 * several groups queues one task per group, so the queue does for each what it does for any
 * message: checks the chat may still receive it right before it goes, and gives it its own
 * deadline.
 *
 * - A refusal for a limit, a 5xx or a network failure that sent nothing is retried as any message
 *   is (`outcomeOf`).
 * - A group whose upload may have arrived (`maybeSent`: Telegram did not answer in time) is sent
 *   once more after {@link MAYBE_SENT_RESEND_MS} and never a third time, as a card's message is.
 *   Only that group can arrive twice; the card's message and the other groups are tasks of their
 *   own and are not sent again.
 * - An audio group Telegram refuses outright (400: the format is not one it plays) goes again at
 *   once as documents, which a 400 makes safe, since nothing was sent.
 *
 * Files are read only when their group is sent, so a card never holds all its files in memory.
 * A file that can no longer be read is left out of its group.
 */
import type { TelegramBotClient, TelegramCallResult, TelegramMediaUpload } from "../telegram/telegram-bot-client.ts";
import type { TelegramMediaAs } from "../telegram/telegram-media-limits.ts";
import { MAYBE_SENT_RESEND_MS, outcomeOf, readSilent, type SendTask } from "./assistant-telegram-send-queue.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("assistant-telegram");

/** One file of a group; its bytes are read only when the group is sent. */
export interface MediaBatchItem {
  as: TelegramMediaAs;
  filename: string;
  mime: string;
  caption?: string;
  /** Bytes, as far as known before reading; used to keep a group under its size budget. */
  size: number;
  load(): Promise<Uint8Array | null>;
}

/** What one message carries: a group of files (one or more), or a line of text. */
export type MediaBatch = { kind: "media"; items: MediaBatchItem[] } | { kind: "text"; html: string };

export interface MediaBatchOptions {
  /** What it is, for the log; never a file name. */
  label: string;
  /** The message it answers, read when the task runs. */
  replyTo?: () => number | undefined;
  /** Read once, on the first run. */
  silent: boolean | (() => boolean);
  /** The messages Telegram made of it, once it is sent (an album is several). */
  onSent?: (messageIds: number[]) => void;
}

const METHOD: Record<TelegramMediaAs, "sendPhoto" | "sendVideo" | "sendAudio" | "sendDocument"> = {
  photo: "sendPhoto", video: "sendVideo", audio: "sendAudio", document: "sendDocument",
};

async function send(client: TelegramBotClient, chatId: string, batch: MediaBatch, base: { replyTo?: number; silent?: boolean }): Promise<TelegramCallResult<unknown> | "empty"> {
  if (batch.kind === "text") return client.sendMessage(chatId, batch.html, base);
  const uploads: TelegramMediaUpload[] = [];
  for (const item of batch.items) {
    const bytes = await item.load();
    if (!bytes || bytes.byteLength === 0) {
      log.info(`a ${item.as} of a card could not be read any more; left out`);
      continue;
    }
    uploads.push({ as: item.as, bytes, filename: item.filename, mime: item.mime, ...(item.caption ? { caption: item.caption } : {}) });
  }
  if (uploads.length === 0) return "empty";
  if (uploads.length === 1) {
    const [u] = uploads as [TelegramMediaUpload];
    return client.sendFile(chatId, { method: METHOD[u.as], bytes: u.bytes, filename: u.filename, mime: u.mime, ...(u.caption ? { caption: u.caption } : {}) }, base);
  }
  return client.sendMediaGroup(chatId, uploads, base);
}

/** The task sending `batch`; see the header. */
export function mediaBatchTask(chatId: string, batch: MediaBatch, opts: MediaBatchOptions): SendTask {
  let current = batch;
  let silent: boolean | null = null;
  let attempts = 0;
  let maybeDelivered = false;
  return {
    final: true,
    label: opts.label,
    run: async (client) => {
      if (silent === null) silent = readSilent(opts.silent);
      for (;;) {
        attempts++;
        const replyTo = opts.replyTo?.();
        const res = await send(client, chatId, current, { ...(replyTo ? { replyTo } : {}), ...(silent ? { silent: true } : {}) });
        if (res === "empty") return { kind: "done" };
        if (res.ok) {
          const sent = (Array.isArray(res.result) ? res.result : [res.result]) as Array<{ message_id?: number }>;
          const ids = sent.map((m) => m?.message_id).filter((id): id is number => typeof id === "number");
          try { if (ids.length) opts.onSent?.(ids); } catch (e) { log.warn(`${opts.label}: ${(e as Error).message}`); }
          return { kind: "done" };
        }
        if ("maybeSent" in res && res.maybeSent) {
          if (maybeDelivered) return { kind: "failed", why: `Telegram did not answer (${res.description}); it may have arrived, so it is not sent again` };
          maybeDelivered = true;
          log.info(`${opts.label}: Telegram did not answer (${res.description}); sending it once more in ${MAYBE_SENT_RESEND_MS / 1000}s, it may arrive twice`);
          return { kind: "retry", afterMs: MAYBE_SENT_RESEND_MS, why: res.description };
        }
        if (current.kind === "media" && res.errorCode === 400 && current.items.some((i) => i.as === "audio")) {
          log.info(`${opts.label}: Telegram refused audio (${res.description}); sending it as documents`);
          current = { kind: "media", items: current.items.map((i) => ({ ...i, as: "document" as const })) };
          continue;
        }
        return outcomeOf(res, attempts);
      }
    },
  };
}
