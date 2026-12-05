/**
 * The pictures a report card carries (`payload.images`, design screenshots), sent to a Telegram
 * chat just before the card's own message, so the user sees the choices and then the card to
 * answer them on. Each caption numbers a picture the way the card lists it. No link: the card's
 * message carries the one link to PPM.
 *
 * Which call carries a picture is `pictureSendAs` (`telegram-media-kind.ts`): a photo only when
 * Telegram would not shrink it (longest side at most 1280 px, and not 2.5 times as tall as wide),
 * else a document, byte for byte, so a full-page screenshot stays readable. Photos go together as
 * one album, documents as one group (`groupTelegramMedia`). The size comes from the picture's own
 * bytes, else from what `design_screenshot` recorded; a picture of unknown size goes as a document.
 *
 * Sent only where the card is shown in full: a project whose cards reach the phone by title only
 * gets no pictures either. A picture whose file is gone (pruned after seven days) is left out.
 */
import { readFile } from "node:fs/promises";
import type { AssistantCard, CardImage } from "../../shared/assistant-cards.ts";
import { readShot, shotPngPath } from "../design/shots/design-shots.service.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { MAX_TELEGRAM_ALBUM } from "../telegram/telegram-bot-client.ts";
import { pictureSendAs, pictureSize, type PictureSize } from "../telegram/telegram-media-kind.ts";
import { groupTelegramMedia } from "../telegram/telegram-media-groups.ts";
import { mediaBatchesTask, type MediaBatchItem } from "./assistant-telegram-media-batches.ts";
import type { SendTask } from "./assistant-telegram-send-queue.ts";

/** The caption under picture `index` (0-based) of a card. */
export function cardPhotoCaption(image: CardImage, index: number): string {
  const name = image.label ? `${image.file} · ${image.label}` : image.file;
  return `<b>${index + 1}.</b> ${escapeTelegramHtml(image.designTitle)} — ${escapeTelegramHtml(name)}`;
}

const defaultRead = (id: string) => readFile(shotPngPath(id)).then((b) => new Uint8Array(b), () => null);
const defaultRecorded = async (id: string): Promise<PictureSize | null> => {
  const shot = await readShot(id).catch(() => null);
  return shot && shot.width > 0 && shot.height > 0 ? { width: shot.width, height: shot.height } : null;
};

/** The task sending a card's pictures, or null when it has none. */
export function cardPhotosTask(chatId: string, card: AssistantCard, opts: {
  silent: () => boolean;
  read?: (id: string) => Promise<Uint8Array | null>;
  /** The size `design_screenshot` recorded, for a picture whose bytes do not say. */
  recordedSize?: (id: string) => Promise<PictureSize | null>;
}): SendTask | null {
  const images = (card.payload.images ?? []).slice(0, MAX_TELEGRAM_ALBUM);
  if (!images.length) return null;
  const read = opts.read ?? defaultRead;
  const recorded = opts.recordedSize ?? defaultRecorded;
  return mediaBatchesTask(chatId, {
    label: `${card.kind} card pictures`,
    silent: opts.silent,
    batches: async () => {
      const items: MediaBatchItem[] = [];
      for (const [i, image] of images.entries()) {
        const bytes = await read(image.id);
        if (!bytes) continue;
        const size = pictureSize(bytes) ?? await recorded(image.id);
        items.push({
          as: pictureSendAs(size, bytes.byteLength),
          filename: `${i + 1}-${image.file.replace(/[^\w.-]+/g, "_")}.png`,
          mime: "image/png",
          size: bytes.byteLength,
          caption: cardPhotoCaption(image, i),
          load: async () => bytes,
        });
      }
      return groupTelegramMedia(items).map((group) => ({ kind: "media" as const, items: group }));
    },
  });
}
