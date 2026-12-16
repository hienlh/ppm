/**
 * The page's voice replies and the one thing playing them, outside React: the Listen buttons of a
 * long chat read from here instead of through props, so a reply arriving redraws its own button and
 * not every message bubble (they are memoised). Playback is keyed by the answer (`answerId`: its
 * session and text key), since a reply that is still being read has no file yet, and two chats can
 * hold answers with the same text.
 *
 * - Replies per session, by key (`voice-reply-events.ts`): the session's stored list is read once
 *   (again after a failed read), and kept current from `voice-reply:ready` on `/ws/global`.
 * - A reply being read plays as it is made (`voice-reply-stream-player.ts`): the first sentence
 *   starts while the rest is still being read on the host. A stored one plays from its file.
 * - Or read by the browser's own voice (`browser-voice.ts`), the default (`voice_reply.engine`): no
 *   file, no stream, sentence by sentence on the device.
 * - One thing plays at a time; Listen on another answer stops the first. Anything playing can be
 *   paused and resumed (a reply still being made keeps being made while its playback waits).
 * - An Auto-listen reply for a message this tab just sent starts by itself when it starts being read
 *   (`voice-reply:started`); if the browser will not make sound without a tap, its button says
 *   "Tap to listen" instead of staying silent.
 */
import {
  VOICE_REPLY_READY_EVENT, VOICE_REPLY_SKIPPED_EVENT, VOICE_REPLY_STARTED_EVENT, streamErrorMessage,
  type VoiceReplyEntry, type VoiceReplyReadyEvent, type VoiceReplySkippedEvent, type VoiceReplyStartedEvent, type VoiceReplyStreamLine,
} from "../../shared/voice-reply-events";
import { getAuthToken } from "./api-client";
import { fetchVoiceReplies, noteAutoListenOn, takeAutoplay } from "./voice-reply-client";
import {
  StreamPlayback, primeStreamAudio, resumeStreamAudio, streamAudioAllowed, suspendStreamAudio,
} from "./voice-reply-stream-player";
import {
  answerLanguage, browserSpeechSupported, loadVoices, pickVoice, pickedVoiceURI, primeBrowserSpeech, speakSentences,
  spokenSentences, type SpeechHandle,
} from "./browser-voice";

type Listener = () => void;

/** One answer of one chat: what playback, "Preparing…" and "Tap to listen" are about. */
export const answerId = (sessionId: string, textKey: string): string => `${sessionId}\u0001${textKey}`;

const replies = new Map<string, Record<string, VoiceReplyEntry>>();
/** Sessions whose stored list was read, or is being read. */
const fetched = new Set<string>();
/** Replies being read on the host, by answer: what a tap on "Tap to listen" or Listen follows. */
const streams = new Map<string, { sessionId: string; streamId: string }>();
const listeners = new Set<Listener>();
let version = 0;
let listening = false;

/** What is playing, or being made, and for which answer (`answerId`). */
export interface Playback {
  playing: string | null;
  /** Answers whose reply was asked for and has not started playing yet. */
  making: ReadonlySet<string>;
  /** An answer whose reply the browser would not start by itself: its button asks for a tap. */
  blocked: string | null;
  /** The answer `playing` names is paused (a browser reading or a stored file). */
  paused: boolean;
  /** Whether what plays now can be paused: not before its first sound. */
  pausable: boolean;
}
let playback: Playback = { playing: null, making: new Set(), blocked: null, paused: false, pausable: false };
/** Which call set each answer's "Preparing…": an older call ending must not clear a newer one's. */
const makingOwner = new Map<string, object>();

/** What plays now: a stored file, or a reply as it is read. */
let fileAudio: HTMLAudioElement | null = null;
let live: { playback: StreamPlayback; abort: AbortController } | null = null;
/** A reading by the browser's own voice. */
let spoken: SpeechHandle | null = null;
/** Bumped by every press: a reply that becomes ready plays only if no later press came. */
let pressSeq = 0;

/** A silent WAV: what unlocks the page's audio element inside a tap. */
const SILENCE = "data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQAAAAA=";

function changed(): void {
  version++;
  for (const l of listeners) l();
}

export function subscribeVoiceReplies(l: Listener): () => void {
  listeners.add(l);
  return () => { listeners.delete(l); };
}

export const voiceRepliesVersion = (): number => version;
export const currentPlayback = (): Playback => playback;

function setPlayback(next: Partial<Playback>): void {
  playback = { ...playback, ...next };
  changed();
}

function setMaking(id: string, owner: object, making: boolean): void {
  if (!making && makingOwner.get(id) !== owner) return;
  const next = new Set(playback.making);
  if (making) { next.add(id); makingOwner.set(id, owner); } else { next.delete(id); makingOwner.delete(id); }
  setPlayback({ making: next });
}

/** Adds an entry under its keys; used by the ready event, the stored list and a finished stream. */
export function addVoiceReplies(sessionId: string, keys: readonly string[], entry: VoiceReplyEntry): void {
  replies.set(sessionId, { ...(replies.get(sessionId) ?? {}), ...Object.fromEntries(keys.map((k) => [k, entry])) });
  changed();
}

/** The reply stored under any of `keys`, reading the session's stored list the first time it is asked for. */
export function voiceReplyFor(sessionId: string, keys: readonly string[]): VoiceReplyEntry | undefined {
  ensureListening();
  if (!fetched.has(sessionId)) {
    fetched.add(sessionId);
    fetchVoiceReplies(sessionId)
      .then((byKey) => {
        // What arrived by event meanwhile is newer: it stays over the stored list.
        replies.set(sessionId, { ...byKey, ...(replies.get(sessionId) ?? {}) });
        changed();
      })
      .catch(() => { fetched.delete(sessionId); });
  }
  const byKey = replies.get(sessionId);
  if (!byKey) return undefined;
  for (const k of keys) {
    const e = byKey[k];
    if (e) return e;
  }
  return undefined;
}

/** The text key among a reply's keys. */
const textKeyOf = (keys: readonly string[]) => keys.find((k) => k.startsWith("text:")) ?? null;

/** The reply being read for this answer right now, if any (what Listen follows instead of asking again). */
export const streamFor = (id: string) => streams.get(id);

/** Forgets a stream that ended without a reply, so the next Listen asks for a new one. */
function dropStream(id: string, streamId: string): void {
  if (streams.get(id)?.streamId === streamId) { streams.delete(id); changed(); }
}

/**
 * Starts hearing reply events. Called by the composer when a chat opens, not only by a Listen
 * button: the first answer of a new chat has no button yet when its Auto-listen reply starts (the
 * event comes as the turn ends, the button only once the answer is drawn), and a reply whose start
 * nobody heard never played by itself.
 */
export function ensureVoiceReplyListening(): void {
  ensureListening();
}

function ensureListening(): void {
  if (listening || typeof window === "undefined") return;
  listening = true;
  window.addEventListener(VOICE_REPLY_READY_EVENT, (e: Event) => {
    const d = (e as CustomEvent<VoiceReplyReadyEvent>).detail;
    if (!d?.sessionId || !Array.isArray(d.keys)) return;
    addVoiceReplies(d.sessionId, d.keys, { path: d.path, durationSec: d.durationSec, lang: d.lang, sid: d.sid, createdAt: d.createdAt });
    const tk = textKeyOf(d.keys);
    if (tk) streams.delete(answerId(d.sessionId, tk));
  });
  // Nobody pressed anything, so nothing is shown: Auto-listen just made no reply for this answer.
  window.addEventListener(VOICE_REPLY_SKIPPED_EVENT, (e: Event) => {
    const d = (e as CustomEvent<VoiceReplySkippedEvent>).detail;
    const why = [d?.reason ?? "?", d?.lang].filter(Boolean).join(", ");
    console.info(`[voice-reply] no reply for this answer (${why})`);
  });
  window.addEventListener(VOICE_REPLY_STARTED_EVENT, (e: Event) => {
    const d = (e as CustomEvent<VoiceReplyStartedEvent>).detail;
    const tk = d?.sessionId && Array.isArray(d.keys) ? textKeyOf(d.keys) : null;
    if (!tk || !d.streamId) return;
    const id = answerId(d.sessionId, tk);
    streams.set(id, { sessionId: d.sessionId, streamId: d.streamId });
    changed();
    // Only a reply made by itself, for the tab that sent the message; a pressed one plays where pressed.
    if (d.requested || playback.playing === id) return;
    noteAutoListenOn();
    if (document.visibilityState !== "visible" || !takeAutoplay(d.sessionId)) return;
    playStream(id, d.sessionId, d.streamId);
  });
}

/**
 * Called first thing in a press, before anything is awaited: unlocks the page's audio while the tap
 * still counts as one, and marks the press as the latest.
 */
export function beginPress(): number {
  pressSeq++;
  primeVoiceReplyAudio();
  return pressSeq;
}

/** Whether `seq` is still the latest press (a later one on another answer wins). */
export const isLatestPress = (seq: number): boolean => seq === pressSeq;

/**
 * From inside a tap (Send, the mic, Listen): unlocks both ways a reply plays, for one that may arrive
 * 5-20 s later, long after any tap. Never while a reply plays.
 */
export function primeVoiceReplyAudio(): void {
  if (!playback.playing) primeBrowserSpeech();
  primeStreamAudio();
  if (typeof Audio === "undefined" || playback.playing) return;
  fileAudio ??= new Audio();
  fileAudio.src = SILENCE;
  void fileAudio.play().catch(() => {});
}

/** Stops whatever plays. A reply still being read goes on being read and stored. */
export function stopVoiceReply(): void {
  fileAudio?.pause();
  if (live) { live.abort.abort(); live.playback.stop(); live = null; }
  if (spoken) { const s = spoken; spoken = null; s.stop(); }
  // A paused stream left the page's clock stopped; the next reply needs it running.
  if (playback.paused) resumeStreamAudio();
  if (playback.playing) setPlayback({ playing: null, paused: false, pausable: false });
}

/** Pauses what plays, where it can be paused. */
export function pauseVoiceReply(): void {
  if (!playback.playing || playback.paused || !playback.pausable) return;
  if (spoken) spoken.pause();
  else if (live) suspendStreamAudio();
  else fileAudio?.pause();
  setPlayback({ paused: true });
}

/** Goes on from where it was paused: a browser reading from the sentence it was on. */
export function resumeVoiceReply(): void {
  if (!playback.playing || !playback.paused) return;
  setPlayback({ paused: false });
  if (spoken) spoken.resume();
  else if (live) resumeStreamAudio();
  else void fileAudio?.play().catch(() => setPlayback({ playing: null, paused: false, pausable: false }));
}

/**
 * Reads `text` (an answer as the chat shows it) with the browser's own voice: the best voice the
 * device has for the answer's language, or the one Settings picked for it. `rate` is the voice
 * reply speed. Throws when there is nothing to read or no browser voice at all.
 */
export async function playBrowserSpeech(id: string, text: string, rate: number, onError?: (message: string) => void): Promise<void> {
  if (!browserSpeechSupported()) throw new Error("This browser cannot read aloud");
  const sentences = spokenSentences(text);
  if (!sentences.length) throw new Error("There is nothing in this answer the voice can read");
  stopVoiceReply();
  const lang = answerLanguage(sentences.join(" "));
  const voice = pickVoice(await loadVoices(), lang, navigator.language, pickedVoiceURI(lang));
  // A later press (or Stop) while the voices loaded wins.
  if (playback.playing && playback.playing !== id) return;
  const handle = speakSentences(sentences, {
    voice, lang, rate,
    onDone: () => {
      if (spoken !== handle) return;
      spoken = null;
      if (playback.playing === id) setPlayback({ playing: null, paused: false, pausable: false });
    },
    onError: (e) => { if (e === "not-allowed") setPlayback({ blocked: id }); else onError?.(e); },
  });
  spoken = handle;
  setPlayback({ playing: id, paused: false, pausable: true, blocked: playback.blocked === id ? null : playback.blocked });
}

/** Plays a stored reply (`url`: a blob URL of its file). A play another one interrupted is not an error. */
export async function playVoiceReplyFile(id: string, url: string): Promise<void> {
  stopVoiceReply();
  fileAudio ??= new Audio();
  const a = fileAudio;
  const done = () => { if (playback.playing === id) setPlayback({ playing: null, paused: false, pausable: false }); };
  a.onended = done;
  a.onerror = done;
  a.src = url;
  setPlayback({ playing: id, paused: false, pausable: true, blocked: playback.blocked === id ? null : playback.blocked });
  try {
    await a.play();
  } catch (e) {
    done();
    if ((e as DOMException)?.name !== "AbortError") throw e;
  }
}

/** Base64 to bytes without a callback per byte: a piece is ~1 MB of it, and a phone feels that. */
function fromBase64(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/**
 * Plays a reply as it is read: follows its stream from the start (pieces read before this call
 * arrive at once), shows "Preparing…" until the first piece plays, and records the stored reply when
 * the stream says so. A browser that will not make sound turns the button into "Tap to listen"; a
 * stream that ends without a reply is forgotten (the next Listen asks for a new one), and the pieces
 * already scheduled still play out.
 */
export function playStream(id: string, sessionId: string, streamId: string, onError?: (message: string) => void): void {
  stopVoiceReply();
  const owner = {};
  setMaking(id, owner, true);
  const abort = new AbortController();
  const player = new StreamPlayback(() => {
    if (live?.playback === player) live = null;
    if (playback.playing === id) setPlayback({ playing: null, paused: false, pausable: false });
  });
  live = { playback: player, abort };
  let started = false;
  const token = getAuthToken();
  void (async () => {
    try {
      if (!(await streamAudioAllowed())) {
        if (live?.playback === player) live = null;
        setPlayback({ blocked: id });
        return;
      }
      const res = await fetch(`/api/speech/voice-replies/stream/${encodeURIComponent(streamId)}`, {
        headers: token ? { Authorization: `Bearer ${token}` } : {}, signal: abort.signal,
      });
      if (!res.ok || !res.body) throw new Error(res.status === 404 ? "This reply is no longer being read" : `HTTP ${res.status}`);
      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      let buffered = "";
      const take = (raw: string) => {
        if (!raw.trim()) return;
        const line = JSON.parse(raw) as VoiceReplyStreamLine;
        if ("pcm" in line) {
          if (player.push(fromBase64(line.pcm), line.sr) && !started) {
            started = true;
            setMaking(id, owner, false);
            setPlayback({ playing: id, paused: false, pausable: true, blocked: playback.blocked === id ? null : playback.blocked });
          }
        } else if ("done" in line) {
          addVoiceReplies(sessionId, line.keys, line.done);
          streams.delete(id);
        } else {
          // A language no installed voice reads ends the stream with its reason, also when this Listen joined
          // Auto-listen's reading; it never falls back to the browser's voice.
          throw new Error(streamErrorMessage(line));
        }
      };
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffered += decoder.decode(value, { stream: true });
        let nl: number;
        while ((nl = buffered.indexOf("\n")) >= 0) { take(buffered.slice(0, nl)); buffered = buffered.slice(nl + 1); }
      }
      take(buffered);
      player.finish();
    } catch (e) {
      if (abort.signal.aborted) return;
      dropStream(id, streamId);
      // What already plays finishes; nothing more comes.
      if (started) player.finish(); else player.stop();
      onError?.(e instanceof Error ? e.message : String(e));
    } finally {
      setMaking(id, owner, false);
    }
  })();
}

/** Tests only. */
export function _resetVoiceReplyStore(): void {
  replies.clear();
  fetched.clear();
  streams.clear();
  makingOwner.clear();
  playback = { playing: null, making: new Set(), blocked: null, paused: false, pausable: false };
  fileAudio = null;
  live = null;
  spoken = null;
  pressSeq = 0;
  changed();
}
