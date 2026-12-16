/**
 * Voice replies: after a user's voice message (or every message, with "always"), the AI's answer
 * also arrives as a short spoken summary, read on this host. The config row `voice_reply`.
 * Shared by server and browser, so nothing here may import from `src/services` or `src/web`.
 */

/** Read the answer aloud after a voice message only, or after every message the user sends. */
export type VoiceReplyWhen = "voice" | "always";
/**
 * Who reads an answer aloud: the browser's (or phone's) own voice, the default, or the PPM voice
 * installed on this computer (sherpa-onnx). Telegram voice notes always need the PPM voice.
 * ppm-rs only: TS has the PPM voice alone (`docs/ts-sync.md` → Deliberate differences).
 */
export type VoiceReplyEngine = "browser" | "host";
/** `high` = 8 flow-matching steps (the default, ~7 s per 30 s of speech), `fast` = 5 (~3.6 s). */
export type VoiceReplyQuality = "high" | "fast";

export interface VoiceReplyConfig {
  /** The feature intro's answer (or the Settings switch); undefined = not chosen = off. */
  enabled?: boolean;
  when: VoiceReplyWhen;
  engine: VoiceReplyEngine;
  /**
   * ppm-rs (ppm/177): the installed model replies read with; absent = Supertonic 3. The server
   * leaves it out of the row while it is Supertonic, so TS reads the same row unchanged.
   */
  model?: string;
  /** A preset voice of `model`; 0 is Supertonic's F1, the default chosen for the Assistant. */
  sid: number;
  /** 0.8–1.3; larger is faster. */
  speed: number;
  quality: VoiceReplyQuality;
}

export const VOICE_REPLY_SPEED_MIN = 0.8;
export const VOICE_REPLY_SPEED_MAX = 1.3;
export const VOICE_REPLY_STEPS: Readonly<Record<VoiceReplyQuality, number>> = { high: 8, fast: 5 };

export const DEFAULT_VOICE_REPLY_CONFIG: Readonly<VoiceReplyConfig> = { when: "voice", engine: "browser", sid: 0, speed: 1, quality: "high" };

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** The stored row in a shape every reader can trust; anything missing or out of range takes its default. */
export function normalizeVoiceReplyConfig(raw: unknown, voices = 10): VoiceReplyConfig {
  const v = isObj(raw) ? raw : {};
  const sid = typeof v.sid === "number" && Number.isInteger(v.sid) && v.sid >= 0 && v.sid < voices ? v.sid : DEFAULT_VOICE_REPLY_CONFIG.sid;
  const speed = typeof v.speed === "number" && Number.isFinite(v.speed)
    ? Math.round(Math.min(VOICE_REPLY_SPEED_MAX, Math.max(VOICE_REPLY_SPEED_MIN, v.speed)) * 100) / 100
    : DEFAULT_VOICE_REPLY_CONFIG.speed;
  const config: VoiceReplyConfig = {
    when: v.when === "always" ? "always" : "voice",
    engine: v.engine === "host" ? "host" : "browser",
    sid,
    speed,
    quality: v.quality === "fast" ? "fast" : "high",
  };
  if (typeof v.enabled === "boolean") config.enabled = v.enabled;
  // The server checks the id against its catalog (and `sid` against that model's voices).
  if (typeof v.model === "string" && v.model !== "supertonic-3") config.model = v.model;
  return config;
}

/** What `PUT /api/speech/voice-reply-settings` takes: any subset of the fields. */
export type VoiceReplyPatch = Partial<VoiceReplyConfig>;

/** The 31 language codes Supertonic 3 reads (sherpa-onnx's `--lang` list); it has no Chinese. */
export const SUPERTONIC_LANGS: readonly string[] = [
  "en", "ko", "ja", "ar", "bg", "cs", "da", "de", "el", "es", "et", "fi", "fr", "hi", "hr", "hu", "id", "it", "lt", "lv",
  "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "tr", "uk", "vi",
];

export function isSpokenLanguage(lang: string | null | undefined): lang is string {
  return !!lang && SUPERTONIC_LANGS.includes(lang);
}

/**
 * The small note on a Telegram voice reply (HTML): the model's license asks that machine-made
 * speech be marked as such. In the reply's own language where PPM has the words for it.
 */
export function voiceReplyCaption(lang: string): string {
  return lang === "vi" ? "🔊 <i>Giọng đọc AI</i>" : "🔊 <i>AI voice</i>";
}
