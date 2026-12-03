/**
 * The voice replies of one chat, by key (`voice-reply-events.ts`): read once when the chat opens,
 * then kept current from `voice-reply:ready` on `/ws/global`. A reply that just arrived for a session
 * this tab spoke into is marked to play by itself.
 */
import { useEffect, useState } from "react";
import { fetchVoiceReplies, takeAutoplay } from "@/lib/voice-reply-client";
import { VOICE_REPLY_READY_EVENT, type VoiceReplyEntry, type VoiceReplyReadyEvent } from "../../shared/voice-reply-events";

export interface VoiceReplies {
  byKey: Record<string, VoiceReplyEntry>;
  /** The path of the reply that should start playing by itself, once. */
  autoplayPath: string | null;
}

const EMPTY: VoiceReplies = { byKey: {}, autoplayPath: null };

export function useVoiceReplies(sessionId: string | undefined): VoiceReplies {
  const [state, setState] = useState<VoiceReplies>(EMPTY);

  useEffect(() => {
    setState(EMPTY);
    if (!sessionId) return;
    let live = true;
    fetchVoiceReplies(sessionId)
      .then((byKey) => { if (live) setState((s) => ({ ...s, byKey: { ...byKey, ...s.byKey } })); })
      .catch(() => { /* a PPM without voice replies: nothing to draw */ });
    const onReady = (e: Event) => {
      const d = (e as CustomEvent<VoiceReplyReadyEvent>).detail;
      if (!d || d.sessionId !== sessionId) return;
      const entry: VoiceReplyEntry = { path: d.path, durationSec: d.durationSec, lang: d.lang, sid: d.sid, createdAt: d.createdAt };
      const autoplay = typeof document !== "undefined" && document.visibilityState === "visible" && takeAutoplay(sessionId);
      setState((s) => ({
        byKey: { ...s.byKey, ...Object.fromEntries(d.keys.map((k) => [k, entry])) },
        autoplayPath: autoplay ? d.path : s.autoplayPath,
      }));
    };
    window.addEventListener(VOICE_REPLY_READY_EVENT, onReady);
    return () => { live = false; window.removeEventListener(VOICE_REPLY_READY_EVENT, onReady); };
  }, [sessionId]);

  return state;
}
