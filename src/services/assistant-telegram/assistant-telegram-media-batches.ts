/**
 * One send-queue task that carries a card's files to a chat as a few grouped messages instead of
 * one message per file (`groupTelegramMedia` decides the groups). The task walks its batches in
 * order and remembers how far it got, so a retry starts at the batch that failed and never sends
 * an earlier one again:
 *
 * - a refusal for a limit, a 5xx or a network failure that sent nothing is retried as the queue
 *   retries any message (`outcomeOf`), from the same batch;
 * - a batch whose upload may have arrived (`maybeSent`: Telegram did not answer in time) is sent
 *   once more after {@link MAYBE_SENT_RESEND_MS} and never a third time, as a card's message is.
 *   Only that batch can arrive twice; the card's message and the batches before it are not sent
 *   again;
 * - an audio batch Telegram refuses outright (400: the format is not one it plays) goes again at
 *   once as documents, which a 400 makes safe, since nothing was sent;
 * - any other refusal is logged and the next batch goes on; the task reports the failures at the
 *   end, so they reach the log as an undelivered message does.
 *
 * Files are read just before their batch is sent, so one card never holds all its files in memory
 * at once (a batch is at most 50 MB). A file that can no longer be read is left out of its batch.
 */
import type { TelegramBotClient, TelegramCallResult, TelegramMediaUpload } from "../telegram/telegram-bot-client.ts";
import type { TelegramMediaAs } from "../telegram/telegram-media-groups.ts";
import { MAYBE_SENT_RESEND_MS, outcomeOf, readSilent, type SendTask } from "./assistant-telegram-send-queue.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("assistant-telegram");

/** One file of a batch; its bytes are read only when the batch is sent. */
export interface MediaBatchItem {
  as: TelegramMediaAs;
  filename: string;
  mime: string;
  caption?: string;
  /** Bytes, as far as known before reading; used to keep a group under the upload limit. */
  size: number;
  load(): Promise<Uint8Array | null>;
}

/** What one message of the task carries: a group of files, or a line of text. */
export type MediaBatch = { kind: "media"; items: MediaBatchItem[] } | { kind: "text"; html: string };

export interface MediaBatchesOptions {
  /** What it is, for the log; never a file name. */
  label: string;
  /** Worked out on the first run (reading file headers may be needed); empty sends nothing. */
  batches: () => MediaBatch[] | Promise<MediaBatch[]>;
  /** The message every batch answers, read when the task runs. */
  replyTo?: () => number | undefined;
  /** Read once, on the first run. */
  silent: boolean | (() => boolean);
}

const METHOD: Record<TelegramMediaAs, "sendPhoto" | "sendVideo" | "sendAudio" | "sendDocument"> = {
  photo: "sendPhoto", video: "sendVideo", audio: "sendAudio", document: "sendDocument",
};

type BatchResult = TelegramCallResult<unknown> | "empty";

async function sendBatch(client: TelegramBotClient, chatId: string, batch: MediaBatch, base: { replyTo?: number; silent?: boolean }): Promise<BatchResult> {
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

/** The task; see the header. */
export function mediaBatchesTask(chatId: string, opts: MediaBatchesOptions): SendTask {
  let plan: MediaBatch[] | null = null;
  let silent: boolean | null = null;
  let cursor = 0;
  let attempts = 0;
  let maybeDelivered = false;
  const failures: string[] = [];
  const next = () => { cursor++; attempts = 0; maybeDelivered = false; };

  return {
    final: true,
    label: opts.label,
    run: async (client) => {
      plan ??= await opts.batches();
      if (silent === null) silent = readSilent(opts.silent);
      while (cursor < plan.length) {
        const batch = plan[cursor]!;
        const replyTo = opts.replyTo?.();
        attempts++;
        const res = await sendBatch(client, chatId, batch, { ...(replyTo ? { replyTo } : {}), ...(silent ? { silent: true } : {}) });
        if (res === "empty" || res.ok) { next(); continue; }
        if ("maybeSent" in res && res.maybeSent) {
          if (maybeDelivered) {
            failures.push(`Telegram did not answer (${res.description}); it may have arrived, so it was not sent again`);
            next();
            continue;
          }
          maybeDelivered = true;
          log.info(`${opts.label} ${cursor + 1}/${plan.length}: Telegram did not answer (${res.description}); sending it once more in ${MAYBE_SENT_RESEND_MS / 1000}s, it may arrive twice`);
          return { kind: "retry", afterMs: MAYBE_SENT_RESEND_MS, why: res.description };
        }
        if (batch.kind === "media" && res.errorCode === 400 && batch.items.some((i) => i.as === "audio")) {
          log.info(`${opts.label}: Telegram refused audio (${res.description}); sending it as documents`);
          plan[cursor] = { kind: "media", items: batch.items.map((i) => ({ ...i, as: "document" as const })) };
          continue;
        }
        const outcome = outcomeOf(res, attempts);
        if (outcome.kind === "retry") return outcome;
        failures.push(`${res.errorCode} ${res.description}`);
        next();
      }
      return failures.length ? { kind: "failed", why: `${failures.length} of ${plan.length} part(s) not delivered: ${failures.join("; ")}` } : { kind: "done" };
    },
  };
}
