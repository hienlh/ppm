/**
 * The relay pipe is a byte stream; each WebSocket message crosses it as one frame with a
 * 4-byte big-endian length in front. This is the only structure the relay knows: what is
 * inside a frame (handshake, sealed payload) is the service's and the viewer's business.
 */

export const LENGTH_PREFIX_BYTES = 4;

/** One frame as it goes onto the pipe: length prefix followed by the bytes, in one buffer. */
export function encodeLengthPrefixedFrame(payload: Uint8Array): Uint8Array {
  const out = new Uint8Array(LENGTH_PREFIX_BYTES + payload.byteLength);
  new DataView(out.buffer).setUint32(0, payload.byteLength, false);
  out.set(payload, LENGTH_PREFIX_BYTES);
  return out;
}

export class FrameTooLargeError extends Error {
  constructor(readonly length: number, readonly max: number) {
    super(`frame of ${length} bytes is over the ${max}-byte limit`);
  }
}

/**
 * Reassembles frames from pipe reads, which split and join them at arbitrary points. Chunks
 * are kept as a list and joined once per frame, so a 4 MB frame arriving in 64 KB reads is
 * not copied over and over. Every frame handed out is its own copy: the read buffers it came
 * from are reused by the stream.
 */
export class LengthPrefixedFrameDecoder {
  private chunks: Uint8Array[] = [];
  private buffered = 0;
  /** Length of the frame being collected, once its prefix has arrived. */
  private pending: number | null = null;

  constructor(private readonly maxFrameBytes: number) {}

  /** Bytes held while waiting for the rest of a frame. */
  get bufferedBytes(): number {
    return this.buffered;
  }

  /** Feeds one read; returns the frames it completed. Throws `FrameTooLargeError` on a bad prefix. */
  push(chunk: Uint8Array): Uint8Array[] {
    if (chunk.byteLength > 0) {
      this.chunks.push(chunk);
      this.buffered += chunk.byteLength;
    }
    const frames: Uint8Array[] = [];
    for (;;) {
      if (this.pending === null) {
        if (this.buffered < LENGTH_PREFIX_BYTES) break;
        const head = this.take(LENGTH_PREFIX_BYTES);
        const length = new DataView(head.buffer, head.byteOffset, LENGTH_PREFIX_BYTES).getUint32(0, false);
        if (length > this.maxFrameBytes) throw new FrameTooLargeError(length, this.maxFrameBytes);
        this.pending = length;
      }
      if (this.buffered < this.pending) break;
      frames.push(this.take(this.pending));
      this.pending = null;
    }
    return frames;
  }

  /** Removes exactly `n` buffered bytes from the front, as a fresh copy. */
  private take(n: number): Uint8Array {
    const out = new Uint8Array(n);
    let filled = 0;
    while (filled < n) {
      const head = this.chunks[0]!;
      const want = n - filled;
      if (head.byteLength <= want) {
        out.set(head, filled);
        filled += head.byteLength;
        this.chunks.shift();
      } else {
        out.set(head.subarray(0, want), filled);
        this.chunks[0] = head.subarray(want);
        filled += want;
      }
    }
    this.buffered -= n;
    return out;
  }
}
