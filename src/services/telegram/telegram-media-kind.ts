/**
 * What a file is to Telegram, read from its bytes (never its name): how large a picture is, and
 * whether a file is audio the Telegram player can play. Together with {@link pictureSendAs} this
 * decides which Bot API call carries each file.
 *
 * The picture rule. Telegram re-encodes a photo as a JPEG and shrinks it so its longest side is at
 * most 1280 px. A 1280×4000 page screenshot therefore arrives at about 410×1280, and its text can
 * no longer be read: the "Sao mờ thế?" report. So a picture goes as a photo only when nothing would
 * be shrunk, and as a document (byte for byte, opened at full size) otherwise:
 * - document when its longest side is over {@link PHOTO_MAX_SIDE} (1280 px). This covers the
 *   "one side over about 2560 px" case and is stricter than it, because past 1280 px Telegram already
 *   shrinks it;
 * - document when one side is {@link TALL_RATIO} (2.5) times the other or more: a full-page
 *   screenshot or a long strip, even a small one;
 * - document when it is over Telegram's 10 MB photo limit, or when its size cannot be read;
 * - a photo otherwise.
 * No separate preview picture is sent beside a document: Telegram already shows an image document
 * with its own thumbnail, and a second message per picture is exactly what was complained about.
 */
import { MAX_TELEGRAM_PHOTO_BYTES } from "./telegram-media-limits.ts";

/** Longest side Telegram keeps for a photo; anything larger is shrunk to it. */
export const PHOTO_MAX_SIDE = 1280;
/** One side this many times the other: too tall (or wide) to read as a photo. */
export const TALL_RATIO = 2.5;

export interface PictureSize { width: number; height: number }

const u16be = (b: Uint8Array, at: number) => (b[at]! << 8) | b[at + 1]!;
const u16le = (b: Uint8Array, at: number) => b[at]! | (b[at + 1]! << 8);
const u24le = (b: Uint8Array, at: number) => b[at]! | (b[at + 1]! << 8) | (b[at + 2]! << 16);
const u32be = (b: Uint8Array, at: number) => ((b[at]! << 24) >>> 0) + (b[at + 1]! << 16) + (b[at + 2]! << 8) + b[at + 3]!;
const ascii = (b: Uint8Array, at: number, len: number) =>
  b.length < at + len ? "" : String.fromCharCode(...b.subarray(at, at + len));

/** A PNG, JPEG, GIF or WebP picture's size, or null when the bytes do not say. */
export function pictureSize(b: Uint8Array): PictureSize | null {
  const ok = (width: number, height: number) => (width > 0 && height > 0 ? { width, height } : null);
  if (b.length >= 24 && b[0] === 0x89 && ascii(b, 1, 3) === "PNG" && ascii(b, 12, 4) === "IHDR") return ok(u32be(b, 16), u32be(b, 20));
  if (b.length >= 10 && (ascii(b, 0, 6) === "GIF87a" || ascii(b, 0, 6) === "GIF89a")) return ok(u16le(b, 6), u16le(b, 8));
  if (b.length >= 30 && ascii(b, 0, 4) === "RIFF" && ascii(b, 8, 4) === "WEBP") {
    const chunk = ascii(b, 12, 4);
    if (chunk === "VP8 ") return ok(u16le(b, 26) & 0x3fff, u16le(b, 28) & 0x3fff);
    if (chunk === "VP8L") {
      const bits = b[21]! | (b[22]! << 8) | (b[23]! << 16) | (b[24]! << 24);
      return ok((bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1);
    }
    if (chunk === "VP8X") return ok(u24le(b, 24) + 1, u24le(b, 27) + 1);
    return null;
  }
  if (b.length >= 4 && b[0] === 0xff && b[1] === 0xd8) {
    // Walk the segments to the first start-of-frame; every other marker carries its own length.
    let at = 2;
    while (at + 9 < b.length) {
      if (b[at] !== 0xff) return null;
      const marker = b[at + 1]!;
      if (marker === 0xff) { at++; continue; }
      if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) { at += 2; continue; }
      const isFrame = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
      if (isFrame) return ok(u16be(b, at + 7), u16be(b, at + 5));
      at += 2 + u16be(b, at + 2);
    }
  }
  return null;
}

/** Photo or document for a picture of `bytes` bytes; see the header for the rule. */
export function pictureSendAs(size: PictureSize | null, bytes: number): "photo" | "document" {
  if (!size || bytes > MAX_TELEGRAM_PHOTO_BYTES) return "document";
  const long = Math.max(size.width, size.height);
  const short = Math.min(size.width, size.height);
  if (long > PHOTO_MAX_SIDE || long >= TALL_RATIO * short) return "document";
  return "photo";
}

/**
 * The audio formats sent with `sendAudio`, so the phone plays them in Telegram's own player: MP3
 * and M4A/M4B (AAC in MP4, by its brand), the two the Bot API documents for `sendAudio` and
 * `InputMediaAudio`. Anything else goes as a document, byte for byte.
 *
 * Ogg, FLAC and WAV are left out on purpose. A group of Ogg/Opus clips sent as audio was refused
 * by Telegram every time (08-09/12/2026: "failed to send message #1 with the error message
 * \"Wrong file identifier/HTTP URL specified\"", which is how the Bot API words the server's
 * MEDIA_EMPTY for an album item), so each such card cost one refused upload before the files went
 * as documents anyway. FLAC and WAV are outside the documented formats in the same way. The
 * refused-audio fallback in `assistant-telegram-media-batches.ts` stays for anything Telegram
 * still refuses.
 */
export function telegramAudio(b: Uint8Array): { mime: string } | null {
  if (ascii(b, 0, 3) === "ID3") return { mime: "audio/mpeg" };
  // An MPEG audio frame: 11 sync bits, then layer III (MP3). A bare AAC (ADTS) stream is left out.
  if (b.length >= 2 && b[0] === 0xff && (b[1]! & 0xe0) === 0xe0 && (b[1]! & 0x06) === 0x02) return { mime: "audio/mpeg" };
  if (ascii(b, 4, 4) === "ftyp" && /^M4[AB] $/.test(ascii(b, 8, 4))) return { mime: "audio/mp4" };
  return null;
}
