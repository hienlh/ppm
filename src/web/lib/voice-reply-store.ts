/**
 * The page's voice replies and the one thing playing them, outside React: the Listen buttons of a
 * long chat read from here instead of through props, so a reply arriving redraws its own button and
 * not every message bubble (they are memoised). Everything about playback is keyed by the answer's
 * text key, since a reply that is still being read has no file yet.
 *
 * - Replies per session, by key (`voice-reply-events.ts`): the session's stored list is read once
 *   (again after a failed read), and kept current from `voice-reply:ready` on `/ws/global`.
 * - A reply being read plays as it is made (`voice-reply-stream-player.ts`): the first sentence
 *   starts while the rest is still being read on the host. A stored one plays from its file.
 * - One thing plays at a time; Listen on another answer stops the first.
 * - An Auto-listen reply for a message this tab just sent starts by itself when it starts being read
 *   (`voice-reply:started`); if the browser will not make sound without a tap, its button says
 *   "Tap to listen" instead of staying silent.
 */
import {
  VOICE_REPLY_READY_EVENT, VOICE_REPLY_STARTED_EVENT,
  type VoiceReplyEntry, type VoiceReplyReadyEvent, type VoiceReplyStartedEvent, type VoiceReplyStreamLine,
} from "../../shared/voice-reply-events";
import { getAuthToken } from "./api-client";
import { fetchVoiceReplies, noteAutoListenOn, takeAutoplay } from "./voice-reply-client";
import { StreamPlayback, primeStreamAudio, streamAudioAllowed } from "./voice-reply-stream-player";

type Listener = () => void;

const replies = new Map<string, Record<string, VoiceReplyEntry>>();
/** Sessions whose stored list was read, or is being read. */
const fetched = new Set<string>();
/** Replies being read on the host, by text key: what a tap on "Tap to listen" or Listen follows. */
const streams = new Map<string, { sessionId: string; streamId: string }>();
const listeners = new Set<Listener>();
let version = 0;
let listening = false;

/** What is playing, or being made, and for which answer (by its text key). */
export interface Playback {
  playing: string | null;
  /** Answers whose reply was asked for and has not started playing yet. */
  making: ReadonlySet<string>;
  /** An answer whose reply the browser would not start by itself: its button asks for a tap. */
  blocked: string | null;
}
let playback: Playback = { playing: null, making: new Set(), blocked: null };

/** What plays now: a stored file, or a reply as it is read. */
let fileAudio: HTMLAudioElement | null = null;
let live: { playback: StreamPlayback; abort: AbortController } | null = null;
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

function setMaking(textKey: string, making: boolean): void {
  const next = new Set(playback.making);
  if (making) next.add(textKey); else next.delete(textKey);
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
export const streamFor = (textKey: string) => streams.get(textKey);

function ensureListening(): void {
  if (listening || typeof window === "undefined") return;
  listening = true;
  window.addEventListener(VOICE_REPLY_READY_EVENT, (e: Event) => {
    const d = (e as CustomEvent<VoiceReplyReadyEvent>).detail;
    if (!d?.sessionId || !Array.isArray(d.keys)) return;
    addVoiceReplies(d.sessionId, d.keys, { path: d.path, durationSec: d.durationSec, lang: d.lang, sid: d.sid, createdAt: d.createdAt });
    const tk = textKeyOf(d.keys);
    if (tk) streams.delete(tk);
  });
  window.addEventListener(VOICE_REPLY_STARTED_EVENT, (e: Event) => {
    const d = (e as CustomEvent<VoiceReplyStartedEvent>).detail;
    const tk = d?.sessionId && Array.isArray(d.keys) ? textKeyOf(d.keys) : null;
    if (!tk || !d.streamId) return;
    streams.set(tk, { sessionId: d.sessionId, streamId: d.streamId });
    changed();
    // Only a reply made by itself, for the tab that sent the message; a pressed one plays where pressed.
    if (d.requested || playback.playing === tk) return;
    noteAutoListenOn();
    if (document.visibilityState !== "visible" || !takeAutoplay(d.sessionId)) return;
    void (async () => {
      if (!(await streamAudioAllowed())) { setPlayback({ blocked: tk }); return; }
      playStream(tk, d.sessionId, d.streamId);
    })();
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
  if (playback.playing) setPlayback({ playing: null });
}

/** Plays a stored reply (`url`: a blob URL of its file). */
export async function playVoiceReplyFile(textKey: string, url: string): Promise<void> {
  stopVoiceReply();
  fileAudio ??= new Audio();
  const a = fileAudio;
  const done = () => { if (playback.playing === textKey) setPlayback({ playing: null }); };
  a.onended = done;
  a.onerror = done;
  a.src = url;
  setPlayback({ playing: textKey, blocked: playback.blocked === textKey ? null : playback.blocked });
  try {
    await a.play();
  } catch (e) {
    done();
    throw e;
  }
}

/**
 * Plays a reply as it is read: follows its stream from the start (pieces read before this call
 * arrive at once), shows the button as making until the first piece plays, and records the stored
 * reply when the stream says so.
 */
export function playStream(textKey: string, sessionId: string, streamId: string, onError?: (message: string) => void): void {
  stopVoiceReply();
  setMaking(textKey, true);
  const abort = new AbortController();
  const player = new StreamPlayback(() => {
    if (live?.playback === player) live = null;
    if (playback.playing === textKey) setPlayback({ playing: null });
  });
  live = { playback: player, abort };
  let started = false;
  const token = getAuthToken();
  void (async () => {
    try {
      const res = await fetch(`/api/speech/voice-replies/stream/${encodeURIComponent(streamId)}`, {
        headers: token ? { Authorization: `Bearer ${token}` } : {}, signal: abort.signal,
      });
      if (!res.ok || !res.body) throw new Error(`HTTP ${res.status}`);
      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      let buffered = "";
      const take = (raw: string) => {
        if (!raw.trim()) return;
        const line = JSON.parse(raw) as VoiceReplyStreamLine;
        if ("pcm" in line) {
          const bytes = Uint8Array.from(atob(line.pcm), (ch) => ch.charCodeAt(0));
          if (player.push(bytes, line.sr) && !started) {
            started = true;
            setMaking(textKey, false);
            setPlayback({ playing: textKey, blocked: playback.blocked === textKey ? null : playback.blocked });
          }
        } else if ("done" in line) {
          addVoiceReplies(sessionId, line.keys, line.done);
          streams.delete(textKey);
        } else {
          throw new Error(line.error);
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
      player.stop();
      onError?.(e instanceof Error ? e.message : String(e));
    } finally {
      setMaking(textKey, false);
    }
  })();
}

/** Tests only. */
export function _resetVoiceReplyStore(): void {
  replies.clear();
  fetched.clear();
  streams.clear();
  playback = { playing: null, making: new Set(), blocked: null };
  fileAudio = null;
  live = null;
  pressSeq = 0;
  changed();
}
