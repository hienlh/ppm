/**
 * Which turns of a session have a voice reply, and where its audio is: `<ppm dir>/voice-replies/
 * <session id>.json`, `{ [turnId]: VoiceReplyEntry }`. A file rather than a table: the transcript
 * belongs to the provider and cannot carry the audio, and nothing needs to query across sessions.
 * Written to a temp file and renamed, so a reader never sees half of one.
 */
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { getPpmDir } from "../ppm-dir.ts";
import { isStoredVoicePath } from "../../shared/voice-message.ts";
import type { VoiceReplyEntry } from "../../shared/voice-reply-events.ts";

const SAFE_ID = /^[A-Za-z0-9._-]{1,200}$/;

export const voiceRepliesDir = () => resolve(getPpmDir(), "voice-replies");

function indexFile(sessionId: string): string | null {
  return SAFE_ID.test(sessionId) && !sessionId.startsWith(".") ? resolve(voiceRepliesDir(), `${sessionId}.json`) : null;
}

/** The session's voice replies by turn id; entries naming anything but a stored voice file are dropped. */
export function readVoiceReplies(sessionId: string): Record<string, VoiceReplyEntry> {
  const file = indexFile(sessionId);
  if (!file || !existsSync(file)) return {};
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as Record<string, VoiceReplyEntry>;
    const out: Record<string, VoiceReplyEntry> = {};
    for (const [turnId, e] of Object.entries(raw ?? {})) {
      if (e && typeof e.path === "string" && isStoredVoicePath(e.path) && typeof e.durationSec === "number") out[turnId] = e;
    }
    return out;
  } catch {
    return {};
  }
}

export function recordVoiceReply(sessionId: string, turnId: string, entry: VoiceReplyEntry): void {
  const file = indexFile(sessionId);
  if (!file) return;
  mkdirSync(voiceRepliesDir(), { recursive: true });
  const next = { ...readVoiceReplies(sessionId), [turnId]: entry };
  const tmp = `${file}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(next));
  rmSync(file, { force: true }); // Windows refuses a rename onto an existing file
  renameSync(tmp, file);
}

/** Forgets a deleted session's voice replies and deletes their audio. */
export function deleteVoiceReplies(sessionId: string): void {
  const file = indexFile(sessionId);
  if (!file) return;
  for (const e of Object.values(readVoiceReplies(sessionId))) rmSync(e.path, { force: true });
  rmSync(file, { force: true });
}
