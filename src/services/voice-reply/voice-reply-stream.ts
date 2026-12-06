/**
 * Replies being read aloud right now, piece by piece, so the first sentence plays while the rest is
 * still being made. One stream per answer: Listen pressed while Auto-listen is already reading that
 * answer, a second device, or a tab that opened late all follow the same stream instead of making a
 * second reply (each costs a Haiku call and a speech run, and a second file would be left behind in
 * `uploads/`). A follower that joins late gets every piece read so far, then the rest as it comes.
 *
 * Memory only. A finished stream is kept for {@link KEEP_DONE_MS} for anyone still catching up, then
 * dropped; by then the reply is a stored file found by its keys.
 */
import { randomUUID } from "node:crypto";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events.ts";

/** How long a finished stream stays for a late follower. */
export const KEEP_DONE_MS = 2 * 60_000;

export interface MadeReply { entry: VoiceReplyEntry; keys: string[] }
export type ReplyFailure = { failed: 422 | 503; message: string };
export type StreamEvent =
  | { type: "chunk"; pcm: Uint8Array; sampleRate: number }
  | { type: "done"; reply: MadeReply }
  | { type: "error"; status: number; message: string };

export interface ReplyStream {
  id: string;
  sessionId: string;
  textKey: string;
  /** Settles when the reply is stored (or could not be made); never rejects. */
  result: Promise<MadeReply | ReplyFailure>;
}

interface Job extends ReplyStream {
  pieces: Array<{ pcm: Uint8Array; sampleRate: number }>;
  end: StreamEvent | null;
  listeners: Set<(e: StreamEvent) => void>;
}

const byId = new Map<string, Job>();
const byAnswer = new Map<string, Job>();
const answerKey = (sessionId: string, textKey: string) => `${sessionId}\u0000${textKey}`;

/**
 * The stream reading this session's answer: the one already running, or a new one running `make`.
 * `make` hands each piece to `onChunk` as soon as it exists and resolves with the stored reply.
 * `isNew` says whether this call started it (so only the starter announces it).
 */
export function startReplyStream(
  sessionId: string, textKey: string,
  make: (onChunk: (pcm: Uint8Array, sampleRate: number) => void) => Promise<MadeReply | ReplyFailure | null>,
): { stream: ReplyStream; isNew: boolean } {
  const running = byAnswer.get(answerKey(sessionId, textKey));
  if (running) return { stream: running, isNew: false };
  const job = { id: randomUUID(), sessionId, textKey, pieces: [], end: null, listeners: new Set() } as unknown as Job;
  const publish = (e: StreamEvent) => { for (const l of [...job.listeners]) { try { l(e); } catch { /* a listener's failure is its own */ } } };
  job.result = (async (): Promise<MadeReply | ReplyFailure> => {
    try {
      const made = await make((pcm, sampleRate) => {
        job.pieces.push({ pcm, sampleRate });
        publish({ type: "chunk", pcm, sampleRate });
      });
      return made ?? { failed: 503, message: "The answer could not be read aloud" };
    } catch (e) {
      return { failed: 503, message: `The answer could not be read aloud: ${(e as Error)?.message ?? e}` };
    }
  })().then((outcome) => {
    job.end = "failed" in outcome
      ? { type: "error", status: outcome.failed, message: outcome.message }
      : { type: "done", reply: outcome };
    publish(job.end);
    job.listeners.clear();
    byAnswer.delete(answerKey(sessionId, textKey));
    setTimeout(() => { byId.delete(job.id); }, KEEP_DONE_MS).unref?.();
    return outcome;
  });
  byId.set(job.id, job);
  byAnswer.set(answerKey(sessionId, textKey), job);
  return { stream: job, isNew: true };
}

/** A stream by id, running or finished in the last {@link KEEP_DONE_MS}. */
export function replyStream(id: string): ReplyStream | undefined {
  return byId.get(id);
}

/**
 * Follows a stream: every piece read so far at once, then each new one, then its end. Returns the
 * function that stops following (a listener that stops early never stops the reading itself).
 */
export function followReplyStream(id: string, listener: (e: StreamEvent) => void): () => void {
  const job = byId.get(id);
  if (!job) {
    listener({ type: "error", status: 404, message: "This reply is no longer being read" });
    return () => {};
  }
  for (const p of job.pieces) listener({ type: "chunk", pcm: p.pcm, sampleRate: p.sampleRate });
  if (job.end) {
    listener(job.end);
    return () => {};
  }
  job.listeners.add(listener);
  return () => { job.listeners.delete(listener); };
}

/** Tests only. */
export function _streamCount(): number {
  return byId.size;
}
