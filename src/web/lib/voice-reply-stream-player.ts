/**
 * Plays a reply while it is still being read on the host: each piece (16-bit PCM) is scheduled on
 * one Web Audio clock to start exactly where the last one ends, so pieces join with no gap. They
 * join in silence too (the host trims every piece to the same short edge), so there is no click at
 * a seam either. A piece that arrives late, after the last one finished, starts a moment after it
 * lands rather than in the past.
 *
 * The page has one AudioContext, resumed inside a tap (Send, the mic, Listen): a phone browser lets
 * it make sound only after that. `primeStreamAudio` is that tap's part.
 */

let ctx: AudioContext | null = null;

/** Lead before the first piece: enough for the browser to start the source cleanly. */
const START_LEAD_SEC = 0.06;

function audioContext(): AudioContext | null {
  if (ctx) return ctx;
  const Ctor = typeof window !== "undefined"
    ? (window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext)
    : undefined;
  if (!Ctor) return null;
  ctx = new Ctor();
  return ctx;
}

/** From inside a tap: resumes the page's AudioContext and plays one silent sample (what iOS wants). */
export function primeStreamAudio(): void {
  // iOS mutes Web Audio while the ring/silent switch is on (an <audio> element it does not), unless
  // the page says its sound is playback: a spoken reply is something the user asked to hear.
  try {
    const session = (navigator as unknown as { audioSession?: { type: string } }).audioSession;
    if (session && session.type !== "playback") session.type = "playback";
  } catch { /* no Audio Session API here */ }
  const c = audioContext();
  if (!c) return;
  void c.resume().catch(() => {});
  try {
    const silent = c.createBuffer(1, 1, c.sampleRate);
    const src = c.createBufferSource();
    src.buffer = silent;
    src.connect(c.destination);
    src.start();
  } catch { /* nothing to unlock */ }
}

/** Whether the page may make sound now (the AudioContext runs), after trying to resume it. */
export async function streamAudioAllowed(): Promise<boolean> {
  const c = audioContext();
  if (!c) return false;
  if (c.state !== "running") {
    try { await Promise.race([c.resume(), new Promise((r) => setTimeout(r, 300))]); } catch { /* refused */ }
  }
  return c.state === "running";
}

/**
 * Pause and Resume of a reply playing as it is made: the page's one clock stops, so every piece
 * already scheduled waits, and one arriving meanwhile is scheduled after them.
 */
export function suspendStreamAudio(): void {
  void ctx?.suspend().catch(() => {});
}
export function resumeStreamAudio(): void {
  void ctx?.resume().catch(() => {});
}

/** 16-bit little-endian PCM to float samples. */
export function pcm16ToFloat(bytes: Uint8Array): Float32Array<ArrayBuffer> {
  const n = Math.floor(bytes.length / 2);
  const out = new Float32Array(new ArrayBuffer(n * 4));
  const v = new DataView(bytes.buffer, bytes.byteOffset, n * 2);
  for (let i = 0; i < n; i++) out[i] = v.getInt16(i * 2, true) / 0x8000;
  return out;
}

/**
 * When the next piece starts: right where the last one ends, or a moment from now if that moment
 * has already passed (a late piece) or nothing has played yet.
 */
export function nextStartTime(now: number, lastEnd: number | null, lead = START_LEAD_SEC): number {
  return lastEnd === null || lastEnd < now + 0.005 ? now + lead : lastEnd;
}

export class StreamPlayback {
  private lastEnd: number | null = null;
  private sources = new Set<AudioBufferSourceNode>();
  private finished = false;
  private stopped = false;

  /** `onEnd` runs once the last piece has played after `finish()`, or after `stop()`. */
  constructor(private readonly onEnd: () => void) {}

  /** Schedules one piece. False when there is no AudioContext to play it on. */
  push(pcm: Uint8Array, sampleRate: number): boolean {
    const c = audioContext();
    if (!c || this.stopped) return false;
    const samples = pcm16ToFloat(pcm);
    if (samples.length === 0) return true;
    const buffer = c.createBuffer(1, samples.length, sampleRate);
    buffer.copyToChannel(samples, 0);
    const src = c.createBufferSource();
    src.buffer = buffer;
    src.connect(c.destination);
    const at = nextStartTime(c.currentTime, this.lastEnd);
    src.start(at);
    this.lastEnd = at + buffer.duration;
    this.sources.add(src);
    src.onended = () => {
      this.sources.delete(src);
      if (this.finished && this.sources.size === 0) this.end();
    };
    return true;
  }

  /** No more pieces will come: end once what is scheduled has played. */
  finish(): void {
    this.finished = true;
    if (this.sources.size === 0) this.end();
  }

  stop(): void {
    this.stopped = true;
    for (const s of this.sources) { try { s.stop(); } catch { /* already stopped */ } }
    this.sources.clear();
    this.end();
  }

  private ended = false;
  private end(): void {
    if (this.ended) return;
    this.ended = true;
    this.onEnd();
  }
}
