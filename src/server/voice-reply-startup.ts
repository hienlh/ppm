/**
 * Starts voice replies with their real parts: the follower that reads answers aloud, and the
 * forwarding of each finished reply to browsers on `/ws/global` (`voice-reply:ready`). Called by
 * the server at start, and by e2e fixtures that run a server of their own.
 */
import { startVoiceReplyFollower } from "../services/voice-reply/voice-reply-follower.ts";
import { buildSpokenText } from "../services/voice-reply/spoken-text.ts";
import { synthesizeVoiceReply } from "../services/voice-reply/voice-reply-audio.ts";
import { readVoiceReplySettings, voiceReplySteps } from "../services/voice-reply/voice-reply-settings.ts";
import { readVoiceReplies, recordVoiceReply } from "../services/voice-reply/voice-reply-index.ts";
import {
  emitVoiceReplyReady, emitVoiceReplyStarted, onVoiceReplyReady, onVoiceReplyStarted,
} from "../services/voice-reply/voice-reply-bus.ts";
import { renameSpokenLanguage, spokenLanguageOf } from "../services/voice-reply/spoken-language-memo.ts";
import { anchorAnswerTurn } from "../services/assistant-telegram/assistant-telegram-own-answers.ts";
import { chatLifecycle } from "../services/chat-control/chat-lifecycle.ts";
import { getTtsStatus } from "../services/text-to-speech/tts-install.service.ts";
import { listSessionTurns } from "../services/session-turns/session-turn-index.service.ts";
import { resolveChatProjectPath } from "./helpers/resolve-chat-project.ts";
import { VOICE_REPLY_READY_EVENT, VOICE_REPLY_STARTED_EVENT } from "../shared/voice-reply-events.ts";
import type { VoiceReplyFollowerDeps } from "../services/voice-reply/voice-reply-follower.ts";

/** The newest turn's id in the session's turn index; undefined for a provider or session without one. */
async function newestTurnId(ref: { sessionId: string; providerId: string; projectName: string }): Promise<string | undefined> {
  if (ref.providerId !== "claude" && ref.providerId !== "codex") return undefined;
  const { turns } = await listSessionTurns({ sessionId: ref.sessionId, providerId: ref.providerId, projectPath: resolveChatProjectPath(ref.projectName) });
  return turns.at(-1)?.turnId;
}

export function startVoiceReplies(opts: { broadcast: (event: unknown) => void; deps?: Partial<VoiceReplyFollowerDeps> }): () => void {
  // The anchor only means something to the Telegram bridge in this process: browsers are not sent it.
  const offBroadcast = onVoiceReplyReady(({ anchor: _anchor, ...e }) => opts.broadcast({ type: VOICE_REPLY_READY_EVENT, ...e }));
  const offStarted = onVoiceReplyStarted((e) => opts.broadcast({ type: VOICE_REPLY_STARTED_EVENT, ...e }));
  const offRename = (opts.deps?.lifecycle ?? chatLifecycle).on("migrated", ({ oldSessionId, newSessionId }) => {
    renameSpokenLanguage(oldSessionId, newSessionId);
  });
  const stopFollower = startVoiceReplyFollower({
    settings: readVoiceReplySettings,
    installed: () => getTtsStatus().installed,
    build: (input) => buildSpokenText(input),
    synth: synthesizeVoiceReply,
    steps: voiceReplySteps,
    spokenLanguage: (id) => spokenLanguageOf(id),
    resolveTurnId: newestTurnId,
    captureAnchor: anchorAnswerTurn,
    record: recordVoiceReply,
    existing: (sessionId, keys) => { const stored = readVoiceReplies(sessionId); return keys.map((k) => stored[k]).find(Boolean); },
    emit: emitVoiceReplyReady,
    emitStarted: emitVoiceReplyStarted,
    ...opts.deps,
  });
  return () => { stopFollower(); offBroadcast(); offStarted(); offRename(); };
}
