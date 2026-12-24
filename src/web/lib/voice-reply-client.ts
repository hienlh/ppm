/**
 * The browser side of voice replies: Settings (engine status, Install with the license agreement,
 * Remove, the settings row, "Listen"), and the chat's list of answers that have a voice reply.
 */
import { api, getAuthToken } from "@/lib/api-client";
import { browserSpeechSupported } from "@/lib/browser-voice";
import type { VoiceReplyConfig, VoiceReplyPatch } from "../../shared/voice-reply-settings";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events";

export interface TtsVoiceView { sid: number; name: string; gender: "female" | "male" }

/** One speech model the host can install (ppm/177): Supertonic 3, VieNeu-TTS v3 Turbo fp32 and int8, KorvaTTS. */
export interface TtsModelView {
  id: string;
  name: string;
  /** Which code reads it: speed and quality apply to the Supertonic engine's models (Supertonic 3, KorvaTTS) only. */
  engine: "supertonic" | "vieneu";
  langs: string[];
  voices: TtsVoiceView[];
  defaultVoice: number;
  sampleRate: number;
  license: {
    id: string; name: string; url: string;
    /** How the license is agreed to: OpenRAIL-M lists its use restrictions, Apache/MIT their NOTICE and caveats. */
    kind: "openRail" | "apache2" | "mit";
    notice: string;
    caveats: string[];
    restrictions: string[];
  };
  installed: boolean;
  downloadBytes: number;
  /** What the model asks of the computer, one line. */
  cpuNote: string;
  /** False for a model this CPU cannot run (VieNeu int8 without VNNI): Install is refused, and it never reads. */
  int8Supported: boolean;
}

export interface TtsStatusView {
  supported: boolean;
  installed: boolean;
  modelId: string;
  downloadBytes: number;
  license: { id: string; name: string; url: string };
  licenseAccepted: { model: string; license: string; at: string } | null;
  job: { modelId: string; phase: string; receivedBytes: number; totalBytes: number; done: boolean; error: string | null } | null;
  missingTool: string | null;
  voices: TtsVoiceView[];
  restrictions: string[];
  /** Without ffmpeg a reply is a WAV: PPM plays it, Telegram gets no voice note. */
  ffmpeg: boolean;
  settings: VoiceReplyConfig;
  /** Every model, installed or not. Absent from a server before ppm/177. */
  models?: TtsModelView[];
  /** The model and voice replies read with before any language is known; null when none can. */
  reads?: { model: string; sid: number } | null;
}

export const fetchTtsStatus = () => api.get<TtsStatusView>("/api/speech/tts/status");
export const installTts = (model: string, acceptLicense: boolean) => api.post<TtsStatusView>("/api/speech/tts/install", { model, acceptLicense });
/** Removes one model and whatever only it uses (the last one takes the whole engine with it). */
export const uninstallTts = (model: string) => api.post<TtsStatusView>("/api/speech/tts/uninstall", { model });
export const putVoiceReplySettings = (patch: VoiceReplyPatch) => api.put<VoiceReplyConfig>("/api/speech/voice-reply-settings", patch);
export const fetchVoiceReplies = (sessionId: string) =>
  api.get<Record<string, VoiceReplyEntry>>(`/api/speech/voice-replies?session=${encodeURIComponent(sessionId)}`);
/**
 * Listen: the answer's reply if it already exists, else the stream it is now being read into
 * (followed at `/api/speech/voice-replies/stream/<streamId>`, piece by piece).
 */
export const speakAnswer = (body: { session: string; text: string; turnId?: string }) =>
  api.post<{ entry: VoiceReplyEntry; keys: string[] } | { streamId: string; keys: string[] }>("/api/speech/voice-replies/speak", body);

/**
 * Whether the speech engine is installed here, read once per page and again when Settings installs
 * or removes it (`VOICE_ENGINE_CHANGED_EVENT`): Listen is drawn only where it can work.
 */
export const VOICE_ENGINE_CHANGED_EVENT = "ppm:voice-engine-changed";
let engineInstalled: Promise<boolean> | null = null;
/** The last answer, so a button drawn later starts with it instead of popping in a frame late. */
let engineKnown: boolean | undefined;
let autoListenKnown = false;
/** The `voice_reply` row as last read: who reads aloud, how fast, after which messages. */
let settingsKnown: VoiceReplyConfig | undefined;
export function voiceEngineInstalled(): Promise<boolean> {
  engineInstalled ??= fetchTtsStatus()
    .then((s) => {
      autoListenKnown = s.settings?.enabled === true;
      settingsKnown = s.settings;
      return (engineKnown = s.installed === true);
    })
    .catch(() => { engineInstalled = null; return false; });
  return engineInstalled;
}
export const voiceEngineInstalledNow = (): boolean | undefined => engineKnown;
export const voiceReplySettingsNow = (): VoiceReplyConfig | undefined => settingsKnown;

/**
 * How Listen reads an answer on this page: the PPM voice when it is the one chosen and installed,
 * else the browser's own voice, else the PPM voice if that is all there is (a browser with no
 * `speechSynthesis`), else nothing (no button).
 */
export type ListenMode = "host" | "browser" | null;
export function listenMode(installed = engineKnown === true, settings = settingsKnown, browser = browserSpeechSupported()): ListenMode {
  if (settings?.engine === "host" && installed) return "host";
  if (browser) return "browser";
  return installed ? "host" : null;
}
/**
 * Whether a tap (Send, the mic) should unlock audio for the reply Auto-listen will play: only with
 * the engine installed and Auto-listen on. Playing even a silent clip pauses other audio on a phone
 * (music in another app), which nobody should hear on every message for nothing.
 */
export const autoListenReady = (): boolean => autoListenKnown && listenMode() !== null;
/** A reply Auto-listen made arrived: it is on, however it was switched on (the Assistant can do it). */
export function noteAutoListenOn(): void {
  engineKnown = true;
  autoListenKnown = true;
}
/** Settings saved the row: the page reads aloud the new way at once. */
export function noteVoiceReplySettings(settings: VoiceReplyConfig): void {
  settingsKnown = settings;
  autoListenKnown = settings.enabled === true;
}
/** Settings installed or removed the engine, or switched Auto-listen: every reader asks again. */
export function voiceEngineChanged(): void {
  engineInstalled = null;
  engineKnown = undefined;
  autoListenKnown = false;
  settingsKnown = undefined;
  if (typeof window !== "undefined") window.dispatchEvent(new Event(VOICE_ENGINE_CHANGED_EVENT));
}

/** "Listen": the fixed sentence read in this voice, as a blob URL the caller revokes. */
export async function previewVoice(opts: { model?: string; sid: number; speed: number; quality: string; lang: string }): Promise<string> {
  const token = getAuthToken();
  const res = await fetch("/api/speech/tts/preview", {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(token ? { Authorization: `Bearer ${token}` } : {}) },
    body: JSON.stringify(opts),
  });
  if (!res.ok) {
    const body = await res.json().catch(() => null) as { error?: string } | null;
    throw new Error(body?.error ?? `HTTP ${res.status}`);
  }
  return URL.createObjectURL(await res.blob());
}

/**
 * Sessions this tab sent a message in, and when: with Auto-listen on, the reply it makes for that
 * message plays by itself here (the tab the user just wrote or spoke into), and nowhere else. Any
 * message counts, typed too: the server decides which ones get a reply ("after a voice message" or
 * "after every message"), and a typed one under "after every message" used to be made and never played.
 */
const sentVoiceAt = new Map<string, { at: number; voice: boolean }>();
const AUTOPLAY_WINDOW_MS = 10 * 60_000;
/** When the mic last dictated into the box: a message typed that way counts as spoken. */
let dictatedAt = 0;
const DICTATION_WINDOW_MS = 10 * 60_000;

/** The mic dictated text into the box (browser or Whisper dictation, not a voice message). */
export function noteDictated(now = Date.now()): void {
  dictatedAt = now;
}

/**
 * `voice`: the message was a voice message, or was dictated with the mic. Only the browser voice
 * uses it (the host decides from the recording); the dictation mark is spent by this send.
 */
export function noteMessageSent(sessionId: string, opts: { voice?: boolean } = {}, now = Date.now()): void {
  const dictated = now - dictatedAt <= DICTATION_WINDOW_MS;
  dictatedAt = 0;
  sentVoiceAt.set(sessionId, { at: now, voice: opts.voice === true || dictated });
}

/** True once for a session this tab sent into recently; the next reply has to be pressed. */
export function takeAutoplay(sessionId: string, now = Date.now()): boolean {
  return takeAutoplaySend(sessionId, now) !== null;
}

/** The send `takeAutoplay` answers for, spent: whether it was spoken. */
export function takeAutoplaySend(sessionId: string, now = Date.now()): { voice: boolean } | null {
  const sent = sentVoiceAt.get(sessionId);
  if (sent === undefined) return null;
  sentVoiceAt.delete(sessionId);
  return now - sent.at <= AUTOPLAY_WINDOW_MS ? { voice: sent.voice } : null;
}

/**
 * Auto-listen with the browser's voice, decided as a turn ends in this tab: the turn this tab
 * opened, ended `done` and not stopped, after a spoken message (or any, with "after every
 * message"), while the tab is in front. False when the browser voice is not the way to read it
 * (the PPM voice then makes the reply on the host and `voice-reply:started` plays it).
 */
export function browserAutoListenDue(sessionId: string, now = Date.now()): boolean {
  const s = settingsKnown;
  if (!s || s.enabled !== true || listenMode() !== "browser") return false;
  const sent = takeAutoplaySend(sessionId, now);
  if (!sent) return false;
  if (s.when !== "always" && !sent.voice) return false;
  return typeof document === "undefined" || document.visibilityState === "visible";
}
