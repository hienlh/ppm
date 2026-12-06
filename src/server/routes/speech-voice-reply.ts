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
import { emitVoiceReplyReady } from "../../services/voice-reply/voice-reply-bus.ts";
import { voiceReplyKeysOf, type VoiceReplyEntry } from "../../shared/voice-reply-events.ts";

/** Text Listen reads from one answer: as much as a reply made by itself keeps. */
const MAX_LISTEN_CHARS = 12_000;
import { settleFeaturesDecidedInSettings } from "../../services/feature-intros.service.ts";
import { FEATURE_INTROS_CHANGED_EVENT } from "../../shared/feature-intros.ts";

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
   * POST /api/speech/voice-replies/speak { session, text, turnId? } → { entry, keys }: Listen beside
   * Copy. Reads that answer aloud now (or hands back the reply it already has) and stores it under
   * the answer's text key, so the button finds it again after a reload. The text is the answer as
   * the chat shows it; it goes through the same spoken-text rules (vault scrub, Haiku) as a reply
   * made by itself.
   */
  routes.post("/voice-replies/speak", async (c) => {
    const body = (await c.req.json().catch(() => null)) as { session?: unknown; text?: unknown; turnId?: unknown } | null;
    const session = typeof body?.session === "string" ? body.session : "";
    const text = typeof body?.text === "string" ? body.text.slice(0, MAX_LISTEN_CHARS) : "";
    if (!isVoiceReplySessionId(session)) return c.json(err("session is required"), 400);
    if (!text.trim()) return c.json(err("text is required"), 400);
    const turnId = typeof body?.turnId === "string" && /^[\w:.-]{1,200}$/.test(body.turnId) ? body.turnId : undefined;
    if (!getTtsStatus().installed) return c.json(err("Voice replies are not installed on this host"), 409);
    const keys = voiceReplyKeysOf({ text, turnId });
    const have = readVoiceReplies(session);
    const existing = keys.map((k) => have[k]).find(Boolean);
    if (existing) return c.json(ok({ entry: existing, keys }));
    const settings = readVoiceReplySettings();
    const spoken = await buildSpokenText({ answer: text, sessionId: session, hintLang: spokenLanguageOf(session) });
    if (!spoken) return c.json(err("There is nothing in this answer the voice can read"), 422);
    const audio = await synthesizeVoiceReply({ text: spoken.text, lang: spoken.lang, sid: settings.sid, speed: settings.speed, steps: voiceReplySteps(settings) });
    if (!audio) return c.json(err("The answer could not be read aloud (the machine is short of memory, or the speech process failed)"), 503);
    const entry: VoiceReplyEntry = {
      path: audio.path, durationSec: Math.round(audio.durationSec * 10) / 10, lang: spoken.lang, sid: settings.sid, createdAt: new Date().toISOString(),
    };
    for (const key of keys) recordVoiceReply(session, key, entry);
    // Other devices showing this chat get the button's reply too; none of them plays it by itself.
    emitVoiceReplyReady({ ...entry, sessionId: session, keys, source: "ws", telegramReady: audio.mime === "audio/ogg", requested: true });
    return c.json(ok({ entry, keys }));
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
