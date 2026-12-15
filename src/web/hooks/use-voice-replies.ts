/**
 * React's view of the page's voice replies (`voice-reply-store.ts`): the reply an answer has, what
 * is playing, and how Listen reads aloud here (the browser's voice or the PPM voice).
 */
import { useEffect, useState, useSyncExternalStore } from "react";
import {
  currentPlayback, subscribeVoiceReplies, voiceRepliesVersion, voiceReplyFor, type Playback,
} from "@/lib/voice-reply-store";
import {
  VOICE_ENGINE_CHANGED_EVENT, listenMode, voiceEngineInstalled, type ListenMode,
} from "@/lib/voice-reply-client";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events";

/** The reply stored under any of `keys` for this session, kept current as replies arrive. */
export function useVoiceReplyEntry(sessionId: string | undefined, keys: readonly string[]): VoiceReplyEntry | undefined {
  useSyncExternalStore(subscribeVoiceReplies, voiceRepliesVersion, voiceRepliesVersion);
  return sessionId && keys.length ? voiceReplyFor(sessionId, keys) : undefined;
}

export function usePlayback(): Playback {
  return useSyncExternalStore(subscribeVoiceReplies, currentPlayback, currentPlayback);
}

/**
 * How Listen reads aloud on this page (`listenMode`): the browser's voice, the PPM voice on the
 * host, or not at all. Read again when Settings changes the engine, the voice or Auto-listen.
 */
export function useListenMode(): ListenMode {
  const [mode, setMode] = useState<ListenMode>(() => listenMode());
  useEffect(() => {
    let live = true;
    const read = () => { void voiceEngineInstalled().then(() => { if (live) setMode(listenMode()); }); };
    read();
    window.addEventListener(VOICE_ENGINE_CHANGED_EVENT, read);
    return () => { live = false; window.removeEventListener(VOICE_ENGINE_CHANGED_EVENT, read); };
  }, []);
  return mode;
}
