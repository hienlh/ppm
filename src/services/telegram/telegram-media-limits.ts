/**
 * Telegram's own limits on what a bot uploads, and the kinds a file can be shown as. A module of
 * its own so the client and the code that plans uploads share them without importing each other.
 */

/** 10 MB a photo, 2 to 10 items in one group, 1024 characters of caption. */
export const MAX_TELEGRAM_PHOTO_BYTES = 10 * 1024 * 1024;
export const MAX_TELEGRAM_ALBUM = 10;
export const MAX_TELEGRAM_CAPTION = 1024;
/** What the Bot API takes in one `sendVideo`, `sendAudio` or `sendDocument`. */
export const MAX_TELEGRAM_UPLOAD_BYTES = 50 * 1024 * 1024;

/** How Telegram shows one file. */
export type TelegramMediaAs = "photo" | "video" | "audio" | "document";

/** Which items may share a `sendMediaGroup`: photos with videos; audio and documents only with their own kind. */
export function mediaFamily(as: TelegramMediaAs): "visual" | "audio" | "document" {
  return as === "photo" || as === "video" ? "visual" : as;
}
