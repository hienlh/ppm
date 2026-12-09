/**
 * The files a report card carries (`payload.files`), sent to a Telegram chat after the card's own
 * message and as replies to it, so they read as part of that card. The card's message keeps its
 * text and buttons (OK, the choices, the one Open in PPM link); the files follow in as few messages
 * as Telegram allows (`groupTelegramMedia`): one group per kind, of up to ten files, each group a
 * queue task of its own (`mediaBatchTask`).
 *
 * - **Audio** (MP3 and M4A, read from the bytes by `telegramAudio`) goes as audio, so the phone
 *   plays it in Telegram's own player with one tap. Ogg, FLAC and WAV go as documents: Telegram
 *   refuses an audio group of Ogg/Opus clips.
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
 * minutes, so each such copy is a task that joins the queue only once it is ready: the card's other
 * files, and the chat's other messages, are not held up behind ffmpeg. The copy is kept beside
 * PPM's own (one compression however many chats get the card, none on a resend). Files that still
 * cannot go (no ffmpeg, too long, not a video) are named in a short message under the card.
 *
 * Which group a file joins is decided when the card is queued, from the first bytes of PPM's copy;
 * the files themselves are read only when their group is sent. A group whose upload timed out may
 * well have arrived, so it is sent again at most once, and only that group. Only for a card shown
 * in full: a title-only project gets no files. A copy already pruned (30 days) is left out.
 */
import { closeSync, openSync, readSync, statSync } from "node:fs";
import { readFile, stat } from "node:fs/promises";
import type { AssistantCard } from "../../shared/assistant-cards.ts";
import { formatFileSize, telegramFilePlan, type CardFile } from "../../shared/card-files.ts";
import { cardFilePath, cardFileTelegramCopyPath } from "../assistant-cards/card-files-store.ts";
import { canCompressVideo, compressVideoForTelegram, type CompressResult } from "../assistant-cards/card-file-video-compress.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { telegramAudio } from "../telegram/telegram-media-kind.ts";
import { groupTelegramMedia } from "../telegram/telegram-media-groups.ts";
import { mediaBatchTask, type MediaBatch, type MediaBatchItem, type MediaBatchOptions } from "./assistant-telegram-media-batches.ts";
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
  exists?: (path: string) => Promise<boolean>;
  /** The messages the files became, as each group is sent. */
  onSent?: (messageIds: number[]) => void;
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

/** The one message naming the files Telegram cannot take, and why. */
export function tooLargeHtml(files: Array<{ file: CardFile; why: string }>, linked: boolean): string {
  // No link of its own: the card's message above carries the one link to PPM.
  const where = linked
    ? "Tap its name on the card above to watch or download the original in PPM."
    : "Open the card in PPM to get it (PPM Assistant → the card).";
  const lines = files.map(({ file, why }) => `• <b>${escapeTelegramHtml(file.name)}</b> (${formatFileSize(file.size)}): ${escapeTelegramHtml(why)}`);
  const head = files.length === 1 ? "⚠️ This file is too large to send here:" : `⚠️ These ${files.length} files are too large to send here:`;
  return [head, ...lines, where].join("\n");
}

// A view of the bytes read, not a second copy: a 50 MB file is held once.
const defaultRead = (path: string) => readFile(path).then((b) => new Uint8Array(b.buffer, b.byteOffset, b.byteLength), () => null);
const defaultExists = (path: string) => stat(path).then((s) => s.isFile() && s.size > 0, () => false);

/** PPM's copy is there and not empty; checked when the card is queued. */
function keptNow(path: string): boolean {
  try {
    const s = statSync(path);
    return s.isFile() && s.size > 0;
  } catch {
    return false;
  }
}

/** The first 64 bytes of a file: enough to tell audio from anything else. */
function headNow(path: string): Uint8Array {
  let fd: number | null = null;
  try {
    fd = openSync(path, "r");
    const buf = new Uint8Array(64);
    return buf.subarray(0, readSync(fd, buf, 0, buf.length, 0));
  } catch {
    return new Uint8Array();
  } finally {
    if (fd !== null) try { closeSync(fd); } catch { /* already closed */ }
  }
}

const TOO_LARGE = "it is over Telegram's 50 MB limit for bots";
const NO_FFMPEG = `${TOO_LARGE}, and ffmpeg is not installed on the PPM host to make it smaller`;

/** Compressions under way, by file id: a card sent to two chats is compressed once. */
const compressing = new Map<string, Promise<CompressResult>>();

/** How `file` goes to Telegram; compresses an oversized video first when the host can. */
export async function prepareCardFile(file: CardFile, deps: Omit<CardFileTaskDeps, "replyTo"> = {}): Promise<PreparedCardFile> {
  const exists = deps.exists ?? defaultExists;
  const original = cardFilePath(file.id);
  if (!(await exists(original))) return { kind: "gone" };
  const plan = telegramFilePlan(file, (deps.canCompress ?? canCompressVideo)());
  if (plan.method === "too_large") return { kind: "too_large", why: file.kind === "video" ? NO_FFMPEG : TOO_LARGE };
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
  if (!made.ok) return { kind: "too_large", why: `${TOO_LARGE} and could not be made smaller: ${made.why}` };
  return { kind: "upload", path: copy, name: `${file.name.replace(/\.[^.]+$/, "")}.mp4`, mime: "video/mp4", compressedFrom: file.size };
}

/** The message carrying one compressed copy, or saying why it could not be made. */
async function compressedBatch(file: CardFile, at: number, total: number, deps: CardFileTaskDeps): Promise<MediaBatch | null> {
  const prepared = await prepareCardFile(file, deps)
    .catch((err): PreparedCardFile => ({ kind: "too_large", why: `it could not be prepared: ${(err as Error).message}` }));
  if (prepared.kind === "gone") return null;
  if (prepared.kind === "too_large") return { kind: "text", html: tooLargeHtml([{ file, why: prepared.why }], deps.viewLink !== undefined) };
  const read = deps.read ?? defaultRead;
  const size = await stat(prepared.path).then((s) => s.size, () => 0);
  return {
    kind: "media",
    items: [{
      as: "document", filename: prepared.name, mime: prepared.mime, size,
      caption: cardFileCaption(file, at, total, { sentBytes: size }), load: () => read(prepared.path),
    }],
  };
}

/** A task whose message is known only once `batch` settles; nothing is sent for null. */
function laterTask(chatId: string, batch: Promise<MediaBatch | null>, opts: MediaBatchOptions): SendTask {
  let inner: SendTask | null = null;
  let none = false;
  return {
    final: true,
    label: opts.label,
    run: async (client) => {
      if (!inner && !none) {
        const b = await batch;
        if (b) inner = mediaBatchTask(chatId, b, opts);
        else none = true;
      }
      return inner ? inner.run(client) : { kind: "done" };
    },
  };
}

/**
 * The card's file tasks, in the order they are queued: one per group of the files that can go now,
 * then one message for those too large, then one per video being made smaller, each joining the
 * queue once its copy is ready (`ready`). Empty when the card has no files.
 */
export function cardFileSends(chatId: string, card: AssistantCard, deps: CardFileTaskDeps): CardFileSend[] {
  const files = card.payload.files ?? [];
  const canCompress = (deps.canCompress ?? canCompressVideo)();
  const read = deps.read ?? defaultRead;
  const opts: MediaBatchOptions = { label: `${card.kind} card files`, replyTo: deps.replyTo, silent: true, ...(deps.onSent ? { onSent: deps.onSent } : {}) };
  const items: MediaBatchItem[] = [];
  const refused: Array<{ file: CardFile; why: string }> = [];
  const later: CardFileSend[] = [];
  files.forEach((file, at) => {
    const plan = telegramFilePlan(file, canCompress).method;
    if (plan === "compress") {
      const batch = compressedBatch(file, at, files.length, deps);
      later.push({ task: laterTask(chatId, batch, { ...opts, label: `${card.kind} card compressed video` }), ready: batch.catch(() => null) });
      return;
    }
    const path = cardFilePath(file.id);
    if (!keptNow(path)) return;
    if (plan === "too_large") { refused.push({ file, why: file.kind === "video" ? NO_FFMPEG : TOO_LARGE }); return; }
    const audio = telegramAudio(headNow(path));
    items.push({
      as: audio ? "audio" : "document", filename: file.name, mime: audio?.mime ?? file.mime, size: file.size,
      caption: cardFileCaption(file, at, files.length), load: () => read(path),
    });
  });
  const sends: CardFileSend[] = groupTelegramMedia(items).map((group) => ({ task: mediaBatchTask(chatId, { kind: "media", items: group }, opts) }));
  if (refused.length) sends.push({ task: mediaBatchTask(chatId, { kind: "text", html: tooLargeHtml(refused, deps.viewLink !== undefined) }, opts) });
  return [...sends, ...later];
}
