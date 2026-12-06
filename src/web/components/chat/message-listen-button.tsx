/**
 * Listen, after Reply under an answer, with its label like the bar's other buttons: reads that
 * answer aloud on the host and plays it. Pressing it makes the reply the first time ("Preparing…"),
 * plays it ("Stop"), and pressing again stops it. One reply plays at a time on the page. A reply
 * Auto-listen made for a message this tab sent starts playing by itself here, once; if the browser
 * will not start it without a tap, the button says "Tap to listen".
 *
 * Drawn only where the speech engine is installed. The written answer stays the whole answer; the
 * spoken one is a summary to listen to.
 */
import { useEffect, useMemo } from "react";
import { toast } from "sonner";
import { cn } from "@/lib/utils";
import { Loader2, Square, Volume2 } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { loadUploadedAudioUrl } from "@/lib/voice-upload-audio";
import { speakAnswer } from "@/lib/voice-reply-client";
import {
  addVoiceReplies, beginPress, clearAutoplay, isLatestPress, markAutoplayBlocked, pendingAutoplay, playVoiceReply, setMaking,
  stopVoiceReply,
} from "@/lib/voice-reply-store";
import { usePlayback, useVoiceEngineInstalled, useVoiceReplyEntry } from "@/hooks/use-voice-replies";
import { decodeMessageBlocks } from "../../../shared/chat-message-blocks";
import { isStoredVoicePath, splitVoiceMessage } from "../../../shared/voice-message";
import { voiceReplyKeysOf } from "../../../shared/voice-reply-events";
import type { ChatMessage } from "../../../types/chat";
import { uploadPreviewUrl } from "./message-media";

/** The recording of the user message that opened the answer ending at `idx`, if it was a voice message. */
export function voicePathBefore(rows: readonly ChatMessage[], idx: number): string | undefined {
  let j = idx;
  while (j >= 0 && rows[j]!.role === "assistant") j--;
  const user = rows[j];
  if (user?.role !== "user") return undefined;
  const voice = splitVoiceMessage(decodeMessageBlocks(user.content).content).voice;
  return voice && isStoredVoicePath(voice.path) ? voice.path : undefined;
}

export interface ListenTarget {
  sessionId: string;
  /** The answer's whole text, as Copy takes it. */
  text: string;
  turnId?: string;
  voicePath?: string;
  projectName?: string;
}

export function ListenButton({ target }: { target: ListenTarget }) {
  const installed = useVoiceEngineInstalled();
  // The hash walks the whole answer: once per answer text, not on every store change.
  const keys = useMemo(() => voiceReplyKeysOf(target), [target.text, target.turnId, target.voicePath]);
  const textKey = keys.find((k) => k.startsWith("text:")) ?? "";
  const entry = useVoiceReplyEntry(target.sessionId, keys);
  const playback = usePlayback();
  const playing = !!entry && playback.playing === entry.path;
  const making = playback.making.has(textKey);

  const play = async (path: string) => {
    const url = await loadUploadedAudioUrl(uploadPreviewUrl(path, target.projectName));
    await playVoiceReply(path, url);
  };

  // Auto-listen: the reply to the message this tab just sent plays by itself, once.
  const autoplay = !!entry && playback.autoplay?.path === entry.path;
  useEffect(() => {
    if (!autoplay || !entry) return;
    const path = entry.path;
    const fresh = pendingAutoplay(path);
    clearAutoplay(path);
    // A browser that will not start sound this long after a tap says so on the button: "Tap to
    // listen", never silence (the trial's complaint was a reply that simply never spoke).
    if (fresh) void play(path).catch(() => markAutoplayBlocked(path));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoplay, entry?.path]);
  const blocked = !!entry && playback.blocked === entry.path && !playing;

  if (!installed || !target.text.trim()) return null;

  const press = async () => {
    if (playing) { stopVoiceReply(); return; }
    if (making) return;
    // Before anything is awaited: the tap unlocks audio on iOS only while it still counts as a tap.
    const seq = beginPress();
    try {
      let path = entry?.path;
      if (!path) {
        setMaking(textKey, true);
        try {
          const made = await speakAnswer({ session: target.sessionId, text: target.text, ...(target.turnId ? { turnId: target.turnId } : {}) });
          addVoiceReplies(target.sessionId, made.keys, made.entry);
          path = made.entry.path;
        } finally {
          setMaking(textKey, false);
        }
      }
      // Another answer's Listen pressed meanwhile: that one plays, this one is ready for later.
      if (isLatestPress(seq)) await play(path);
    } catch (e) {
      toast.error("Could not read this answer aloud", { description: e instanceof Error ? e.message : String(e) });
    }
  };

  const text = playing ? "Stop" : making ? "Preparing…" : blocked ? "Tap to listen" : "Listen";
  const title = playing ? "Stop listening" : making ? "Reading the answer aloud on this host…"
    : blocked ? "The browser did not let the reply play by itself: tap to listen" : "Listen to this answer";
  return (
    <button
      type="button"
      onClick={() => void press()}
      title={title}
      aria-label={text === "Listen" ? "Listen to this answer" : text}
      aria-busy={making || undefined}
      data-listen-state={playing ? "playing" : making ? "making" : blocked ? "blocked" : entry ? "ready" : "idle"}
      // The action bar's ghost-pill look (Copy, Reply), at the text-button height: 28px, 26px on a phone.
      className={cn(
        TEXT_CONTROL_HEIGHT,
        "inline-flex items-center justify-center gap-1 rounded-md px-1.5 text-text-subtle transition-colors hover:bg-surface hover:text-text-primary",
        (playing || blocked) && "text-primary",
        blocked && "bg-primary/10 font-medium",
      )}
    >
      {making ? <Loader2 className="size-3.5 animate-spin" /> : playing ? <Square className="size-3.5" /> : <Volume2 className="size-3.5" />}
      <span>{text}</span>
    </button>
  );
}
