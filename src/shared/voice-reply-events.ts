/**
 * A voice reply as the server stores it and announces it (`voice-reply:ready` on `/ws/global`),
 * and as the chat reads it back (`GET /api/chat/sessions/:id/voice-replies`).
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

export interface VoiceReplyReadyEvent extends VoiceReplyEntry {
  sessionId: string;
  turnId: string;
  /** The browser tab whose message opened the turn, when it came from one: only that tab plays it by itself. */
  clientId?: string;
}

export const VOICE_REPLY_READY_EVENT = "voice-reply:ready";
