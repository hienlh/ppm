/**
 * Voice replies: after a turn the user opened with a voice message (or any message they sent, with
 * "always"), the answer is also read aloud on this host and announced (`voice-reply:ready`), so
 * PPM can play it and the Telegram bridge can send it as a voice note.
 *
 * Follows the chat lifecycle the way voice self-learning does (`voice-chat-learning.ts`), so it
 * works with no browser open and for Telegram too:
 * - only a message that opens a turn in an idle chat — one arriving while a turn runs joins it or
 *   waits, and that answer is not its own;
 * - only the user's own words: origin `ws` or `telegram`, no `traceOrigin` (a script posting through
 *   the socket), no forwarded card reply, another chat's message or a schedule's run. So a manager's
 *   card is never read aloud, nor a turn a watch or a schedule opened;
 * - only a turn that ended `done`: a stopped or failed answer says nothing.
 *
 * The answer's top-level text is collected as it streams (thinking and subagent text skipped), and
 * everything after `turn_ended` runs after the bus returns.
 */
import { decodeMessageBlocks } from "../../shared/chat-message-blocks.ts";
import { chatLifecycle, type ChatLifecycle } from "../chat-control/chat-lifecycle.ts";
import { createLogger } from "../logger.ts";
import { ownVoicePart } from "../voice-message/voice-hints.ts";
import {
  voiceReplyKeyForTurn, voiceReplyKeyForVoice, type VoiceReplyEntry, type VoiceReplyReadyEvent,
} from "../../shared/voice-reply-events.ts";
import type { VoiceReplyConfig } from "../../shared/voice-reply-settings.ts";
import type { SpokenText } from "./spoken-text.ts";
import type { SynthesizeInput, VoiceReplyAudio } from "./voice-reply-audio.ts";

const log = createLogger("voice-reply");

/** Text kept from one answer: far more than a spoken summary ever needs. */
const MAX_ANSWER_CHARS = 12_000;
/** A follow nobody ended (the message was refused, the turn never closed) is dropped after this. */
const FOLLOW_TTL_MS = 30 * 60 * 1000;
/**
 * A message that never got a turn going (refused, or failed before the provider said anything)
 * stops counting as a running turn after this, so the next message opens one again.
 */
const UNSTARTED_TTL_MS = 2 * 60 * 1000;

interface Running {
  at: number;
  /** The provider has said something top-level: the turn is really under way. */
  streamed: boolean;
}

interface Followed {
  sessionId: string;
  providerId: string;
  projectName: string;
  source: "ws" | "telegram";
  /** The recording's stored path when a voice message opened the turn. */
  voicePath: string | null;
  text: string;
  startedAt: number;
}

export interface VoiceReplyFollowerDeps {
  lifecycle?: ChatLifecycle;
  settings: () => VoiceReplyConfig;
  /** The engine and its model are on disk. */
  installed: () => boolean;
  build: (input: { answer: string; sessionId: string; hintLang?: string }) => Promise<SpokenText | null>;
  synth: (input: SynthesizeInput) => Promise<VoiceReplyAudio | null>;
  steps: (config: VoiceReplyConfig) => number;
  /** The language the user's last voice message in this session was spoken in. */
  spokenLanguage: (sessionId: string) => string | undefined;
  /**
   * The id of the session's newest turn in its turn index, when it has one. Asked the moment the
   * turn ends: by the time the audio exists the newest turn may be the user's next one.
   */
  resolveTurnId?: (ref: { sessionId: string; providerId: string; projectName: string }) => Promise<string | undefined>;
  /**
   * Called as the turn ends: names that turn's Telegram answer (`VoiceReplyReadyEvent.anchor`).
   * `since` is when the message that opened the turn arrived.
   */
  captureAnchor?: (sessionId: string, since: number) => string | undefined;
  record: (sessionId: string, key: string, entry: VoiceReplyEntry) => void;
  emit: (e: VoiceReplyReadyEvent) => void;
  now?: () => Date;
  defer?: (work: () => void) => void;
}

/** Starts following turns; the returned function stops it. */
export function startVoiceReplyFollower(deps: VoiceReplyFollowerDeps): () => void {
  const lifecycle = deps.lifecycle ?? chatLifecycle;
  const now = deps.now ?? (() => new Date());
  const defer = deps.defer ?? ((work: () => void) => { setTimeout(work, 0); });
  const followed = new Map<string, Followed>();
  const running = new Map<string, Running>();
  const isRunning = (sessionId: string): boolean => {
    const r = running.get(sessionId);
    if (!r) return false;
    const age = now().getTime() - r.at;
    if (age < (r.streamed ? FOLLOW_TTL_MS : UNSTARTED_TTL_MS)) return true;
    running.delete(sessionId);
    return false;
  };

  const offs = [
    lifecycle.on("user_message", (m) => {
      if (isRunning(m.sessionId)) return;
      running.set(m.sessionId, { at: now().getTime(), streamed: false });
      followed.delete(m.sessionId);
      if ((m.origin !== "ws" && m.origin !== "telegram") || m.traceOrigin) return;
      let config: VoiceReplyConfig;
      try {
        config = deps.settings();
        if (config.enabled !== true || !deps.installed()) return;
      } catch {
        return;
      }
      const decoded = decodeMessageBlocks(m.text);
      // Someone else's words, a card's forwarded reply or a schedule's prompt: not the user talking.
      if (decoded.fromSession || decoded.userWords || decoded.cardContext || decoded.scheduleRun) return;
      const voice = ownVoicePart(decoded.content);
      if (!voice && config.when !== "always") return;
      followed.set(m.sessionId, {
        sessionId: m.sessionId, providerId: m.providerId, projectName: m.projectName,
        source: m.origin, voicePath: voice?.path ?? null, text: "", startedAt: now().getTime(),
      });
    }),
    lifecycle.on("stream", ({ sessionId, event }) => {
      const e = event as { type?: string; content?: unknown; parentToolUseId?: string };
      if (!e.parentToolUseId && (e.type === "text" || e.type === "thinking" || e.type === "tool_use")) {
        const r = running.get(sessionId);
        if (r) r.streamed = true;
        else running.set(sessionId, { at: now().getTime(), streamed: true });
      }
      const f = followed.get(sessionId);
      if (!f || e.parentToolUseId || e.type !== "text" || typeof e.content !== "string") return;
      if (f.text.length < MAX_ANSWER_CHARS) f.text = (f.text + e.content).slice(0, MAX_ANSWER_CHARS);
    }),
    lifecycle.on("migrated", ({ oldSessionId, newSessionId }) => {
      const r = running.get(oldSessionId);
      if (r) { running.delete(oldSessionId); running.set(newSessionId, r); }
      const f = followed.get(oldSessionId);
      if (!f) return;
      followed.delete(oldSessionId);
      followed.set(newSessionId, { ...f, sessionId: newSessionId });
    }),
    lifecycle.on("turn_ended", (t) => {
      if (t.turnStillRunning) return;
      running.delete(t.sessionId);
      const f = followed.get(t.sessionId);
      followed.delete(t.sessionId);
      if (!f || t.outcome !== "done" || t.cancelledBy) return;
      if (now().getTime() - f.startedAt > FOLLOW_TTL_MS) return;
      const answer = f.text.trim() || t.finalText?.trim() || "";
      if (!answer) return;
      // Which turn and which Telegram answer this is, taken now rather than once the audio exists.
      let anchor: string | undefined;
      try { anchor = deps.captureAnchor?.(f.sessionId, f.startedAt); } catch { /* no anchor: sent unthreaded */ }
      const turnId = (deps.resolveTurnId?.({ sessionId: f.sessionId, providerId: f.providerId, projectName: f.projectName }) ?? Promise.resolve(undefined))
        .catch(() => undefined);
      defer(() => { void speak(f, answer, turnId, anchor); });
    }),
  ];

  async function speak(f: Followed, answer: string, turnIdAtEnd: Promise<string | undefined>, anchor: string | undefined): Promise<void> {
    const started = Date.now();
    try {
      const config = deps.settings();
      if (config.enabled !== true) return;
      const spoken = await deps.build({ answer, sessionId: f.sessionId, hintLang: deps.spokenLanguage(f.sessionId) });
      if (!spoken) return;
      const builtMs = Date.now() - started;
      const audio = await deps.synth({ text: spoken.text, lang: spoken.lang, sid: config.sid, speed: config.speed, steps: deps.steps(config) });
      if (!audio) return;
      const entry: VoiceReplyEntry = {
        path: audio.path, durationSec: Math.round(audio.durationSec * 10) / 10, lang: spoken.lang, sid: config.sid, createdAt: now().toISOString(),
      };
      const keys: string[] = [];
      if (f.voicePath) keys.push(voiceReplyKeyForVoice(f.voicePath));
      const turnId = await turnIdAtEnd;
      if (turnId) keys.push(voiceReplyKeyForTurn(turnId));
      if (!keys.length) {
        log.info("voice reply made but nothing to attach it to (no voice message, no turn index)");
        return;
      }
      for (const key of keys) deps.record(f.sessionId, key, entry);
      // Times and the route only: what was said never goes into the log.
      log.info(`voice reply ready in ${Date.now() - started} ms (text ${builtMs} ms via ${spoken.via}, speech ${audio.synthMs} ms, ${entry.durationSec} s, ${spoken.lang})`);
      deps.emit({ ...entry, sessionId: f.sessionId, keys, source: f.source, telegramReady: audio.mime === "audio/ogg", ...(anchor ? { anchor } : {}) });
    } catch (e) {
      log.warn(`voice reply failed: ${(e as Error)?.message ?? e}`);
    }
  }

  return () => {
    for (const off of offs) off();
    followed.clear();
    running.clear();
  };
}
