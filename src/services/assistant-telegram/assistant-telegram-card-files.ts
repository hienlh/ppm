/**
 * The files a report card carries (`payload.files`), sent to a Telegram chat after the card's own
 * message and as replies to it, so they read as part of that card. The card's message keeps its
 * text and buttons (OK, the choices, the one Open in PPM link); the files follow in as few messages
 * as Telegram allows (`groupTelegramMedia`): one group per kind, of up to ten files.
 *
 * - **Audio** (MP3, M4A, Ogg, FLAC, WAV, read from the bytes by `telegramAudio`) goes as audio, so
 *   the phone plays it in Telegram's own player with one tap.
 * - **Everything else goes as a document**, pictures and videos included: a document reaches the
 *   phone byte for byte, where `sendPhoto` would re-encode a picture and shrink a screenshot until
 *   its text blurs. The user asked for the original quality, so a file stays a file.
 *
 * Captions carry the file's number, name and size and nothing else: the card's message is the one
 * place with a link to PPM (and its text links each file's name to the page that plays the
 * original, `/card-file/<id>`).
 *
 * Over the Bot API's 50 MB upload limit a video is compressed with ffmpeg first, when the host has
 * it (two-pass, same resolution), and its caption says what it was compressed from. That can take
 * minutes, so those copies go in a second task that joins the queue only once they are ready: the
 * card's other files, and the chat's other messages, are not held up behind ffmpeg. The copy is kept
 * beside PPM's own (one compression however many chats get the card, none on a resend). Files that
 * still cannot go (no ffmpeg, too long, not a video) are named in one short message under the card.
 *
 * A group whose upload timed out may well have arrived, so it is sent again at most once, and only
 * that group (`mediaBatchesTask`). Only for a card shown in full: a title-only project gets no
 * files. A copy already pruned (30 days) is left out.
 */
import { open, readFile, stat } from "node:fs/promises";
import type { AssistantCard } from "../../shared/assistant-cards.ts";
import { formatFileSize, telegramFilePlan, type CardFile } from "../../shared/card-files.ts";
import { cardFilePath, cardFileTelegramCopyPath } from "../assistant-cards/card-files-store.ts";
import { canCompressVideo, compressVideoForTelegram, type CompressResult } from "../assistant-cards/card-file-video-compress.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { telegramAudio } from "../telegram/telegram-media-kind.ts";
import { groupTelegramMedia } from "../telegram/telegram-media-groups.ts";
import { mediaBatchesTask, type MediaBatch, type MediaBatchItem } from "./assistant-telegram-media-batches.ts";
import type { SendTask } from "./assistant-telegram-send-queue.ts";

export interface CardFileTaskDeps {
  /** The card's own message in this chat, once it was sent; the files answer it. */
  replyTo: () => number | undefined;
  /**
   * The PPM page that plays file `id` as it is (`/card-file/<id>`), when PPM has an address to link.
   * The card's text links each file's name to it; a "too large" message then points there.
   */
  viewLink?: (id: string) => string;
  canCompress?: () => boolean;
  compress?: (input: string, output: string) => Promise<CompressResult>;
  read?: (path: string) => Promise<Uint8Array | null>;
  /** The first bytes of a file, enough to tell audio from anything else. */
  head?: (path: string) => Promise<Uint8Array | null>;
  exists?: (path: string) => Promise<boolean>;
  size?: (path: string) => Promise<number>;
}

/** How one file goes to Telegram, once decided (and, for a large video, once compressed). */
export type PreparedCardFile =
  | { kind: "upload"; path: string; name: string; mime: string; compressedFrom?: number }
  | { kind: "too_large"; why: string }
  | { kind: "gone" };

/** One task, and when it may join the queue: at once, or once `ready` settles. */
export interface CardFileSend {
  task: SendTask;
  ready?: Promise<unknown>;
}

/** The caption under a file: its number, name and size, and "compressed from" for a smaller copy. */
export function cardFileCaption(file: CardFile, index: number, total: number, opts: { sentBytes?: number } = {}): string {
  const number = total > 1 ? `<b>${index + 1}/${total}.</b> ` : "";
  const size = opts.sentBytes !== undefined
    ? `${formatFileSize(opts.sentBytes)}, compressed from ${formatFileSize(file.size)}`
    : formatFileSize(file.size);
  return `📎 ${number}${escapeTelegramHtml(file.name)} · ${size}`;
}

/** The one message naming every file of a batch Telegram cannot take, and why. */
export function tooLargeHtml(files: Array<{ file: CardFile; why: string }>, linked: boolean): string {
  // No link of its own: the card's message above carries the one link to PPM.
  const where = linked
    ? "Tap its name on the card above to watch or download the original in PPM."
    : "Open the card in PPM to get it (PPM Assistant → the card).";
  const lines = files.map(({ file, why }) => `• <b>${escapeTelegramHtml(file.name)}</b> (${formatFileSize(file.size)}): ${escapeTelegramHtml(why)}`);
  const head = files.length === 1 ? "⚠️ This file is too large to send here:" : `⚠️ These ${files.length} files are too large to send here:`;
  return [head, ...lines, where].join("\n");
}

const defaultRead = (path: string) => readFile(path).then((b) => new Uint8Array(b), () => null);
const defaultExists = (path: string) => stat(path).then((s) => s.isFile() && s.size > 0, () => false);
const defaultSize = (path: string) => stat(path).then((s) => s.size, () => 0);
async function defaultHead(path: string): Promise<Uint8Array | null> {
  let fh;
  try {
    fh = await open(path, "r");
    const buf = new Uint8Array(64);
    const { bytesRead } = await fh.read(buf, 0, buf.length, 0);
    return buf.subarray(0, bytesRead);
  } catch {
    return null;
  } finally {
    await fh?.close().catch(() => {});
  }
}

/** Compressions under way, by file id: a card sent to two chats is compressed once. */
const compressing = new Map<string, Promise<CompressResult>>();

/** How `file` goes to Telegram; compresses an oversized video first when the host can. */
export async function prepareCardFile(file: CardFile, deps: Omit<CardFileTaskDeps, "replyTo"> = {}): Promise<PreparedCardFile> {
  const exists = deps.exists ?? defaultExists;
  const original = cardFilePath(file.id);
  if (!(await exists(original))) return { kind: "gone" };
  const plan = telegramFilePlan(file, (deps.canCompress ?? canCompressVideo)());
  if (plan.method === "too_large") {
    return {
      kind: "too_large",
      why: file.kind === "video"
        ? "it is over Telegram's 50 MB limit for bots, and ffmpeg is not installed on the PPM host to make it smaller"
        : "it is over Telegram's 50 MB limit for bots",
    };
  }
  if (plan.method !== "compress") return { kind: "upload", path: original, name: file.name, mime: file.mime };
  const copy = cardFileTelegramCopyPath(file.id);
  // Looked up and started with no await in between, so two chats asking at once share one job.
  let job = compressing.get(file.id);
  if (!job) {
    const compress = deps.compress ?? compressVideoForTelegram;
    job = (async (): Promise<CompressResult> => ((await exists(copy)) ? { ok: true, size: 0 } : compress(original, copy)))()
      .finally(() => compressing.delete(file.id));
    compressing.set(file.id, job);
  }
  const made = await job;
  if (!made.ok) return { kind: "too_large", why: `it is over Telegram's 50 MB limit for bots and could not be made smaller: ${made.why}` };
  return { kind: "upload", path: copy, name: `${file.name.replace(/\.[^.]+$/, "")}.mp4`, mime: "video/mp4", compressedFrom: file.size };
}

/**
 * The messages for prepared files: their groups in the card's order, then one message for those
 * Telegram cannot take. `at` is each file's place on the card, for its number.
 */
async function batchesFor(
  entries: Array<{ file: CardFile; at: number; prepared: PreparedCardFile }>, total: number, deps: CardFileTaskDeps,
): Promise<MediaBatch[]> {
  const read = deps.read ?? defaultRead;
  const head = deps.head ?? defaultHead;
  const items: MediaBatchItem[] = [];
  const refused: Array<{ file: CardFile; why: string }> = [];
  for (const { file, at, prepared } of entries) {
    if (prepared.kind === "gone") continue;
    if (prepared.kind === "too_large") { refused.push({ file, why: prepared.why }); continue; }
    const compressed = prepared.compressedFrom !== undefined;
    const audio = compressed ? null : telegramAudio((await head(prepared.path)) ?? new Uint8Array());
    const size = compressed ? await (deps.size ?? defaultSize)(prepared.path) : file.size;
    items.push({
      as: audio ? "audio" : "document",
      filename: prepared.name,
      mime: audio?.mime ?? prepared.mime,
      size,
      caption: cardFileCaption(file, at, total, compressed ? { sentBytes: size } : {}),
      load: () => read(prepared.path),
    });
  }
  const batches: MediaBatch[] = groupTelegramMedia(items).map((group) => ({ kind: "media", items: group }));
  if (refused.length) batches.push({ kind: "text", html: tooLargeHtml(refused, deps.viewLink !== undefined) });
  return batches;
}

/**
 * The card's file tasks: one for the files that can go now, and one for the videos being made
 * smaller, which joins the queue once their copies are ready. Empty when the card has no files.
 */
export function cardFileSends(chatId: string, card: AssistantCard, deps: CardFileTaskDeps): CardFileSend[] {
  const files = card.payload.files ?? [];
  const canCompress = (deps.canCompress ?? canCompressVideo)();
  const now: Array<{ file: CardFile; at: number }> = [];
  const later: Array<{ file: CardFile; at: number }> = [];
  files.forEach((file, at) => (telegramFilePlan(file, canCompress).method === "compress" ? later : now).push({ file, at }));
  const base = { replyTo: deps.replyTo, silent: true, label: `${card.kind} card files` };
  const sends: CardFileSend[] = [];
  if (now.length) {
    sends.push({
      task: mediaBatchesTask(chatId, {
        ...base,
        batches: async () => batchesFor(
          await Promise.all(now.map(async (e) => ({ ...e, prepared: await prepareCardFile(e.file, deps) }))), files.length, deps),
      }),
    });
  }
  if (later.length) {
    // Never rejects: a failed compression is a "too large" answer, and anything else is caught here.
    const prepared = Promise.all(later.map(async (e) => ({
      ...e,
      prepared: await prepareCardFile(e.file, deps).catch((err): PreparedCardFile => ({ kind: "too_large", why: `it could not be prepared: ${(err as Error).message}` })),
    })));
    sends.push({
      task: mediaBatchesTask(chatId, { ...base, label: `${card.kind} card compressed video`, batches: async () => batchesFor(await prepared, files.length, deps) }),
      ready: prepared,
    });
  }
  return sends;
}
