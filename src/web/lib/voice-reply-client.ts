/**
 * The browser side of voice replies: Settings (engine status, Install with the license agreement,
 * Remove, the settings row, "Listen"), and the chat's list of answers that have a voice reply.
 */
import { api, getAuthToken } from "@/lib/api-client";
import type { VoiceReplyConfig, VoiceReplyPatch } from "../../shared/voice-reply-settings";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events";

export interface TtsVoiceView { sid: number; name: string; gender: "female" | "male" }

export interface TtsStatusView {
  supported: boolean;
  installed: boolean;
  modelId: string;
  downloadBytes: number;
  license: { id: string; name: string; url: string };
  licenseAccepted: { model: string; license: string; at: string } | null;
  job: { phase: string; receivedBytes: number; totalBytes: number; done: boolean; error: string | null } | null;
  missingTool: string | null;
  voices: TtsVoiceView[];
  restrictions: string[];
  /** Without ffmpeg a reply is a WAV: PPM plays it, Telegram gets no voice note. */
  ffmpeg: boolean;
  settings: VoiceReplyConfig;
}

export const fetchTtsStatus = () => api.get<TtsStatusView>("/api/speech/tts/status");
export const installTts = (acceptLicense: boolean) => api.post<TtsStatusView>("/api/speech/tts/install", { acceptLicense });
export const uninstallTts = () => api.post<TtsStatusView>("/api/speech/tts/uninstall", {});
export const putVoiceReplySettings = (patch: VoiceReplyPatch) => api.put<VoiceReplyConfig>("/api/speech/voice-reply-settings", patch);
export const fetchVoiceReplies = (sessionId: string) =>
  api.get<Record<string, VoiceReplyEntry>>(`/api/speech/voice-replies?session=${encodeURIComponent(sessionId)}`);
/** Listen: the answer's reply, made now unless it already exists. */
export const speakAnswer = (body: { session: string; text: string; turnId?: string }) =>
  api.post<{ entry: VoiceReplyEntry; keys: string[] }>("/api/speech/voice-replies/speak", body);

/**
 * Whether the speech engine is installed here, read once per page and again when Settings installs
 * or removes it (`VOICE_ENGINE_CHANGED_EVENT`): Listen is drawn only where it can work.
 */
export const VOICE_ENGINE_CHANGED_EVENT = "ppm:voice-engine-changed";
let engineInstalled: Promise<boolean> | null = null;
/** The last answer, so a button drawn later starts with it instead of popping in a frame late. */
let engineKnown: boolean | undefined;
export function voiceEngineInstalled(): Promise<boolean> {
  engineInstalled ??= fetchTtsStatus()
    .then((s) => (engineKnown = s.installed === true))
    .catch(() => { engineInstalled = null; return false; });
  return engineInstalled;
}
export const voiceEngineInstalledNow = (): boolean | undefined => engineKnown;
/** Settings installed or removed the engine: every Listen button asks again. */
export function voiceEngineChanged(): void {
  engineInstalled = null;
  engineKnown = undefined;
  if (typeof window !== "undefined") window.dispatchEvent(new Event(VOICE_ENGINE_CHANGED_EVENT));
}

/** "Listen": the fixed sentence read in this voice, as a blob URL the caller revokes. */
export async function previewVoice(opts: { sid: number; speed: number; quality: string; lang: string }): Promise<string> {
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
 * Sessions this tab sent a voice message in, and when: with Auto-listen on, the voice reply to it
 * plays by itself here (the tab the user just spoke into), and nowhere else.
 */
const sentVoiceAt = new Map<string, number>();
const AUTOPLAY_WINDOW_MS = 10 * 60_000;

export function noteVoiceMessageSent(sessionId: string, now = Date.now()): void {
  sentVoiceAt.set(sessionId, now);
}

/** True once for a session this tab spoke into recently; the next reply has to be pressed. */
export function takeAutoplay(sessionId: string, now = Date.now()): boolean {
  const at = sentVoiceAt.get(sessionId);
  if (at === undefined) return false;
  sentVoiceAt.delete(sessionId);
  return now - at <= AUTOPLAY_WINDOW_MS;
}
