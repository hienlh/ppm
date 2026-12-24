/**
 * Listen, after Reply under an answer, with its label like the bar's other buttons: reads that
 * answer aloud. With the browser's own voice (the default, `listenMode`) the whole answer is read
 * on this device, sentence by sentence, at once. With the PPM voice on the host, the first press
 * asks for the reply ("Preparing…") and plays its first sentence as soon as that is read, while the
 * rest is still being made. While it plays: Pause / Resume beside the button, and the button itself
 * stops it. One reply plays at a time on the page. A reply Auto-listen reads for a message this tab
 * sent starts by itself (`voice-reply-store.ts`); if the browser will not make sound without a tap,
 * the button says "Tap to listen".
 *
 * Drawn wherever something can read aloud. The written answer stays as it is.
 */
import { useMemo } from "react";
import { toast } from "sonner";
import { cn } from "@/lib/utils";
import { Loader2, Pause, Play, Square, Volume2 } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { openSettings } from "@/components/settings/open-settings";
import { loadUploadedAudioUrl } from "@/lib/voice-upload-audio";
import { speakAnswer, voiceReplySettingsNow } from "@/lib/voice-reply-client";
import {
  addVoiceReplies, answerId, beginPress, isLatestPress, pauseVoiceReply, playBrowserSpeech, playStream, playVoiceReplyFile,
  resumeVoiceReply, stopVoiceReply, streamFor,
} from "@/lib/voice-reply-store";
import { useListenMode, usePlayback, useVoiceReplyEntry } from "@/hooks/use-voice-replies";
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

/** The browser's own words for "no voice here could read this" (ppm/211). */
const NO_VOICE_ERRORS = new Set(["synthesis-failed", "synthesis-unavailable", "voice-unavailable", "language-unavailable"]);

export interface ListenTarget {
  sessionId: string;
  /** The answer's whole text, as Copy takes it. */
  text: string;
  turnId?: string;
  voicePath?: string;
  projectName?: string;
}

export function ListenButton({ target }: { target: ListenTarget }) {
  const mode = useListenMode();
  // The hash walks the whole answer: once per answer text, not on every store change.
  const keys = useMemo(() => voiceReplyKeysOf(target), [target.text, target.turnId, target.voicePath]);
  const textKey = keys.find((k) => k.startsWith("text:")) ?? "";
  const id = answerId(target.sessionId, textKey);
  // The browser voice keeps no files: the host's stored replies matter only to the PPM voice.
  const entry = useVoiceReplyEntry(mode === "host" ? target.sessionId : undefined, keys);
  const playback = usePlayback();
  const playing = playback.playing === id;
  const making = playback.making.has(id);
  // A browser that would not start an Auto-listen reply by itself says so here: "Tap to listen",
  // never silence (the trial's complaint was a reply that simply never spoke).
  const blocked = playback.blocked === id && !playing;

  if (!mode || !target.text.trim()) return null;

  const failed = (e: unknown) =>
    toast.error("Could not read this answer aloud", { description: e instanceof Error ? e.message : String(e) });

  const browserFailed = (error: string) => {
    if (!NO_VOICE_ERRORS.has(error)) return failed(new Error(error));
    // One id: the browser refuses sentence by sentence, and one message says it.
    toast.error("Could not read this answer aloud", {
      id: "listen-no-voice",
      description: "This browser has no voice that could read it. Install a voice on this device, or use the PPM voice: Settings → Voice Input.",
      action: { label: "Open settings", onClick: () => openSettings("voice") },
    });
  };

  const press = async () => {
    if (playing) { stopVoiceReply(); return; }
    if (making) return;
    // Before anything is awaited: the tap unlocks audio on a phone only while it still counts as a tap.
    const seq = beginPress();
    if (mode === "browser") {
      try {
        await playBrowserSpeech(id, target.text, voiceReplySettingsNow()?.speed ?? 1, browserFailed);
      } catch (e) {
        failed(e);
      }
      return;
    }
    const playFile = async (path: string) => {
      const url = await loadUploadedAudioUrl(uploadPreviewUrl(path, target.projectName));
      if (isLatestPress(seq)) await playVoiceReplyFile(id, url);
    };
    // Asks the host for the reply: the stored one, or a stream it is now being read into.
    const ask = async () => {
      const made = await speakAnswer({ session: target.sessionId, text: target.text, ...(target.turnId ? { turnId: target.turnId } : {}) });
      if ("entry" in made) { addVoiceReplies(target.sessionId, made.keys, made.entry); await playFile(made.entry.path); return; }
      // Another answer's Listen pressed meanwhile: that one plays; this reply is still made and kept.
      if (isLatestPress(seq)) playStream(id, target.sessionId, made.streamId, failed);
    };
    try {
      // A stored reply plays from its file; one being read now is followed as it is made. A stream
      // that has ended without a reply (or expired) is asked for again, once, rather than replayed.
      if (entry) { await playFile(entry.path); return; }
      const running = streamFor(id);
      if (running) {
        playStream(id, running.sessionId, running.streamId, () => { void ask().catch(failed); });
        return;
      }
      await ask();
    } catch (e) {
      failed(e);
    }
  };

  const text = playing ? "Stop" : making ? "Preparing…" : blocked ? "Tap to listen" : "Listen";
  const title = playing ? "Stop listening" : making ? "Reading the answer aloud on this host…"
    : blocked ? "The browser did not let the reply play by itself: tap to listen" : "Listen to this answer";
  const paused = playing && playback.paused;
  return (
    <>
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
    {playing && playback.pausable && (
      <button
        type="button"
        onClick={() => (paused ? resumeVoiceReply() : pauseVoiceReply())}
        title={paused ? "Resume reading" : "Pause reading"}
        aria-label={paused ? "Resume reading" : "Pause reading"}
        data-listen-pause={paused ? "paused" : "playing"}
        className={cn(
          TEXT_CONTROL_HEIGHT,
          "inline-flex items-center justify-center gap-1 rounded-md px-1.5 text-text-subtle transition-colors hover:bg-surface hover:text-text-primary",
          paused && "text-primary",
        )}
      >
        {paused ? <Play className="size-3.5" /> : <Pause className="size-3.5" />}
        <span>{paused ? "Resume" : "Pause"}</span>
      </button>
    )}
    </>
  );
}
