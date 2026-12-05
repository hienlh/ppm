/**
 * Splits a list of files into the messages Telegram can carry them in. `sendMediaGroup` takes 2 to
 * 10 items, and only of one family: photos and videos together (an album), documents only with
 * documents, audio only with audio. A family therefore becomes one group, or several of at most
 * {@link MAX_TELEGRAM_ALBUM} items; the families come in the order their first file had.
 *
 * A group is also kept to {@link MEDIA_GROUP_MAX_BYTES} (20 MB) in all. The Bot API states its
 * 50 MB limit per file and says nothing of one request carrying ten files; one request near 50 MB
 * refused as a whole would lose up to ten files at once, while a single file up to 50 MB is known
 * to go. So a file too large to share a group goes on its own, and a card's usual files (voice
 * notes, PDFs, screenshots) still fit in one group.
 *
 * A group of one item is sent with the call for its kind (`sendPhoto`, `sendDocument`, ...), since
 * `sendMediaGroup` refuses a single item.
 */
import { MAX_TELEGRAM_ALBUM, mediaFamily, type TelegramMediaAs } from "./telegram-media-limits.ts";

export { mediaFamily, type TelegramMediaAs };

/** The most bytes one `sendMediaGroup` carries in all; see the header. */
export const MEDIA_GROUP_MAX_BYTES = 20 * 1024 * 1024;

/** Splits `items` into groups Telegram accepts; each keeps the items' order within its family. */
export function groupTelegramMedia<T extends { as: TelegramMediaAs; size: number }>(items: readonly T[]): T[][] {
  const byFamily = new Map<string, T[]>();
  for (const item of items) {
    const family = mediaFamily(item.as);
    byFamily.set(family, [...(byFamily.get(family) ?? []), item]);
  }
  const groups: T[][] = [];
  for (const members of byFamily.values()) {
    let current: T[] = [];
    let bytes = 0;
    for (const item of members) {
      if (current.length && (current.length >= MAX_TELEGRAM_ALBUM || bytes + item.size > MEDIA_GROUP_MAX_BYTES)) {
        groups.push(current);
        current = [];
        bytes = 0;
      }
      current.push(item);
      bytes += item.size;
    }
    if (current.length) groups.push(current);
  }
  return groups;
}
