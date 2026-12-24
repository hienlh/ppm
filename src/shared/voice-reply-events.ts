/**
 * A voice reply as the server stores it and announces it (`voice-reply:ready` on `/ws/global`),
 * and as the chat reads it back (`GET /api/speech/voice-replies?session=`).
 */

export interface VoiceReplyEntry {
  /** A stored voice file (`isStoredVoicePath`), played through the uploads route. */
  path: string;
  durationSec: number;
  /** The language it was read in. */
  lang: string;
  sid: number;
  createdAt: string;
  /** The model it was read with (ppm-rs, ppm/177); absent for Supertonic 3. */
  model?: string;
}

/**
 * How a chat finds the voice reply of an answer:
 * - `voice:<path>` when the turn was opened by a voice message (the recording's stored path);
 * - `turn:<turnId>` when the session's turn index named the turn;
 * - `text:<hash>` from the answer's own text, always.
 *
 * The text key is the one an answer on screen can always work out. A message still streaming in
 * has no turn id (history stamps it only when it is read back), so an answer to a typed message
 * found its reply only after a reload, when the turn key was all there was.
 */
export function voiceReplyKeyForVoice(path: string): string {
  return `voice:${path}`;
}
export function voiceReplyKeyForTurn(turnId: string): string {
  return `turn:${turnId}`;
}
export function voiceReplyKeyForText(text: string): string {
  return `text:${answerTextHash(text)}`;
}

/**
 * A hash of an answer's text that ignores whitespace: the server collects the answer from the
 * stream's text pieces, the chat joins its messages with blank lines, and both must land on the
 * same key. cyrb53 (53 bits, synchronous): `crypto.subtle` is missing on a plain-HTTP LAN origin.
 */
export function answerTextHash(text: string): string {
  const s = text.normalize("NFC").replace(/\s+/g, "");
  let h1 = 0xdeadbeef, h2 = 0x41c6ce57;
  for (let i = 0; i < s.length; i++) {
    const ch = s.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 2654435761);
    h2 = Math.imul(h2 ^ ch, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return (4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(16);
}

/** Every key an answer may find its reply under, most specific first. */
export function voiceReplyKeysOf(answer: { text: string; voicePath?: string; turnId?: string }): string[] {
  const keys: string[] = [];
  if (answer.voicePath) keys.push(voiceReplyKeyForVoice(answer.voicePath));
  if (answer.turnId) keys.push(voiceReplyKeyForTurn(answer.turnId));
  if (answer.text.trim()) keys.push(voiceReplyKeyForText(answer.text));
  return keys;
}

export interface VoiceReplyReadyEvent extends VoiceReplyEntry {
  sessionId: string;
  /** Every key the entry was stored under. */
  keys: string[];
  /** Where the message that opened the turn came from: a Telegram one also gets a voice note there. */
  source: "ws" | "telegram";
  /** The Ogg/Opus file Telegram can show as a voice note; absent when only a WAV could be made. */
  telegramReady: boolean;
  /**
   * Names the Telegram answer this reply belongs to, taken when its turn ended: by the time the
   * audio exists the user may have sent another message, whose answer is then the newest one.
   */
  anchor?: string;
  /** Made because someone pressed Listen: that device plays it, and no other plays it by itself. */
  requested?: true;
}

export const VOICE_REPLY_READY_EVENT = "voice-reply:ready";

/**
 * A reply has started being read aloud, piece by piece (`voice-reply:started` on `/ws/global`). A
 * browser follows it at `GET /api/speech/voice-replies/stream/<streamId>` to play the first sentence
 * while the rest is still being made; `voice-reply:ready` follows once it is all stored.
 */
export interface VoiceReplyStartedEvent {
  sessionId: string;
  streamId: string;
  /** Every key the reply will be stored under (the text key always among them). */
  keys: string[];
  /** Made because someone pressed Listen: that device plays it, no other plays it by itself. */
  requested?: true;
}

export const VOICE_REPLY_STARTED_EVENT = "voice-reply:started";

/** One line of a followed stream (`application/x-ndjson`): a piece, then the stored reply or why not. */
export type VoiceReplyStreamLine =
  | { pcm: string; sr: number }
  | { done: VoiceReplyEntry; keys: string[] }
  | { error: string; status: number; reason?: VoiceReplyRefusal; lang?: string };

/**
 * Why no installed voice model reads an answer (ppm-rs, ppm/177): `language` (with the answer's
 * `lang`) or `not_installed`. It ends a followed stream, whoever opened it, and comes with
 * `voice-reply:skipped` when Auto-listen made no reply.
 */
export type VoiceReplyRefusal = "language" | "not_installed";

/** Auto-listen made no reply: no installed model reads the answer (`voice-reply:skipped`). */
export interface VoiceReplySkippedEvent {
  sessionId: string;
  keys: string[];
  reason: VoiceReplyRefusal;
  lang: string;
}

export const VOICE_REPLY_SKIPPED_EVENT = "voice-reply:skipped";

/** The language's English name ("Chinese"), or its code when the browser has no name for it. */
export function languageName(lang: string): string {
  try {
    return new Intl.DisplayNames(["en"], { type: "language" }).of(lang) ?? lang;
  } catch {
    return lang;
  }
}

/** What Listen shows when a stream ends with `{ error }`: why no voice reads it, when the server said. */
export function streamErrorMessage(line: { error: string; reason?: VoiceReplyRefusal; lang?: string }): string {
  if (line.reason === "language" && line.lang) return `No installed voice reads ${languageName(line.lang)}`;
  return line.error;
}
