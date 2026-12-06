/**
 * The page's voice replies and the one thing playing them, outside React: the Listen buttons of a
 * long chat read from here instead of through props, so a reply arriving redraws its own button and
 * not every message bubble (they are memoised).
 *
 * - Replies per session, by key (`voice-reply-events.ts`): read once when a chat first asks, then
 *   kept current from `voice-reply:ready` on `/ws/global`.
 * - One audio element for the page: pressing Listen on another answer stops the first.
 * - A reply made by itself (Auto-listen) for a session this tab just spoke into starts playing
 *   once, through whichever button shows it.
 */
import { VOICE_REPLY_READY_EVENT, type VoiceReplyEntry, type VoiceReplyReadyEvent } from "../../shared/voice-reply-events";
import { fetchVoiceReplies, takeAutoplay } from "./voice-reply-client";

type Listener = () => void;

interface SessionReplies { byKey: Record<string, VoiceReplyEntry>; loading: boolean }

const sessions = new Map<string, SessionReplies>();
const listeners = new Set<Listener>();
let version = 0;
let listening = false;

/** What is playing, or being made, and for which reply. */
export interface Playback {
  /** The stored path playing now. */
  playing: string | null;
  /** The answer (by its text key) whose reply is being made after a press. */
  making: string | null;
  /** A reply made by itself that should start playing once, then is cleared. */
  autoplay: string | null;
}
let playback: Playback = { playing: null, making: null, autoplay: null };
let audio: HTMLAudioElement | null = null;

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

/** Adds entries to a session; used by the ready event, the first read and a Listen press. */
export function addVoiceReplies(sessionId: string, keys: readonly string[], entry: VoiceReplyEntry): void {
  const s = sessions.get(sessionId) ?? { byKey: {}, loading: false };
  sessions.set(sessionId, { ...s, byKey: { ...s.byKey, ...Object.fromEntries(keys.map((k) => [k, entry])) } });
  changed();
}

/** The reply stored under any of `keys`, reading the session's list the first time it is asked for. */
export function voiceReplyFor(sessionId: string, keys: readonly string[]): VoiceReplyEntry | undefined {
  ensureListening();
  let s = sessions.get(sessionId);
  if (!s) {
    s = { byKey: {}, loading: true };
    sessions.set(sessionId, s);
    fetchVoiceReplies(sessionId)
      .then((byKey) => {
        const cur = sessions.get(sessionId);
        sessions.set(sessionId, { byKey: { ...byKey, ...(cur?.byKey ?? {}) }, loading: false });
        changed();
      })
      .catch(() => {
        const cur = sessions.get(sessionId);
        if (cur) sessions.set(sessionId, { ...cur, loading: false });
      });
  }
  for (const k of keys) {
    const e = s.byKey[k];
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
    // Only a reply made by itself, for the tab that spoke: a pressed one is played by the press.
    if (!d.requested && document.visibilityState === "visible" && takeAutoplay(d.sessionId)) setPlayback({ autoplay: d.path });
  });
}

/** Plays a reply's audio (a blob URL the caller loaded); stops whatever was playing. */
export async function playVoiceReply(path: string, url: string): Promise<void> {
  stopVoiceReply();
  const a = new Audio(url);
  audio = a;
  const done = () => {
    if (audio !== a) return;
    audio = null;
    setPlayback({ playing: null });
  };
  a.onended = done;
  a.onerror = done;
  setPlayback({ playing: path, autoplay: playback.autoplay === path ? null : playback.autoplay });
  try {
    await a.play();
  } catch (e) {
    done();
    throw e;
  }
}

export function stopVoiceReply(): void {
  const a = audio;
  audio = null;
  if (a) { a.pause(); a.onended = null; a.onerror = null; }
  if (playback.playing) setPlayback({ playing: null });
}

export function setMaking(textKey: string | null): void {
  setPlayback({ making: textKey });
}

/** The autoplay mark was taken by a button (or could not play): it never fires twice. */
export function clearAutoplay(path: string): void {
  if (playback.autoplay === path) setPlayback({ autoplay: null });
}

/** Tests only. */
export function _resetVoiceReplyStore(): void {
  sessions.clear();
  playback = { playing: null, making: null, autoplay: null };
  audio = null;
  changed();
}
