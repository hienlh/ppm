/**
 * The pictures a report card carries (`payload.images`, design screenshots), sent to a Telegram
 * chat just before the card's own message, so the user sees the choices and then the card to
 * answer them on. Each caption numbers a picture the way the card lists it. No link: the card's
 * message carries the one link to PPM.
 *
 * Which call carries a picture is `pictureSendAs` (`telegram-media-kind.ts`): a photo only when
 * Telegram would not shrink it (longest side at most 1280 px, and not 2.5 times as tall as wide),
 * else a document, byte for byte, so a full-page screenshot stays readable. Photos go together as
 * one album, documents as one group (`groupTelegramMedia`), each group a queue task of its own.
 * The size comes from the picture's own first bytes, else from what `design_screenshot` recorded;
 * a picture of unknown size goes as a document. The pictures themselves are read only when their
 * group is sent.
 *
 * Sent only where the card is shown in full: a project whose cards reach the phone by title only
 * gets no pictures either. A picture whose file is gone (pruned after seven days) is left out.
 */
import { closeSync, openSync, readSync, statSync } from "node:fs";
import { readFile } from "node:fs/promises";
import type { AssistantCard, CardImage } from "../../shared/assistant-cards.ts";
import { readShotSync, shotPngPath } from "../design/shots/design-shots.service.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { MAX_TELEGRAM_ALBUM } from "../telegram/telegram-media-limits.ts";
import { pictureSendAs, pictureSize, type PictureSize } from "../telegram/telegram-media-kind.ts";
import { groupTelegramMedia } from "../telegram/telegram-media-groups.ts";
import { mediaBatchTask, type MediaBatchItem } from "./assistant-telegram-media-batches.ts";
import type { SendTask } from "./assistant-telegram-send-queue.ts";

/** The caption under picture `index` (0-based) of a card. */
export function cardPhotoCaption(image: CardImage, index: number): string {
  const name = image.label ? `${image.file} · ${image.label}` : image.file;
  return `<b>${index + 1}.</b> ${escapeTelegramHtml(image.designTitle)} — ${escapeTelegramHtml(name)}`;
}

/** What is known of a kept picture before it is read: its size in bytes and, if it says, in pixels. */
export interface PictureFacts { bytes: number; size: PictureSize | null }

/** A PNG states its size in its first 24 bytes; `design_screenshot` also recorded it. */
function factsNow(id: string): PictureFacts | null {
  const path = shotPngPath(id);
  let fd: number | null = null;
  try {
    const bytes = statSync(path).size;
    if (bytes === 0) return null;
    fd = openSync(path, "r");
    const head = new Uint8Array(32);
    const size = pictureSize(head.subarray(0, readSync(fd, head, 0, head.length, 0)));
    const shot = size ? null : readShotSync(id);
    return { bytes, size: size ?? (shot && shot.width > 0 && shot.height > 0 ? { width: shot.width, height: shot.height } : null) };
  } catch {
    return null;
  } finally {
    if (fd !== null) try { closeSync(fd); } catch { /* already closed */ }
  }
}

const defaultRead = (id: string) => readFile(shotPngPath(id)).then((b) => new Uint8Array(b.buffer, b.byteOffset, b.byteLength), () => null);

/** The tasks sending a card's pictures, one per group, in order; empty when it has none. */
export function cardPhotoTasks(chatId: string, card: AssistantCard, opts: {
  silent: () => boolean;
  read?: (id: string) => Promise<Uint8Array | null>;
  facts?: (id: string) => PictureFacts | null;
  /** The messages the pictures became, as each group is sent. */
  onSent?: (messageIds: number[]) => void;
}): SendTask[] {
  const images = (card.payload.images ?? []).slice(0, MAX_TELEGRAM_ALBUM);
  const read = opts.read ?? defaultRead;
  const items: MediaBatchItem[] = [];
  for (const [i, image] of images.entries()) {
    const facts = (opts.facts ?? factsNow)(image.id);
    if (!facts) continue;
    items.push({
      as: pictureSendAs(facts.size, facts.bytes),
      filename: `${i + 1}-${image.file.replace(/[^\w.-]+/g, "_")}.png`,
      mime: "image/png",
      size: facts.bytes,
      caption: cardPhotoCaption(image, i),
      load: () => read(image.id),
    });
  }
  return groupTelegramMedia(items).map((group) =>
    mediaBatchTask(chatId, { kind: "media", items: group }, { label: `${card.kind} card pictures`, silent: opts.silent, ...(opts.onSent ? { onSent: opts.onSent } : {}) }));
}
