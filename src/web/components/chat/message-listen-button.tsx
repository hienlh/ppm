/**
 * Listen, beside Copy under an answer: reads that answer aloud on the host and plays it. Pressing
 * it makes the reply the first time (a spinner while it is made), plays it, and pressing again
 * stops it. One reply plays at a time on the page. A reply Auto-listen made for the answer to a
 * voice message this tab sent starts playing by itself here, once.
 *
 * Drawn only where the speech engine is installed. The written answer stays the whole answer; the
 * spoken one is a summary to listen to.
 */
import { useEffect, useMemo } from "react";
import { toast } from "sonner";
import { cn } from "@/lib/utils";
import { Loader2, Square, Volume2 } from "@/lib/icons";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import { loadUploadedAudioUrl } from "@/lib/voice-upload-audio";
import { speakAnswer } from "@/lib/voice-reply-client";
import {
  addVoiceReplies, beginPress, clearAutoplay, isLatestPress, pendingAutoplay, playVoiceReply, setMaking, stopVoiceReply,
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

  // Auto-listen: the reply to the voice message this tab just sent plays by itself, once.
  const autoplay = !!entry && playback.autoplay?.path === entry.path;
  useEffect(() => {
    if (!autoplay || !entry) return;
    const fresh = pendingAutoplay(entry.path);
    clearAutoplay(entry.path);
    // A browser that refuses to play without a press just leaves the button, unpressed.
    if (fresh) void play(entry.path).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoplay, entry?.path]);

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

  const label = playing ? "Stop listening" : making ? "Reading the answer aloud…" : "Listen to this answer";
  return (
    <button
      type="button"
      onClick={() => void press()}
      title={label}
      aria-label={label}
      aria-busy={making || undefined}
      data-listen-state={playing ? "playing" : making ? "making" : entry ? "ready" : "idle"}
      className={cn(
        ICON_CONTROL_SIZE,
        "inline-flex items-center justify-center rounded-md text-text-subtle transition-colors hover:bg-surface hover:text-text-primary",
        playing && "text-primary",
      )}
    >
      {making ? <Loader2 className="size-3.5 animate-spin" /> : playing ? <Square className="size-3.5" /> : <Volume2 className="size-3.5" />}
    </button>
  );
}
