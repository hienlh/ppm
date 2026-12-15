/**
 * Reading an answer aloud with the browser's (or the phone's) own voice: the Web Speech API's
 * `speechSynthesis`, nothing to install. The default way to Listen in ppm-rs (`voice_reply.engine`);
 * the PPM voice on the host is the other (`voice-reply-store.ts` plays both).
 *
 * - Which voice: the best one the device has for the answer's language (Vietnamese when it has
 *   Vietnamese letters, else English), unless this device picked one in Settings. "Natural",
 *   "Neural", "Online", "Enhanced" and "Premium" voices sound far better than the old system ones.
 * - Sentence by sentence, one utterance each: Chrome cuts a single long utterance off after about
 *   15 s, and `pause()` does nothing on Android, so pausing cancels and resuming re-reads from the
 *   sentence it was on.
 * - Unlocked inside a tap (`primeBrowserSpeech`): iOS Safari speaks only after a tap has spoken
 *   once, and an Auto-listen answer arrives long after the tap that sent the message.
 */
import { looksVietnamese, stripForSpeech } from "../../shared/spoken-text-strip";

export type SpeechLang = "vi" | "en";

/** As much of an answer as is read: the PPM voice takes the same. */
export const MAX_READ_CHARS = 12_000;
/** Longest piece spoken as one utterance. */
const MAX_SENTENCE_CHARS = 220;

/** The parts of `SpeechSynthesisVoice` a choice is made on (tests pass plain objects). */
export interface VoiceLike {
  name: string;
  lang: string;
  voiceURI: string;
  localService?: boolean;
  default?: boolean;
}

export function browserSpeechSupported(): boolean {
  return typeof window !== "undefined" && "speechSynthesis" in window && typeof window.SpeechSynthesisUtterance === "function";
}

export const answerLanguage = (text: string): SpeechLang => (looksVietnamese(text) ? "vi" : "en");

/** The language tag an utterance gets when the device has no voice for it (the OS may still have one). */
export const speechLangTag = (lang: SpeechLang): string => (lang === "vi" ? "vi-VN" : "en-US");

const normLang = (tag: string) => tag.toLowerCase().replace(/_/g, "-");
export const voiceSpeaks = (v: VoiceLike, lang: SpeechLang): boolean => {
  const l = normLang(v.lang);
  return l === lang || l.startsWith(`${lang}-`);
};

/**
 * How good a voice is for `lang`, or null when it does not speak it. Better-sounding voices first,
 * then the page's own region (en-GB for an en-GB browser), then the device's default.
 */
export function voiceScore(v: VoiceLike, lang: SpeechLang, pageLocale = ""): number | null {
  if (!voiceSpeaks(v, lang)) return null;
  let score = 0;
  if (/natural|neural|online|premium|enhanced|wavenet|siri/i.test(v.name)) score += 20;
  if (/google|microsoft/i.test(v.name)) score += 6;
  if (/espeak|compact|eloquence|novelty/i.test(v.name)) score -= 15;
  const page = normLang(pageLocale);
  if (page && normLang(v.lang) === page) score += 5;
  else if (normLang(v.lang) === normLang(speechLangTag(lang))) score += 3;
  if (v.default) score += 2;
  return score;
}

/** The voice to read `lang` in: this device's pick when it still has it, else the best scored. */
export function pickVoice<V extends VoiceLike>(voices: readonly V[], lang: SpeechLang, pageLocale = "", pickedURI?: string | null): V | null {
  if (pickedURI) {
    const picked = voices.find((v) => v.voiceURI === pickedURI && voiceSpeaks(v, lang));
    if (picked) return picked;
  }
  let best: V | null = null;
  let bestScore = -Infinity;
  for (const v of voices) {
    const s = voiceScore(v, lang, pageLocale);
    if (s !== null && s > bestScore) { best = v; bestScore = s; }
  }
  return best;
}

/** Every voice of `lang`, best first: the choices Settings offers. */
export function voicesFor<V extends VoiceLike>(voices: readonly V[], lang: SpeechLang, pageLocale = ""): V[] {
  return voices
    .map((v) => ({ v, s: voiceScore(v, lang, pageLocale) }))
    .filter((x): x is { v: V; s: number } => x.s !== null)
    .sort((a, b) => b.s - a.s || a.v.name.localeCompare(b.v.name))
    .map((x) => x.v);
}

/** One piece longer than `max`, cut at a comma or a space. */
function cutLong(piece: string, max: number): string[] {
  const out: string[] = [];
  let rest = piece;
  while (rest.length > max) {
    const window = rest.slice(0, max);
    let at = Math.max(window.lastIndexOf(", "), window.lastIndexOf("; "), window.lastIndexOf(": "));
    if (at < max * 0.4) at = window.lastIndexOf(" ");
    if (at <= 0) at = max - 1;
    out.push(rest.slice(0, at + 1).trim());
    rest = rest.slice(at + 1).trim();
  }
  if (rest) out.push(rest);
  return out;
}

/** What an answer reads as, in utterances: the stripped answer (no code, tables, paths) cut at sentence ends. */
export function spokenSentences(answer: string, max = MAX_SENTENCE_CHARS): string[] {
  const text = stripForSpeech(answer.slice(0, MAX_READ_CHARS));
  const out: string[] = [];
  for (const line of text.split(/\n+/)) {
    for (const sentence of line.split(/(?<=[.!?…。])\s+/)) {
      const s = sentence.trim();
      if (s && /[\p{L}\p{N}]/u.test(s)) out.push(...cutLong(s, max));
    }
  }
  return out;
}

/** The device's voices; the list may arrive a moment after the page loads (`voiceschanged`). */
export function loadVoices(timeoutMs = 1500): Promise<SpeechSynthesisVoice[]> {
  if (!browserSpeechSupported()) return Promise.resolve([]);
  const synth = window.speechSynthesis;
  const now = synth.getVoices();
  if (now.length) return Promise.resolve(now);
  return new Promise((resolve) => {
    const done = () => { synth.removeEventListener?.("voiceschanged", done); clearTimeout(timer); resolve(synth.getVoices()); };
    const timer = setTimeout(done, timeoutMs);
    synth.addEventListener?.("voiceschanged", done);
  });
}

const PICK_KEY = (lang: SpeechLang) => `ppm:browser-voice:${lang}`;
/** This device's chosen voice for `lang` (its `voiceURI`), or null for "the best one". */
export function pickedVoiceURI(lang: SpeechLang): string | null {
  try { return localStorage.getItem(PICK_KEY(lang)); } catch { return null; }
}
export function setPickedVoiceURI(lang: SpeechLang, uri: string | null): void {
  try { if (uri) localStorage.setItem(PICK_KEY(lang), uri); else localStorage.removeItem(PICK_KEY(lang)); } catch { /* private mode */ }
}

/**
 * Called inside a tap: speaks nothing, silently, so iOS lets a later utterance (an Auto-listen
 * answer) speak. Never while something is being read.
 */
export function primeBrowserSpeech(): void {
  if (!browserSpeechSupported()) return;
  const synth = window.speechSynthesis;
  if (synth.speaking || synth.pending) return;
  const u = new window.SpeechSynthesisUtterance(" ");
  u.volume = 0;
  synth.speak(u);
}

export interface SpeechHandle {
  stop(): void;
  pause(): void;
  resume(): void;
}

export interface SpeakOptions {
  voice: SpeechSynthesisVoice | null;
  lang: SpeechLang;
  rate: number;
  onDone: () => void;
  /** An utterance the browser refused (no voice at all, blocked); reading goes on with the next. */
  onError?: (error: string) => void;
}

/**
 * Reads `sentences` one utterance at a time. The utterance being read is kept referenced: Chrome
 * collects an unreferenced one mid-sentence and then never fires its `end`.
 */
export function speakSentences(sentences: readonly string[], opts: SpeakOptions, synth: SpeechSynthesis = window.speechSynthesis): SpeechHandle {
  let at = 0;
  let current: SpeechSynthesisUtterance | null = null;
  let paused = false;
  let stopped = false;
  const finish = () => { if (!stopped) { stopped = true; current = null; opts.onDone(); } };
  const next = () => {
    if (stopped || paused) return;
    if (at >= sentences.length) { finish(); return; }
    const u = new SpeechSynthesisUtterance(sentences[at]!);
    if (opts.voice) u.voice = opts.voice;
    u.lang = opts.voice?.lang ?? speechLangTag(opts.lang);
    u.rate = opts.rate;
    u.onend = () => { if (current !== u) return; at++; next(); };
    u.onerror = (e) => {
      if (current !== u) return;
      // A cancel of our own (pause, stop, another Listen) is not an error.
      if (e.error === "interrupted" || e.error === "canceled") return;
      opts.onError?.(e.error);
      if (e.error === "not-allowed") { finish(); return; }
      at++;
      next();
    };
    current = u;
    if (synth.paused) synth.resume();
    synth.speak(u);
  };
  synth.cancel();
  next();
  return {
    stop() {
      if (stopped) return;
      stopped = true;
      current = null;
      synth.cancel();
    },
    pause() {
      if (stopped || paused) return;
      paused = true;
      current = null;
      synth.cancel();
    },
    resume() {
      if (stopped || !paused) return;
      paused = false;
      next();
    },
  };
}
