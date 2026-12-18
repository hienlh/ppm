/**
 * The browser's calls to `/api/speech/voice-*`: the voice-message settings, one recording's
 * transcript, and learning from a corrected transcript.
 */
import { api, getAuthToken } from "@/lib/api-client";
import {
  DEFAULT_TRANSCRIPT_FIX, VOICE_SURFACES, type BlockedWord, type LearnedWord, type LearningPair, type VoiceSurface, type VoiceTranscriptFix,
} from "../../shared/voice-message";

/** One word of Whisper's prompt and where it came from: typed by the user, learned, or picked up. */
export interface PromptWord { word: string; source: "typed" | "learned" | "picked" }

export interface VoiceSettingsView {
  enabled: boolean;
  reviewBeforeSend: boolean;
  /** Per surface: tidy with Claude Haiku, or send Whisper's text with hints. */
  transcriptFix: Record<VoiceSurface, VoiceTranscriptFix>;
  /** Self-learning as chosen (the feature intro or this pane); its parts below. */
  selfLearning: boolean;
  learnAutoVocabulary: boolean;
  learnFromCleanup: boolean;
  /** Learn a word once the chat's AI read it the same way in three voice messages. */
  learnFromChat: boolean;
  weeklySummary: boolean;
  /** The clean-up also fixes misheard Vietnamese words. */
  vietnameseFixes: boolean;
  /** What Whisper listens for: "auto" or a two-letter code; null when none is chosen (the browser's language). */
  language: string | null;
  words: string[];
  projectWords: string[];
  projectLearned: LearnedWord[];
  /** Learned words the user undid for the project: not learned again until restored. */
  projectBlocked: BlockedWord[];
  /** Pairs still being counted for the project, newest first. */
  projectLearning: LearningPair[];
  /** What Whisper's prompt holds for the project, in order. */
  whisperPrompt: PromptWord[];
  whisperPromptMaxChars: number;
  whisperReady: boolean;
}

export interface VoiceSettingsPatch {
  enabled?: boolean;
  reviewBeforeSend?: boolean;
  transcriptFix?: Partial<Record<VoiceSurface, VoiceTranscriptFix>>;
  selfLearning?: boolean;
  learnAutoVocabulary?: boolean;
  learnFromCleanup?: boolean;
  learnFromChat?: boolean;
  weeklySummary?: boolean;
  vietnameseFixes?: boolean;
  /** null clears the choice. */
  language?: string | null;
  words?: string[];
  project?: string;
  projectWords?: string[];
  removeLearned?: string[];
  restoreBlocked?: string[];
  /** Stop learning these pairs, by their meant word; they join the undone list. */
  skipLearning?: string[];
}

export interface VoiceTranscript {
  raw: string;
  text: string;
  cleaned: boolean;
  cleanupError?: string;
  transcribeMs: number;
  cleanupMs: number;
  reviewBeforeSend: boolean;
  /** The chat box sends Whisper's text with hints instead of a clean-up: by choice, not a failure. */
  cleanupSkipped: boolean;
  /** The server's step timings, when it sends them. */
  convertMs?: number;
  receiveMs?: number;
  serverMs?: number;
}

/** A failed transcript request; `code` is the server's (`whisper_missing` when Whisper is not installed). */
export class VoiceMessageError extends Error {
  constructor(message: string, readonly status: number, readonly code?: string) {
    super(message);
    this.name = "VoiceMessageError";
  }
}

/** Fired in this window after Settings changed the voice settings, so open composers re-read them. */
export const VOICE_SETTINGS_CHANGED_EVENT = "ppm:voice-settings-changed";

const strings = (value: unknown): string[] => (Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : []);

function parseTranscriptFix(raw: unknown): Record<VoiceSurface, VoiceTranscriptFix> {
  const v = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const out = { ...DEFAULT_TRANSCRIPT_FIX };
  for (const surface of VOICE_SURFACES) if (v[surface] === "haiku" || v[surface] === "hints") out[surface] = v[surface] as VoiceTranscriptFix;
  return out;
}

/** What the server answered, with anything missing read as off or empty. */
export function parseVoiceSettings(raw: unknown): VoiceSettingsView {
  const v = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const learned = Array.isArray(v.projectLearned)
    ? v.projectLearned.filter((l): l is LearnedWord =>
        !!l && typeof l === "object" && typeof (l as LearnedWord).word === "string" && typeof (l as LearnedWord).from === "string")
    : [];
  const blocked = Array.isArray(v.projectBlocked)
    ? v.projectBlocked.filter((b): b is BlockedWord =>
        !!b && typeof b === "object" && typeof (b as BlockedWord).word === "string" && typeof (b as BlockedWord).at === "string")
    : [];
  const learning = Array.isArray(v.projectLearning)
    ? v.projectLearning.filter((c): c is LearningPair =>
        !!c && typeof c === "object" && typeof (c as LearningPair).to === "string" && typeof (c as LearningPair).from === "string"
        && typeof (c as LearningPair).hits === "number" && typeof (c as LearningPair).at === "string")
    : [];
  const prompt = Array.isArray(v.whisperPrompt)
    ? v.whisperPrompt.filter((p): p is PromptWord =>
        !!p && typeof p === "object" && typeof (p as PromptWord).word === "string"
        && ["typed", "learned", "picked"].includes((p as PromptWord).source))
    : [];
  return {
    enabled: v.enabled === true,
    reviewBeforeSend: v.reviewBeforeSend !== false,
    transcriptFix: parseTranscriptFix(v.transcriptFix),
    selfLearning: v.selfLearning === true,
    learnAutoVocabulary: v.learnAutoVocabulary !== false,
    learnFromCleanup: v.learnFromCleanup !== false,
    learnFromChat: v.learnFromChat !== false,
    weeklySummary: v.weeklySummary !== false,
    vietnameseFixes: v.vietnameseFixes !== false,
    // null: none chosen. The chat mic then uses the browser's language, and a voice message lets Whisper detect it.
    language: typeof v.language === "string" && /^(auto|[a-z]{2})$/.test(v.language) ? v.language : null,
    words: strings(v.words),
    projectWords: strings(v.projectWords),
    projectLearned: learned,
    projectBlocked: blocked,
    projectLearning: learning,
    whisperPrompt: prompt,
    whisperPromptMaxChars: typeof v.whisperPromptMaxChars === "number" ? v.whisperPromptMaxChars : 600,
    whisperReady: v.whisperReady === true,
  };
}

const settingsPath = (project?: string) =>
  `/api/speech/voice-settings${project ? `?project=${encodeURIComponent(project)}` : ""}`;

export async function fetchVoiceSettings(project?: string): Promise<VoiceSettingsView> {
  return parseVoiceSettings(await api.get<unknown>(settingsPath(project)));
}

export async function putVoiceSettings(patch: VoiceSettingsPatch): Promise<VoiceSettingsView> {
  const next = parseVoiceSettings(await api.put<unknown>("/api/speech/voice-settings", patch));
  window.dispatchEvent(new CustomEvent(VOICE_SETTINGS_CHANGED_EVENT));
  return next;
}

/** Transcribe and tidy one recording on the host. Multipart, so it does not go through `api`. */
export async function postVoiceMessage(input: {
  wav: Uint8Array;
  project: string;
  sessionId?: string;
  providerId?: string;
  typed?: string;
  lang?: string;
  signal?: AbortSignal;
}): Promise<VoiceTranscript> {
  const form = new FormData();
  form.append("audio", new Blob([input.wav as BlobPart], { type: "audio/wav" }), "voice.wav");
  form.append("project", input.project);
  if (input.sessionId) form.append("sessionId", input.sessionId);
  if (input.providerId) form.append("providerId", input.providerId);
  if (input.typed) form.append("typed", input.typed);
  // Left out, the server listens in the language Settings → Voice names ("auto" on a new install).
  if (input.lang) form.append("lang", input.lang);
  const token = getAuthToken();
  const res = await fetch("/api/speech/voice-message", {
    method: "POST",
    headers: token ? { Authorization: `Bearer ${token}` } : {},
    body: form,
    signal: input.signal,
  });
  const json = (await res.json().catch(() => null)) as
    | { ok?: boolean; data?: Partial<VoiceTranscript>; error?: string; code?: string }
    | null;
  if (!res.ok || !json?.ok || !json.data) {
    throw new VoiceMessageError(json?.error ?? `HTTP ${res.status}`, res.status, json?.code);
  }
  const d = json.data;
  return {
    raw: typeof d.raw === "string" ? d.raw : "",
    text: typeof d.text === "string" ? d.text : "",
    cleaned: d.cleaned === true,
    cleanupError: typeof d.cleanupError === "string" ? d.cleanupError : undefined,
    transcribeMs: Number(d.transcribeMs) || 0,
    cleanupMs: Number(d.cleanupMs) || 0,
    reviewBeforeSend: d.reviewBeforeSend !== false,
    cleanupSkipped: d.cleanupSkipped === true,
    ...(Number.isFinite(Number(d.convertMs)) && d.convertMs !== undefined && { convertMs: Number(d.convertMs) }),
    ...(Number.isFinite(Number(d.receiveMs)) && d.receiveMs !== undefined && { receiveMs: Number(d.receiveMs) }),
    ...(Number.isFinite(Number(d.serverMs)) && d.serverMs !== undefined && { serverMs: Number(d.serverMs) }),
  };
}

/** The corrections PPM learned from an edited transcript; only the newly added ones. */
export async function postVoiceLearn(input: { project: string; before: string; after: string }): Promise<LearnedWord[]> {
  const res = await api.post<{ learned?: unknown }>("/api/speech/voice-learn", input);
  return parseVoiceSettings({ projectLearned: res?.learned }).projectLearned;
}
