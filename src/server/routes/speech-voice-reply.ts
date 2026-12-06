/**
 * Voice replies in Settings → Voice: the engine's install status, Install (which requires the
 * model's license to be accepted), Remove, the settings row, and "Listen" — one fixed sentence
 * read in the chosen voice so a voice can be picked by ear.
 *
 * Mounted under `/api/speech`, so every route is behind `authMiddleware`.
 */
import type { Hono } from "hono";
import { mkdirSync, readFileSync, rmSync } from "node:fs";
import { resolve } from "node:path";
import { randomUUID } from "node:crypto";
import { err, ok } from "../../types/api.ts";
import {
  getTtsStatus, startTtsInstall, uninstallTts,
} from "../../services/text-to-speech/tts-install.service.ts";
import { DEFAULT_TTS_MODEL_ID, OPENRAIL_M_RESTRICTIONS, ttsModelById } from "../../services/text-to-speech/tts-catalog.ts";
import { ttsLibDir, ttsModelDir, ttsTmpDir } from "../../services/text-to-speech/tts-paths.ts";
import { runTtsSynth, ttsBusy } from "../../services/text-to-speech/tts-synth-runner.ts";
import { readVoiceReplySettings, updateVoiceReplySettings, voiceReplySteps } from "../../services/voice-reply/voice-reply-settings.ts";
import { isSpokenLanguage, normalizeVoiceReplyConfig, type VoiceReplyPatch } from "../../shared/voice-reply-settings.ts";
import { ffmpegAvailable, memoryTooLow, synthesizeVoiceReply } from "../../services/voice-reply/voice-reply-audio.ts";
import { isVoiceReplySessionId, readVoiceReplies, recordVoiceReply } from "../../services/voice-reply/voice-reply-index.ts";
import { buildSpokenText } from "../../services/voice-reply/spoken-text.ts";
import { spokenLanguageOf } from "../../services/voice-reply/spoken-language-memo.ts";
import { emitVoiceReplyReady, emitVoiceReplyStarted } from "../../services/voice-reply/voice-reply-bus.ts";
import {
  voiceReplyKeyForText, voiceReplyKeysOf, type VoiceReplyEntry, type VoiceReplyStreamLine,
} from "../../shared/voice-reply-events.ts";
import { followReplyStream, startReplyStream } from "../../services/voice-reply/voice-reply-stream.ts";
import { settleFeaturesDecidedInSettings } from "../../services/feature-intros.service.ts";
import { FEATURE_INTROS_CHANGED_EVENT } from "../../shared/feature-intros.ts";
import { holdRequestOpen } from "../helpers/hold-request-open.ts";

/** Text of one answer handed to speech: as much as a reply made by itself reads. */
const MAX_LISTEN_CHARS = 12_000;
/** The longest answer text taken at all; the key is the whole of it, never the part that is read. */
const MAX_ANSWER_BODY_CHARS = 400_000;

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The sentence "Listen" reads, per language; anything else hears the English one. */
const PREVIEW_TEXT: Record<string, string> = {
  vi: "Dạ, em đã xem xong rồi ạ. Anh cần em làm gì thêm thì cứ nói em nhé.",
  en: "Hi, I've finished checking everything. Just tell me if you need anything else.",
};

function statusView() {
  const model = ttsModelById(DEFAULT_TTS_MODEL_ID)!;
  return {
    ...getTtsStatus(),
    voices: model.voices,
    restrictions: OPENRAIL_M_RESTRICTIONS,
    ffmpeg: ffmpegAvailable(),
    settings: readVoiceReplySettings(),
  };
}

export function registerVoiceReplyRoutes(routes: Hono, broadcast: (event: unknown) => void = () => {}): void {
  routes.get("/tts/status", (c) => c.json(ok(statusView())));

  routes.post("/tts/install", async (c) => {
    const body = (await c.req.json().catch(() => ({}))) as { model?: unknown; acceptLicense?: unknown };
    const modelId = typeof body.model === "string" ? body.model : DEFAULT_TTS_MODEL_ID;
    try {
      startTtsInstall(modelId, body.acceptLicense === true);
      return c.json(ok(statusView()));
    } catch (e) {
      // 409 for both: a license not yet accepted, or an install already running / no library here.
      return c.json(err(message(e)), 409);
    }
  });

  routes.post("/tts/uninstall", (c) => {
    try {
      uninstallTts();
      return c.json(ok(statusView()));
    } catch (e) {
      return c.json(err(message(e)), 409);
    }
  });

  routes.get("/voice-reply-settings", (c) => c.json(ok(readVoiceReplySettings())));

  /** GET /api/speech/voice-replies?session=<id> — the session's voice replies by key, for the chat's players. */
  routes.get("/voice-replies", (c) => {
    const session = c.req.query("session") ?? "";
    if (!session) return c.json(err("session is required"), 400);
    return c.json(ok(readVoiceReplies(session)));
  });

  /**
   * POST /api/speech/voice-replies/speak { session, text, turnId? } → { entry, keys } for an answer
   * that already has its reply, else { streamId, keys } at once: Listen. The reply is then read piece
   * by piece and followed at `GET /voice-replies/stream/<streamId>`, so the first sentence plays while
   * the rest is still being made; it is stored under the answer's text key as before. The text is the
   * answer as the chat shows it, through the same spoken-text rules (vault scrub, Haiku) as a reply
   * made by itself.
   */
  routes.post("/voice-replies/speak", async (c) => {
    const body = (await c.req.json().catch(() => null)) as { session?: unknown; text?: unknown; turnId?: unknown } | null;
    const session = typeof body?.session === "string" ? body.session : "";
    const text = typeof body?.text === "string" ? body.text : "";
    if (!isVoiceReplySessionId(session)) return c.json(err("session is required"), 400);
    if (!text.trim()) return c.json(err("text is required"), 400);
    if (text.length > MAX_ANSWER_BODY_CHARS) return c.json(err("This answer is too long to read aloud"), 413);
    const turnId = typeof body?.turnId === "string" && /^[\w:.-]{1,200}$/.test(body.turnId) ? body.turnId : undefined;
    if (!getTtsStatus().installed) return c.json(err("Voice replies are not installed on this host"), 409);
    // Keyed by the whole answer, as the chat works its key out; only the part that is read is cut.
    const keys = voiceReplyKeysOf({ text, turnId });
    const have = readVoiceReplies(session);
    const existing = keys.map((k) => have[k]).find(Boolean);
    if (existing) return c.json(ok({ entry: existing, keys }));
    // Auto-listen may be reading this very answer, or another device pressed first: one stream.
    const { stream, isNew } = startReplyStream(session, voiceReplyKeyForText(text), async (onChunk) => {
      const settings = readVoiceReplySettings();
      const spoken = await buildSpokenText({ answer: text.slice(0, MAX_LISTEN_CHARS), sessionId: session, hintLang: spokenLanguageOf(session) });
      if (!spoken) return { failed: 422, message: "There is nothing in this answer the voice can read" };
      const audio = await synthesizeVoiceReply({
        text: spoken.text, lang: spoken.lang, sid: settings.sid, speed: settings.speed, steps: voiceReplySteps(settings), onChunk,
      });
      if (!audio) return { failed: 503, message: "The answer could not be read aloud (the machine is short of memory, or the speech process failed)" };
      const entry: VoiceReplyEntry = {
        path: audio.path, durationSec: Math.round(audio.durationSec * 10) / 10, lang: spoken.lang, sid: settings.sid, createdAt: new Date().toISOString(),
      };
      for (const key of keys) recordVoiceReply(session, key, entry);
      // Other devices showing this chat get the button's reply too; none of them plays it by itself.
      emitVoiceReplyReady({ ...entry, sessionId: session, keys, source: "ws", telegramReady: audio.mime === "audio/ogg", requested: true });
      return { entry, keys };
    });
    if (isNew) emitVoiceReplyStarted({ sessionId: session, streamId: stream.id, keys, requested: true });
    return c.json(ok({ streamId: stream.id, keys }));
  });

  /**
   * GET /api/speech/voice-replies/stream/<id> → `application/x-ndjson`: every piece read so far, then
   * each new one as it is read ({ pcm: base64 16-bit mono, sr }), then { done: entry, keys } or
   * { error, status }. A client that stops listening never stops the reading.
   */
  routes.get("/voice-replies/stream/:id", (c) => {
    // No idle cut at all: before the first piece it waits for Haiku and for any speech job queued
    // ahead (up to 90 s each), longer than any fixed limit would allow. A client that leaves ends it.
    holdRequestOpen(c, 0);
    const id = c.req.param("id");
    if (!/^[0-9a-f-]{36}$/.test(id)) return c.json(err("unknown stream"), 404);
    const encoder = new TextEncoder();
    let stop: () => void = () => {};
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        const send = (line: VoiceReplyStreamLine) => controller.enqueue(encoder.encode(`${JSON.stringify(line)}\n`));
        stop = followReplyStream(id, (e) => {
          try {
            if (e.type === "chunk") send({ pcm: Buffer.from(e.pcm).toString("base64"), sr: e.sampleRate });
            else {
              send(e.type === "done" ? { done: e.reply.entry, keys: e.reply.keys } : { error: e.message, status: e.status });
              controller.close();
            }
          } catch { /* the client went away */ }
        });
      },
      cancel() { stop(); },
    });
    return new Response(body, {
      headers: {
        "Content-Type": "application/x-ndjson; charset=utf-8",
        // Proxies (a Cloudflare tunnel, nginx) must pass each line on as it comes.
        "Cache-Control": "no-cache, no-transform",
        "X-Accel-Buffering": "no",
      },
    });
  });

  routes.put("/voice-reply-settings", async (c) => {
    const body = (await c.req.json().catch(() => null)) as VoiceReplyPatch | null;
    if (!body || typeof body !== "object") return c.json(err("expected a JSON object"), 400);
    const patch: VoiceReplyPatch = {};
    if (typeof body.enabled === "boolean") patch.enabled = body.enabled;
    if (body.when !== undefined) patch.when = body.when;
    if (body.sid !== undefined) patch.sid = body.sid;
    if (body.speed !== undefined) patch.speed = body.speed;
    if (body.quality !== undefined) patch.quality = body.quality;
    const next = updateVoiceReplySettings(patch);
    // The switch is also the feature question's answer, as a switch saved in Settings → Tools is.
    if (patch.enabled !== undefined && settleFeaturesDecidedInSettings()) broadcast({ type: FEATURE_INTROS_CHANGED_EVENT, change: "settings" });
    return c.json(ok(next));
  });

  /**
   * POST /api/speech/tts/preview { sid?, speed?, quality?, lang? } → audio/wav: the fixed sentence
   * in that voice, read on this host. Nothing the user wrote is read here.
   */
  routes.post("/tts/preview", async (c) => {
    holdRequestOpen(c, 120);
    const body = (await c.req.json().catch(() => ({}))) as Record<string, unknown>;
    const status = getTtsStatus();
    if (!status.installed) return c.json(err("Voice replies are not installed on this host"), 409);
    // One Listen at a time, behind no queue of others: each is a ~450 MB process for up to 90 s.
    if (ttsBusy()) return c.json(err("A voice is already being read on this host; try again in a moment"), 409);
    if (await memoryTooLow()) return c.json(err("The machine is out of memory; Listen can wait"), 503);
    const settings = normalizeVoiceReplyConfig({ ...readVoiceReplySettings(), ...body });
    const lang = typeof body.lang === "string" && isSpokenLanguage(body.lang) && PREVIEW_TEXT[body.lang] ? body.lang : "en";
    const model = ttsModelById(status.modelId)!;
    mkdirSync(ttsTmpDir(), { recursive: true });
    const out = resolve(ttsTmpDir(), `preview-${randomUUID().slice(0, 8)}.wav`);
    try {
      const res = await runTtsSynth({
        libDir: ttsLibDir(), modelDir: ttsModelDir(model.dir), text: PREVIEW_TEXT[lang]!, lang,
        sid: settings.sid, speed: settings.speed, steps: voiceReplySteps(settings), numThreads: 4, outPath: out,
      });
      if (!res.ok) return c.json(err(res.error), 500);
      const wav = readFileSync(out);
      return new Response(wav, { headers: { "Content-Type": "audio/wav", "Cache-Control": "no-store" } });
    } finally {
      rmSync(out, { force: true });
    }
  });
}
