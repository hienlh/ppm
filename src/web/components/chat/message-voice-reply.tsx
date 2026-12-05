/**
 * The voice reply under an answer: a small player for the spoken summary PPM read on the host.
 * The written answer above it stays the whole answer; this is the short version to listen to.
 */
import { loadUploadedAudioUrl } from "@/lib/voice-upload-audio";
import type { ChatMessage } from "../../../types/chat";
import { decodeMessageBlocks } from "../../../shared/chat-message-blocks";
import { isStoredVoicePath, splitVoiceMessage } from "../../../shared/voice-message";
import { voiceReplyKeyForTurn, voiceReplyKeyForVoice, type VoiceReplyEntry } from "../../../shared/voice-reply-events";
import { uploadPreviewUrl } from "./message-media";
import { VoiceAudioPlayer } from "./voice-audio-player";

/**
 * The keys an answer's voice reply may be stored under: the recording of the user message that
 * opened its run, then the turn id. `idx` is the answer's last row; rows before it back to the
 * user's message are the same answer.
 */
export function voiceReplyKeysFor(rows: readonly ChatMessage[], idx: number): string[] {
  const keys: string[] = [];
  let j = idx;
  while (j >= 0 && rows[j]!.role === "assistant") j--;
  const user = rows[j];
  if (user?.role === "user") {
    const voice = splitVoiceMessage(decodeMessageBlocks(user.content).content).voice;
    if (voice && isStoredVoicePath(voice.path)) keys.push(voiceReplyKeyForVoice(voice.path));
  }
  const turnId = rows[idx]?.turnId;
  if (turnId) keys.push(voiceReplyKeyForTurn(turnId));
  return keys;
}

export function MessageVoiceReply({ entry, projectName, autoPlay }: { entry: VoiceReplyEntry; projectName?: string; autoPlay?: boolean }) {
  const src = uploadPreviewUrl(entry.path, projectName);
  return (
    <div data-voice-reply="" aria-label="Voice reply" className="mt-2 flex max-w-[320px] items-center gap-2 rounded-xl border border-border-soft bg-panel px-2.5 py-1.5">
      <span className="shrink-0 text-[11px] font-medium text-text-3">Voice</span>
      <VoiceAudioPlayer
        src={() => loadUploadedAudioUrl(src)}
        durationSec={entry.durationSec}
        bars={28}
        size="sm"
        seed={entry.path}
        autoPlay={autoPlay}
        autoPlayOnce={entry.path}
        className="min-w-0 flex-1"
      />
    </div>
  );
}
