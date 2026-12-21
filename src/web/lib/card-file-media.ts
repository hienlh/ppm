/**
 * Which files on a report card play inline, and with what type. Pure, so it runs under `bun:test`.
 *
 * The server sniffs a card file's bytes into `image | video | pdf | other` and serves only the
 * picture, video and PDF types inline. Audio is `other` there (served as a download), so the card
 * decides it here: the name picks the *candidate* (`wav`, `mp3`, `m4a`, `ogg`), and the file's own
 * first bytes pick the type the player is given (`sniffAudioMime`). A `.wav` that is really HTML
 * therefore gets no player, the same rule the server applies to a `.png`.
 */
import type { CardFile } from "../../shared/card-files";

/** Extensions that make a file worth fetching for a player. */
const AUDIO_EXTENSIONS = new Set(["wav", "mp3", "m4a", "ogg"]);

/** The largest audio file the card plays inline; larger ones are Download only. */
export const CARD_AUDIO_PREVIEW_MAX_BYTES = 100 * 1024 * 1024;
/** Audio up to this size is fetched when the card shows, so its length is known before the first tap. */
export const CARD_AUDIO_EAGER_MAX_BYTES = 8 * 1024 * 1024;
/** The largest video the card plays inline (streamed with Range); larger ones keep Open and Download. */
export const CARD_VIDEO_INLINE_MAX_BYTES = 200 * 1024 * 1024;

function extensionOf(name: string): string {
  const base = name.slice(Math.max(name.lastIndexOf("/"), name.lastIndexOf("\\")) + 1).toLowerCase();
  const dot = base.lastIndexOf(".");
  return dot > 0 ? base.slice(dot + 1) : "";
}

/** How the card treats an audio-named file. */
export type CardAudioPlan = { play: true } | { play: false; tooLarge: boolean };

/**
 * Whether `file` gets an inline audio player. A video sniffed from an MP4 box (an `.m4a` whose brand
 * is `mp42`/`isom`) counts too: the container is the same and the server calls it a video.
 */
export function cardAudioPlan(file: Pick<CardFile, "kind" | "name" | "size">): CardAudioPlan {
  const ext = extensionOf(file.name);
  const named = AUDIO_EXTENSIONS.has(ext) && (file.kind === "other" || (file.kind === "video" && ext === "m4a"));
  if (!named) return { play: false, tooLarge: false };
  if (file.size > CARD_AUDIO_PREVIEW_MAX_BYTES) return { play: false, tooLarge: true };
  return { play: true };
}

/** A video card file plays inline while it is no larger than {@link CARD_VIDEO_INLINE_MAX_BYTES}. */
export function cardVideoInline(file: Pick<CardFile, "kind" | "size">): boolean {
  return file.kind === "video" && file.size <= CARD_VIDEO_INLINE_MAX_BYTES;
}

const startsWith = (b: Uint8Array, sig: readonly number[], at = 0): boolean =>
  b.length >= at + sig.length && sig.every((v, i) => b[at + i] === v);
const ascii = (b: Uint8Array, at: number, len: number): string =>
  b.length < at + len ? "" : String.fromCharCode(...b.subarray(at, at + len));

/** The audio type the first bytes of a file say it is (at least 12 bytes), or null when they say nothing audible. */
export function sniffAudioMime(head: Uint8Array): string | null {
  if (ascii(head, 0, 4) === "RIFF" && ascii(head, 8, 4) === "WAVE") return "audio/wav";
  if (ascii(head, 0, 4) === "OggS") return "audio/ogg";
  if (ascii(head, 0, 3) === "ID3") return "audio/mpeg";
  // An MPEG frame header: 11 sync bits, then a valid layer (not 00) and version (not 01).
  if (head.length >= 2 && head[0] === 0xff && (head[1]! & 0xe0) === 0xe0 && (head[1]! & 0x06) !== 0 && (head[1]! & 0x18) !== 0x08) return "audio/mpeg";
  if (ascii(head, 4, 4) === "ftyp") return "audio/mp4";
  return null;
}

/** `1:05`, `0:07`, `1:02:09`: a length as the player shows it; `--:--` while it is unknown. */
export function formatClock(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "--:--";
  const whole = Math.floor(seconds);
  const h = Math.floor(whole / 3600), m = Math.floor((whole % 3600) / 60), s = whole % 60;
  const two = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
}

/**
 * The next audio file after `currentId` in card order, or null at the end: what plays when one ends,
 * so a card with several clips runs through them one by one.
 */
export function nextAudioId(files: readonly Pick<CardFile, "id" | "kind" | "name" | "size">[], currentId: string): string | null {
  const at = files.findIndex((f) => f.id === currentId);
  if (at < 0) return null;
  const next = files.slice(at + 1).find((f) => cardAudioPlan(f).play);
  return next ? next.id : null;
}
