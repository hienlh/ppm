/**
 * Splits a list of files into the messages Telegram can carry them in. `sendMediaGroup` takes 2 to
 * 10 items, and only of one family: photos and videos together (an album), documents only with
 * documents, audio only with audio. A family therefore becomes one group, or several of at most
 * {@link MAX_TELEGRAM_ALBUM} items; the families come in the order their first file had.
 *
 * A group is also kept to {@link MAX_TELEGRAM_UPLOAD_BYTES} (50 MB) in all. The Bot API states its
 * 50 MB limit per file and says nothing of one request carrying ten such files; a group that stays
 * under one file's limit is known to go, and a card's files are rarely that large.
 *
 * A group of one item is sent with the call for its kind (`sendPhoto`, `sendDocument`, ...), since
 * `sendMediaGroup` refuses a single item.
 */
import { MAX_TELEGRAM_ALBUM, MAX_TELEGRAM_UPLOAD_BYTES } from "./telegram-bot-client.ts";

/** How Telegram shows one file. */
export type TelegramMediaAs = "photo" | "video" | "audio" | "document";

/** Which items may share a `sendMediaGroup`. */
export function mediaFamily(as: TelegramMediaAs): "visual" | "audio" | "document" {
  return as === "photo" || as === "video" ? "visual" : as;
}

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
      if (current.length && (current.length >= MAX_TELEGRAM_ALBUM || bytes + item.size > MAX_TELEGRAM_UPLOAD_BYTES)) {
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
