// Port of PPM's `src/providers/claude-transcript-tail.ts` (TS d9655127): a Claude session's messages without
// reading the whole transcript. Same answers as TS, one difference in how the file is read (docs/design/sdk-host.md
// §2, "A transcript replaced by rename"): the size, the backward scan for the newest boundary and the record read
// all run on ONE opened descriptor. The vault redactor replaces a transcript by rename between turns; a rename in
// the middle of this read leaves the descriptor on the old, complete file instead of mixing its offsets with the new
// file's bytes. Where TS hands the path to the SDK (no path, a small file, no boundary), this does the same.

import { open, type FileHandle } from "node:fs/promises";

/** Below this the SDK's own read is cheap enough to leave alone (its pre-compact skip threshold). */
export const TAIL_READ_MIN_BYTES = 5 * 1024 * 1024;

const CHUNK_BYTES = 1024 * 1024;
const NEWLINE = 0x0a;
const BOUNDARY_MARKER = Buffer.from('"compact_boundary"');
/** The SDK only treats a line as a boundary when the marker starts this close to its start. */
const MARKER_WINDOW = 256;

/**
 * File offset from which the SDK's answer can be built: the start of the newest `compact_boundary` line, or of the
 * earliest record it preserves if that is further back. 0 when there is no boundary, or a preserved record cannot
 * be found. Same walk as TS `segmentReadStart`, on a descriptor the caller opened.
 */
export async function segmentReadStart(file: FileHandle, size: number): Promise<number> {
  const needed = new Map<string, Buffer>();
  let boundarySeen = false;
  let carry: Buffer = Buffer.alloc(0);
  let end = size;
  while (end > 0) {
    const start = Math.max(0, end - CHUNK_BYTES);
    const chunk = Buffer.allocUnsafe(end - start);
    const { bytesRead } = await file.read(chunk, 0, chunk.length, start);
    const buf = carry.length ? Buffer.concat([chunk.subarray(0, bytesRead), carry]) : chunk.subarray(0, bytesRead);
    end = start;
    const firstNewline = start === 0 ? -1 : buf.indexOf(NEWLINE);
    if (start > 0 && firstNewline === -1) {
      carry = buf;
      continue;
    }
    let pos = buf.length;
    const hits = new Map<Buffer, number>();
    const hitBelow = (pattern: Buffer): number => {
      let hit = hits.get(pattern);
      if (hit === undefined || hit >= pos) {
        hit = pos > 0 ? buf.lastIndexOf(pattern, pos - 1) : -1;
        hits.set(pattern, hit);
      }
      return hit;
    };
    for (;;) {
      let at = hitBelow(BOUNDARY_MARKER);
      for (const pattern of needed.values()) at = Math.max(at, hitBelow(pattern));
      if (at <= firstNewline) break;
      const lineStart = buf.lastIndexOf(NEWLINE, at) + 1;
      const lineEnd = buf.indexOf(NEWLINE, at);
      pos = lineStart;
      const first = buf.indexOf(BOUNDARY_MARKER, lineStart);
      const maybeBoundary = first !== -1 && first - lineStart < MARKER_WINDOW && (lineEnd === -1 || first < lineEnd);
      const entry = parseLine(buf, lineStart, lineEnd === -1 ? buf.length : lineEnd);
      if (!entry) continue;
      if (typeof entry.uuid === "string") needed.delete(entry.uuid);
      if (maybeBoundary && entry.type === "system" && entry.subtype === "compact_boundary") {
        boundarySeen = true;
        for (const uuid of preservedUuids(entry)) needed.set(uuid, Buffer.from(`"uuid":${JSON.stringify(uuid)}`));
      }
      if (boundarySeen && needed.size === 0) return start + lineStart;
    }
    carry = start === 0 ? Buffer.alloc(0) : buf.subarray(0, firstNewline + 1);
  }
  return 0;
}

function preservedUuids(entry: Record<string, any>): string[] {
  const meta = entry.compactMetadata;
  const messages = meta?.preservedMessages;
  if (messages) return Array.isArray(messages.uuids) ? messages.uuids.filter((u: unknown) => typeof u === "string") : [];
  const head = meta?.preservedSegment?.headUuid;
  return typeof head === "string" ? [head] : [];
}

function parseLine(buf: Buffer, from: number, to: number): Record<string, any> | null {
  try {
    const entry = JSON.parse(buf.toString("utf-8", from, to));
    return entry && typeof entry === "object" ? entry : null;
  } catch {
    return null;
  }
}

/** Every record from `fromByte` to `size`; a line still being written does not parse and is skipped, as the SDK does. */
export async function readEntries(file: FileHandle, fromByte: number, size: number): Promise<unknown[]> {
  const buf = Buffer.allocUnsafe(size - fromByte);
  const { bytesRead } = await file.read(buf, 0, buf.length, fromByte);
  const entries: unknown[] = [];
  let pos = 0;
  while (pos < bytesRead) {
    let lineEnd = buf.indexOf(NEWLINE, pos);
    if (lineEnd === -1 || lineEnd > bytesRead) lineEnd = bytesRead;
    const entry = lineEnd > pos ? parseLine(buf, pos, lineEnd) : null;
    if (entry) entries.push(entry);
    pos = lineEnd + 1;
  }
  return entries;
}

type GetSessionMessages = (sessionId: string, options?: any) => Promise<unknown[]>;

export interface SessionMessagesRead {
  messages: unknown[];
  /** Where the range read starts in the transcript (TS `fromByte`), for Rust's `compactions_from`. */
  tailStart: number;
}

/**
 * TS `readSessionMessages(sessionId, transcriptPath)`. `transcriptPath` is the session's `.jsonl` as PPM resolves it.
 * Without one, for a small or missing file, or when no boundary bounds the read, the SDK is asked exactly as TS asks.
 */
export async function readSessionMessages(
  getSessionMessages: GetSessionMessages,
  sessionId: string,
  transcriptPath: string | null | undefined,
): Promise<SessionMessagesRead> {
  let file: FileHandle | null = null;
  try {
    if (transcriptPath) file = await open(transcriptPath, "r").catch(() => null);
    const size = file ? await file.stat().then((s) => s.size, () => 0) : 0;
    const fromByte = file && size > TAIL_READ_MIN_BYTES ? await segmentReadStart(file, size) : 0;
    if (!file || fromByte === 0) {
      return { messages: await getSessionMessages(sessionId), tailStart: 0 };
    }
    const entries = await readEntries(file, fromByte, size);
    const messages = await getSessionMessages(sessionId, {
      sessionStore: { load: async () => entries as never, append: async () => {} },
    });
    return { messages, tailStart: fromByte };
  } finally {
    await file?.close().catch(() => {});
  }
}

/** A read that failed because the file vanished for an instant (§2 point 3) is tried once more. */
export async function readSessionMessagesRetrying(
  getSessionMessages: GetSessionMessages,
  sessionId: string,
  transcriptPath: string | null | undefined,
): Promise<SessionMessagesRead> {
  try {
    return await readSessionMessages(getSessionMessages, sessionId, transcriptPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") throw error;
    return readSessionMessages(getSessionMessages, sessionId, transcriptPath);
  }
}
