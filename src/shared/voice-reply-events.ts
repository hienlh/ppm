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
}

/**
 * How a chat finds the voice reply of an answer: `voice:<path>` when the turn was opened by a voice
 * message (the recording's stored path, unique per message), and `turn:<turnId>` when the session's
 * turn index named the turn (always tried; a provider without an index has none).
 */
export function voiceReplyKeyForVoice(path: string): string {
  return `voice:${path}`;
}
export function voiceReplyKeyForTurn(turnId: string): string {
  return `turn:${turnId}`;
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
}

export const VOICE_REPLY_READY_EVENT = "voice-reply:ready";
