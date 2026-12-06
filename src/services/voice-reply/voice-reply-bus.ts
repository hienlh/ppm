/**
 * In-process announcements of a finished voice reply: the Telegram bridge sends the voice note,
 * and the server forwards the event to browsers on `/ws/global`. A listener that throws never
 * reaches the others or the follower.
 */
import { createLogger } from "../logger.ts";
import type { VoiceReplyReadyEvent } from "../../shared/voice-reply-events.ts";

const log = createLogger("voice-reply");

type Listener = (e: VoiceReplyReadyEvent) => void;
const listeners = new Set<Listener>();

export function onVoiceReplyReady(listener: Listener): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function emitVoiceReplyReady(e: VoiceReplyReadyEvent): void {
  for (const l of [...listeners]) {
    try {
      l(e);
    } catch (err) {
      log.warn(`a voice reply listener failed: ${(err as Error)?.message ?? err}`);
    }
  }
}
