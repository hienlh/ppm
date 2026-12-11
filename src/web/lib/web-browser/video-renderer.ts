/**
 * Draws the browser's H.264 access units onto a canvas with WebCodecs (ppm/90 D). Each unit is
 * acknowledged once its picture is drawn, or at once when it cannot be decoded, and that
 * acknowledgement is what lets the server send the next one, as with JPEG (`frame-renderer.ts`).
 *
 * Unlike a JPEG, a delta unit is useless without the ones before it: a decoder that has seen no key
 * unit skips (and acks) deltas, and one that fails is rebuilt and asks the server for a key unit.
 *
 * WebCodecs exists only in a secure context (HTTPS or localhost); `videoDecodingAvailable` is what
 * decides whether a viewer asks for video at all, so a LAN viewer on plain HTTP keeps JPEG.
 */
import type { VideoFrame as UnitFrame } from "../../../shared/web-browser-binary-frames";

export function videoDecodingAvailable(): boolean {
  return typeof window !== "undefined" && window.isSecureContext && typeof VideoDecoder !== "undefined";
}

export interface VideoRendererHooks {
  ack(seq: number): void;
  /** The decoder failed and was rebuilt: the server should send a key unit. */
  wantKey(): void;
  /** This browser cannot decode the stream at all: go back to JPEG. */
  unsupported(reason: string): void;
}

type DecoderLike = Pick<VideoDecoder, "configure" | "decode" | "close" | "state">;
export type DecoderFactory = (init: VideoDecoderInit) => DecoderLike;

export class VideoRenderer {
  private decoder: DecoderLike | null = null;
  private codec: string | null = null;
  private seenKey = false;
  /** Units given to the decoder and not yet drawn, oldest first, by the timestamp each was given. */
  private pending: { ts: number; seq: number }[] = [];
  private canvas: HTMLCanvasElement | null = null;
  private ctx: CanvasRenderingContext2D | null = null;
  private timestamp = 0;
  /** Pictures drawn; read by tests and the stats line. */
  drawn = 0;

  constructor(
    private readonly hooks: VideoRendererHooks,
    private readonly makeDecoder: DecoderFactory = (init) => new VideoDecoder(init),
  ) {}

  attach(canvas: HTMLCanvasElement | null): void {
    this.canvas = canvas;
    this.ctx = null;
  }

  /** A new stream (`video.config`): a fresh decoder that waits for a key unit. */
  configure(codec: string): void {
    this.codec = codec;
    this.rebuild();
  }

  push(unit: UnitFrame): void {
    const decoder = this.decoder;
    if (!decoder || decoder.state !== "configured" || (!this.seenKey && !unit.isKey)) {
      this.hooks.ack(unit.seq);
      return;
    }
    if (unit.isKey) this.seenKey = true;
    const ts = (this.timestamp += 16_667);
    this.pending.push({ ts, seq: unit.seq });
    try {
      decoder.decode(new EncodedVideoChunk({ type: unit.isKey ? "key" : "delta", timestamp: ts, data: unit.payload }));
    } catch (e) {
      this.broken((e as Error)?.message ?? String(e));
    }
  }

  /** Back to JPEG: units still on the way are acked, or the server would count them in flight for good. */
  close(): void {
    this.codec = null;
    this.dropDecoder();
    this.ackPending();
  }

  private rebuild(): void {
    this.dropDecoder();
    this.ackPending();
    const codec = this.codec;
    if (!codec) return;
    this.seenKey = false;
    let decoder: DecoderLike;
    try {
      decoder = this.makeDecoder({
        output: (frame) => this.draw(frame),
        error: (e) => { if (this.decoder === decoder) this.broken(e.message); },
      });
      // No `description`: the units are Annex-B with SPS/PPS in front of each key unit.
      decoder.configure({ codec, optimizeForLatency: true });
    } catch (e) {
      this.decoder = null;
      this.hooks.unsupported(`${codec}: ${(e as Error)?.message ?? e}`);
      return;
    }
    this.decoder = decoder;
  }

  private draw(frame: VideoFrame): void {
    // A frame acks its own unit and any older one that gave no picture, so a unit the decoder
    // dropped cannot leave every later ack one behind.
    const done: number[] = [];
    while (this.pending.length && this.pending[0]!.ts <= frame.timestamp) done.push(this.pending.shift()!.seq);
    const canvas = this.canvas;
    if (canvas) {
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
        this.ctx = null;
      }
      this.ctx ??= canvas.getContext("2d");
      this.ctx?.drawImage(frame, 0, 0);
      this.drawn++;
    }
    frame.close();
    for (const seq of done) this.hooks.ack(seq);
  }

  private broken(_reason: string): void {
    this.rebuild();
    this.hooks.wantKey();
  }

  private ackPending(): void {
    const seqs = this.pending;
    this.pending = [];
    for (const { seq } of seqs) this.hooks.ack(seq);
  }

  private dropDecoder(): void {
    const d = this.decoder;
    this.decoder = null;
    if (d && d.state !== "closed") {
      try { d.close(); } catch { /* discarded either way */ }
    }
  }
}

const VIDEO_PREF_KEY = "ppm.webBrowser.video";

/** This device's choice in Settings → Web browser: video when available (default) or JPEG only. */
export function videoPreferred(): boolean {
  try { return localStorage.getItem(VIDEO_PREF_KEY) !== "off"; } catch { return true; }
}

export function setVideoPreferred(on: boolean): void {
  try {
    if (on) localStorage.removeItem(VIDEO_PREF_KEY);
    else localStorage.setItem(VIDEO_PREF_KEY, "off");
  } catch { /* private mode: stays on */ }
}
