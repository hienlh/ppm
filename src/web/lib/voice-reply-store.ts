/**
 * The page's voice replies and the one thing playing them, outside React: the Listen buttons of a
 * long chat read from here instead of through props, so a reply arriving redraws its own button and
 * not every message bubble (they are memoised).
 *
 * - Replies per session, by key (`voice-reply-events.ts`): the session's stored list is read once
 *   (again after a failed read), and kept current from `voice-reply:ready` on `/ws/global`.
 * - One audio element for the page, unlocked inside the press that first uses it: iOS Safari will
 *   not start playback seconds after the tap on an element the tap never touched, and the reply is
 *   only ready once the host has made it. Pressing Listen on another answer stops the first.
 * - A reply Auto-listen made for a message this tab just sent (typed or spoken) starts playing once,
 *   through whichever button shows it, if it does so within a minute; if the browser refuses, the
 *   button says "Tap to listen" instead of staying silent.
 */
import { VOICE_REPLY_READY_EVENT, type VoiceReplyEntry, type VoiceReplyReadyEvent } from "../../shared/voice-reply-events";
import { fetchVoiceReplies, noteAutoListenOn, takeAutoplay } from "./voice-reply-client";

type Listener = () => void;

const replies = new Map<string, Record<string, VoiceReplyEntry>>();
/** Sessions whose stored list was read, or is being read. */
const fetched = new Set<string>();
const listeners = new Set<Listener>();
let version = 0;
let listening = false;

/** An Auto-listen reply waiting to be played by the button that shows it. */
const AUTOPLAY_WINDOW_MS = 60_000;

/** What is playing, or being made, and for which reply. */
export interface Playback {
  /** The stored path playing now. */
  playing: string | null;
  /** Answers (by text key) whose reply is being made after a press. */
  making: ReadonlySet<string>;
  /** A reply made by itself that should start playing once, then is cleared. */
  autoplay: { path: string; at: number } | null;
  /** A reply the browser would not start by itself (no tap close enough): its button asks for one. */
  blocked: string | null;
}
let playback: Playback = { playing: null, making: new Set(), autoplay: null, blocked: null };
let audio: HTMLAudioElement | null = null;
/** Bumped by every press: a reply that finishes being made plays only if no later press came. */
let pressSeq = 0;

/** A silent WAV: what unlocks the page's audio element inside the press. */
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

/** Adds an entry under its keys; used by the ready event, the stored list and a Listen press. */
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

function ensureListening(): void {
  if (listening || typeof window === "undefined") return;
  listening = true;
  window.addEventListener(VOICE_REPLY_READY_EVENT, (e: Event) => {
    const d = (e as CustomEvent<VoiceReplyReadyEvent>).detail;
    if (!d?.sessionId || !Array.isArray(d.keys)) return;
    addVoiceReplies(d.sessionId, d.keys, { path: d.path, durationSec: d.durationSec, lang: d.lang, sid: d.sid, createdAt: d.createdAt });
    // Only a reply made by itself, for the tab that spoke, and not one already playing from a press.
    if (d.requested || playback.playing === d.path) return;
    noteAutoListenOn();
    if (document.visibilityState === "visible" && takeAutoplay(d.sessionId)) setPlayback({ autoplay: { path: d.path, at: Date.now() } });
  });
}

/**
 * Called first thing in a press, before anything is awaited: unlocks the page's audio element while
 * the tap still counts as one, and marks the press as the latest.
 */
export function beginPress(): number {
  pressSeq++;
  primeVoiceReplyAudio();
  return pressSeq;
}

/**
 * Plays a silent clip on the page's audio element, from inside a tap: Send, the mic, Listen. A reply
 * Auto-listen makes arrives 5-20 s later, long after any tap, and a phone browser (iOS Safari in
 * particular) starts sound then only on an element a tap already played. Never while a reply plays.
 */
export function primeVoiceReplyAudio(): void {
  if (typeof Audio === "undefined" || playback.playing) return;
  audio ??= new Audio();
  audio.src = SILENCE;
  void audio.play().catch(() => {});
}

/** Whether `seq` is still the latest press (a later one on another answer wins). */
export const isLatestPress = (seq: number): boolean => seq === pressSeq;

/** Plays a reply's audio (a blob URL the caller loaded) on the page's element; stops whatever was playing. */
export async function playVoiceReply(path: string, url: string): Promise<void> {
  audio ??= new Audio();
  const a = audio;
  a.pause();
  const done = () => { if (playback.playing === path) setPlayback({ playing: null }); };
  a.onended = done;
  a.onerror = done;
  a.src = url;
  setPlayback({
    playing: path,
    autoplay: playback.autoplay?.path === path ? null : playback.autoplay,
    blocked: playback.blocked === path ? null : playback.blocked,
  });
  try {
    await a.play();
  } catch (e) {
    done();
    throw e;
  }
}

export function stopVoiceReply(): void {
  audio?.pause();
  if (playback.playing) setPlayback({ playing: null });
}

export function setMaking(textKey: string, making: boolean): void {
  const next = new Set(playback.making);
  if (making) next.add(textKey); else next.delete(textKey);
  setPlayback({ making: next });
}

/** The autoplay mark for this reply, if it is still fresh; a stale one is dropped. */
export function pendingAutoplay(path: string): boolean {
  const a = playback.autoplay;
  if (!a || a.path !== path) return false;
  if (Date.now() - a.at > AUTOPLAY_WINDOW_MS) { setPlayback({ autoplay: null }); return false; }
  return true;
}

/** The autoplay mark was taken by a button (or could not play): it never fires twice. */
export function clearAutoplay(path: string): void {
  if (playback.autoplay?.path === path) setPlayback({ autoplay: null });
}

/** The browser refused to start this reply by itself: its button says "Tap to listen" until it is. */
export function markAutoplayBlocked(path: string): void {
  setPlayback({ blocked: path });
}

/** Tests only. */
export function _resetVoiceReplyStore(): void {
  replies.clear();
  fetched.clear();
  playback = { playing: null, making: new Set(), autoplay: null, blocked: null };
  audio = null;
  pressSeq = 0;
  changed();
}
