/**
 * In-process announcements of a finished voice reply: the Telegram bridge sends the voice note,
 * and the server forwards the event to browsers on `/ws/global`. A listener that throws never
 * reaches the others or the follower.
 */
import { createLogger } from "../logger.ts";
import type { VoiceReplyReadyEvent, VoiceReplyStartedEvent } from "../../shared/voice-reply-events.ts";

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

type StartedListener = (e: VoiceReplyStartedEvent) => void;
const startedListeners = new Set<StartedListener>();

/** A reply has started being read (`voice-reply-stream.ts`): browsers can follow it as it is made. */
export function onVoiceReplyStarted(listener: StartedListener): () => void {
  startedListeners.add(listener);
  return () => { startedListeners.delete(listener); };
}

export function emitVoiceReplyStarted(e: VoiceReplyStartedEvent): void {
  for (const l of [...startedListeners]) {
    try {
      l(e);
    } catch (err) {
      log.warn(`a voice reply listener failed: ${(err as Error)?.message ?? err}`);
    }
  }
}
