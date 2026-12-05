// The SDK host's wire format (docs/design/sdk-host.md §2): one JSON object per `\n`-terminated line. A frame whose
// UTF-8 JSON is over PIECE bytes travels as `frag` lines carrying base64 slices of its bytes, and fragments of
// different stream keys interleave one line at a time. ppm-sdk-host/src/frames.rs is the Rust half of the same rules.

/** Bytes of a frame per fragment. */
export const PIECE = 3 * 1024 * 1024;
/** Longest line either side accepts. A fragment line is PIECE * 4/3 + its envelope; an unfragmented one ≤ PIECE. */
export const MAX_LINE = 8 * 1024 * 1024;
/** A reassembled frame must be shorter than this (1 GiB − 1 bytes at most). */
export const MAX_FRAME = 1024 * 1024 * 1024;

export class ProtocolError extends Error {}

/** Splits a byte stream into lines, refusing one longer than MAX_LINE before it is buffered whole. */
export class LineReader {
  private parts: Buffer[] = [];
  private size = 0;

  /** Every complete line in `chunk` (without its `\n`), in order. */
  push(chunk: Buffer): Buffer[] {
    const lines: Buffer[] = [];
    let start = 0;
    for (;;) {
      const nl = chunk.indexOf(10, start);
      if (nl < 0) break;
      const piece = chunk.subarray(start, nl);
      if (this.size + piece.length > MAX_LINE) throw new ProtocolError(`line over ${MAX_LINE} bytes`);
      lines.push(this.size ? Buffer.concat([...this.parts, piece]) : Buffer.from(piece));
      this.parts = [];
      this.size = 0;
      start = nl + 1;
    }
    if (start < chunk.length) {
      const rest = chunk.subarray(start);
      if (this.size + rest.length > MAX_LINE) throw new ProtocolError(`line over ${MAX_LINE} bytes`);
      this.parts.push(Buffer.from(rest));
      this.size += rest.length;
    }
    return lines;
  }
}

export type Received = { frame: any } | { tooLarge: string } | null;

/** Joins `frag` lines back into frames. One buffer per fragment id; bytes are joined before any text decoding. */
export class Reassembler {
  private open = new Map<number, { k: string; parts: Buffer[]; size: number; over: boolean }>();

  constructor(private limit = MAX_FRAME) {}

  push(line: Buffer): Received {
    const obj = JSON.parse(line.toString("utf8"));
    if (obj?.t !== "frag") return { frame: obj };
    const f = Number(obj.f);
    let entry = this.open.get(f);
    if (!entry) {
      entry = { k: String(obj.k ?? ""), parts: [], size: 0, over: false };
      this.open.set(f, entry);
    }
    let result: Received = null;
    if (!entry.over) {
      const bytes = Buffer.from(String(obj.data ?? ""), "base64");
      if (entry.size + bytes.length >= this.limit) {
        entry.over = true;
        entry.parts = [];
        result = { tooLarge: entry.k };
      } else {
        entry.parts.push(bytes);
        entry.size += bytes.length;
      }
    }
    if (obj.last) {
      this.open.delete(f);
      if (!entry.over) result = { frame: JSON.parse(Buffer.concat(entry.parts, entry.size).toString("utf8")) };
    }
    return result;
  }
}

/** The lines of one frame: itself, or its fragments made lazily so a 1 GiB frame is never base64'd at once. */
function* frameLines(bytes: Uint8Array, key: string, f: () => number): Generator<Buffer> {
  if (bytes.length <= PIECE) {
    yield Buffer.concat([bytes, NL]);
    return;
  }
  const id = f();
  const buf = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const head = `{"t":"frag","f":${id},"k":${JSON.stringify(key)},`;
  for (let off = 0; off < buf.length; off += PIECE) {
    const end = Math.min(off + PIECE, buf.length);
    const last = end === buf.length;
    yield Buffer.from(`${head}"last":${last},"data":"${buf.subarray(off, end).toString("base64")}"}\n`, "utf8");
  }
}

const NL = Buffer.from("\n");

/**
 * One writer for a whole pipe. Frames queue per stream key; the writer takes turns between keys one line at a time,
 * so a small frame waits behind at most one fragment line, and a key's frames go out in the order they were sent.
 */
export class FrameWriter {
  private queues = new Map<string, { lines: Generator<Buffer>; small: boolean }[]>();
  private order: string[] = [];
  private turn = 0;
  private pumping = false;
  private nextF = 1;
  private idle: (() => void)[] = [];

  constructor(
    private sink: (line: Buffer) => Promise<void>,
    private limit = MAX_FRAME,
  ) {}

  /** Queues a frame. False (and nothing sent) when it is MAX_FRAME bytes or more. */
  send(frame: unknown, key: string): boolean {
    return this.sendBytes(Buffer.from(JSON.stringify(frame), "utf8"), key);
  }

  /** Queues a frame already encoded to UTF-8 JSON (a Worker hands its answers over this way). */
  sendBytes(bytes: Uint8Array, key: string): boolean {
    if (bytes.length >= this.limit) return false;
    let queue = this.queues.get(key);
    if (!queue) {
      queue = [];
      this.queues.set(key, queue);
      this.order.push(key);
    }
    queue.push({ lines: frameLines(bytes, key, () => this.nextF++), small: bytes.length <= PIECE });
    if (!this.pumping) {
      this.pumping = true;
      void this.pump();
    }
    return true;
  }

  /** Resolves once everything queued so far has been written. */
  flushed(): Promise<void> {
    return this.pumping ? new Promise((done) => this.idle.push(done)) : Promise.resolve();
  }

  /**
   * One turn per key: the next fragment of a large frame, or as many of the key's queued single-line frames as fit in
   * one PIECE, so a key's Nth small frame waits behind one fragment of another key, not N (review a35c4c05, b).
   */
  private async pump(): Promise<void> {
    try {
      while (this.order.length) {
        if (this.turn >= this.order.length) this.turn = 0;
        const key = this.order[this.turn];
        const queue = this.queues.get(key)!;
        let round = 0;
        while (queue.length) {
          const front = queue[0];
          if (round > 0 && (!front.small || round >= PIECE)) break;
          const next = front.lines.next();
          if (next.done) {
            queue.shift();
            continue;
          }
          await this.sink(next.value);
          round += next.value.length;
          if (!front.small) break;
        }
        if (!queue.length) {
          this.queues.delete(key);
          this.order.splice(this.turn, 1);
        } else this.turn++;
      }
    } finally {
      // In the same step that saw the queues empty, so a frame sent a microtask later starts a pump of its own. Cleared in
      // a `.finally()` on the pump's promise, a few microtasks later, it left a frame sent in between queued with no pump
      // running until the next frame (an answer to `query.close`, sent right after the CLI's `exit` event, waited for
      // Rust's 10 s ping: docs/design/sdk-host-perf.md).
      this.pumping = false;
      for (const done of this.idle.splice(0)) done();
    }
  }
}

/** The stream key a frame travels under: one query's frames share `q:<id>`, an answer has its own `id:<n>`. */
export function streamKey(frame: { t?: string; q?: string; id?: unknown; args?: { q?: string } }): string {
  if (frame.t === "res") return `id:${frame.id}`;
  const q = frame.q ?? frame.args?.q;
  return q ? `q:${q}` : "ctl";
}
