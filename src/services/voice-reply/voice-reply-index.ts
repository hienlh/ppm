/**
 * Which answers of a session have a voice reply, and where its audio is: `<ppm dir>/voice-replies/
 * <session id>.json`, `{ [key]: VoiceReplyEntry }` keyed as `voice-reply-events.ts` says. A file rather than a table: the transcript
 * belongs to the provider and cannot carry the audio, and nothing needs to query across sessions.
 * Written to a temp file and renamed, so a reader never sees half of one.
 */
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { getPpmDir } from "../ppm-dir.ts";
import { getUploadsDir } from "../chat-upload-storage.service.ts";
import { isStoredVoicePath } from "../../shared/voice-message.ts";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events.ts";

const SAFE_ID = /^[A-Za-z0-9._-]{1,200}$/;

export const voiceRepliesDir = () => resolve(getPpmDir(), "voice-replies");

/** A session id this index can name a file after. */
export function isVoiceReplySessionId(sessionId: string): boolean {
  return SAFE_ID.test(sessionId) && !sessionId.startsWith(".");
}

function indexFile(sessionId: string): string | null {
  return isVoiceReplySessionId(sessionId) ? resolve(voiceRepliesDir(), `${sessionId}.json`) : null;
}

/** The session's voice replies by key; entries naming anything but a stored voice file are dropped. */
export function readVoiceReplies(sessionId: string): Record<string, VoiceReplyEntry> {
  const file = indexFile(sessionId);
  if (!file || !existsSync(file)) return {};
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as Record<string, VoiceReplyEntry>;
    const out: Record<string, VoiceReplyEntry> = {};
    for (const [key, e] of Object.entries(raw ?? {})) {
      if (e && typeof e.path === "string" && isStoredVoicePath(e.path) && typeof e.durationSec === "number") out[key] = e;
    }
    return out;
  } catch {
    return {};
  }
}

/** Stores `entry` under `key` (`voiceReplyKeyForVoice` / `voiceReplyKeyForTurn`). */
export function recordVoiceReply(sessionId: string, key: string, entry: VoiceReplyEntry): void {
  const file = indexFile(sessionId);
  if (!file) return;
  mkdirSync(voiceRepliesDir(), { recursive: true });
  const next = { ...readVoiceReplies(sessionId), [key]: entry };
  const tmp = `${file}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(next));
  rmSync(file, { force: true }); // Windows refuses a rename onto an existing file
  renameSync(tmp, file);
}

/** Forgets a deleted session's voice replies and deletes their audio. */
export function deleteVoiceReplies(sessionId: string): void {
  const file = indexFile(sessionId);
  if (!file) return;
  // One reply is stored under up to three keys: each file is removed once. Only files in this PPM's
  // own uploads folder: the index is a file on disk, and a path it names is not taken on trust.
  const uploads = resolve(getUploadsDir());
  for (const path of new Set(Object.values(readVoiceReplies(sessionId)).map((e) => e.path))) {
    if (dirname(resolve(path)) === uploads) rmSync(path, { force: true });
  }
  rmSync(file, { force: true });
}
