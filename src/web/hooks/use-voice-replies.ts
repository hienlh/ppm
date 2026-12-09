/**
 * React's view of the page's voice replies (`voice-reply-store.ts`): the reply an answer has, what
 * is playing, and whether the speech engine is installed here at all.
 */
import { useEffect, useState, useSyncExternalStore } from "react";
import {
  currentPlayback, subscribeVoiceReplies, voiceRepliesVersion, voiceReplyFor, type Playback,
} from "@/lib/voice-reply-store";
import { VOICE_ENGINE_CHANGED_EVENT, voiceEngineInstalled, voiceEngineInstalledNow } from "@/lib/voice-reply-client";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events";

/** The reply stored under any of `keys` for this session, kept current as replies arrive. */
export function useVoiceReplyEntry(sessionId: string | undefined, keys: readonly string[]): VoiceReplyEntry | undefined {
  useSyncExternalStore(subscribeVoiceReplies, voiceRepliesVersion, voiceRepliesVersion);
  return sessionId && keys.length ? voiceReplyFor(sessionId, keys) : undefined;
}

export function usePlayback(): Playback {
  return useSyncExternalStore(subscribeVoiceReplies, currentPlayback, currentPlayback);
}

/** Whether Listen can work on this host: the engine and its model are installed. */
export function useVoiceEngineInstalled(): boolean {
  const [installed, setInstalled] = useState(() => voiceEngineInstalledNow() ?? false);
  useEffect(() => {
    let live = true;
    const read = () => { void voiceEngineInstalled().then((v) => { if (live) setInstalled(v); }); };
    read();
    window.addEventListener(VOICE_ENGINE_CHANGED_EVENT, read);
    return () => { live = false; window.removeEventListener(VOICE_ENGINE_CHANGED_EVENT, read); };
  }, []);
  return installed;
}
