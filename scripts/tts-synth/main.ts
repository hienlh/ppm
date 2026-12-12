/**
 * One reply's speech, as a process of its own: `bun <app>/scripts/tts-synth/main.js __tts_synth__`,
 * spawned once per reply by the server (`ppm-server/src/speech/tts/runner.rs`). It reads one
 * {@link TtsSynthRequest} as JSON from stdin, loads the model, writes a WAV, prints one
 * {@link TtsSynthResponse} line and exits. A streaming request also prints each piece as soon as
 * the model has read it ({@link TtsSynthChunkLine}), before that last line. Ported unchanged from
 * TS `src/services/text-to-speech/tts-synth-process.ts` with the four files beside it.
 *
 * A process per reply rather than one kept warm, because a kept one is slower: measured on an
 * i7-14700KF, the first generation in a process took 8.5 s for 37.6 s of speech and every later
 * one 12.7 s (any thread count, 2 to 8), while loading the model costs 0.5-0.8 s. Exiting also
 * hands back the ~450 MB the model and ONNX Runtime hold. The work never runs on the server's
 * thread either way: one reply is seconds of CPU.
 *
 * The pieces come from one `generate` call (Supertonic reads up to `max_len` characters at a time
 * and reports each piece through the progress callback), never one call per sentence: later calls
 * in a process are the slow ones above. Each piece has its long silences cut and its edges trimmed
 * to {@link CHUNK_EDGE_SEC}, so pieces played back to back meet at a natural pause, with no gap and
 * no click (they meet in silence). The WAV is those same pieces, so the stored reply sounds exactly
 * like the one that played as it was made.
 *
 * Nothing here may reach the config store or the database: the request arrives resolved.
 */
import { writeFileSync, writeSync } from "node:fs";
import { join } from "node:path";
import { encodeWav16, openSupertonic } from "./sherpa-onnx-ffi.ts";
import { tightenPauses } from "./speech-pauses.ts";
import {
  CHUNK_EDGE_SEC, STREAM_MAX_CHUNK_CHARS, SUPERTONIC_MODEL_FILES, pcm16,
  type TtsSynthChunkLine, type TtsSynthRequest, type TtsSynthResponse,
} from "./tts-synth-protocol.ts";

/** Supertonic's own pause between sentences, the CLI's default (Supertonic reads none of it). */
const SILENCE_SCALE = 0.2;

/**
 * Writes one line to stdout now: during the native call no event loop runs to flush a stream. A
 * full pipe (EAGAIN on a non-blocking fd, or a write that takes nothing) waits a moment and tries
 * again, never loops hot; anything else is a broken pipe, and throws.
 */
function printLine(line: string): void {
  const buf = Buffer.from(`${line}\n`, "utf8");
  let at = 0;
  let stalls = 0;
  while (at < buf.length) {
    let n = 0;
    try {
      n = writeSync(1, buf, at, buf.length - at);
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EAGAIN") throw e;
    }
    if (n > 0) { at += n; stalls = 0; continue; }
    if (++stalls > 2000) throw new Error("stdout stayed full for 10 s");
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);
  }
}

export async function runSynth(req: TtsSynthRequest, print: (line: string) => void = printLine): Promise<TtsSynthResponse> {
  const t0 = performance.now();
  const paths = Object.fromEntries(
    Object.entries(SUPERTONIC_MODEL_FILES).map(([k, file]) => [k, join(req.modelDir, file)]),
  ) as Record<keyof typeof SUPERTONIC_MODEL_FILES, string>;
  const tts = await openSupertonic(req.libDir, { paths, numThreads: req.numThreads, provider: "cpu", silenceScale: SILENCE_SCALE });
  try {
    if (req.sid < 0 || req.sid >= tts.numSpeakers) return { ok: false, error: `voice ${req.sid} is not one of the model's ${tts.numSpeakers}` };
    const t1 = performance.now();
    const pieces: Float32Array[] = [];
    let firstChunkMs: number | undefined;
    // Short pieces only where they buy something: a streamed reply's first sentence. Everything
    // else (Settings' Listen sample, the install's self-test) reads as Supertonic does by default.
    const maxLen = req.maxChunkChars ?? (req.stream ? STREAM_MAX_CHUNK_CHARS : undefined);
    const extra = JSON.stringify({ lang: req.lang, ...(maxLen ? { max_len: maxLen } : {}) });
    // A failure inside the native callback must not vanish into the library: it stops the reading
    // (the callback answers 0) and is thrown once the call is back, so a cut-off reply is never
    // stored as a whole one.
    let pieceError: unknown;
    const generated = tts.generate(req.text, {
      sid: req.sid, speed: req.speed, numSteps: req.steps, extra, silenceScale: SILENCE_SCALE,
    }, (samples) => {
      if (pieceError) return false;
      try {
        const piece = tightenPauses(samples, tts.sampleRate, { edgeSec: CHUNK_EDGE_SEC });
        if (piece.length === 0) return true;
        pieces.push(piece);
        const atMs = Math.round(performance.now() - t1);
        firstChunkMs ??= atMs;
        if (req.stream) {
          const line: TtsSynthChunkLine = { chunk: Buffer.from(pcm16(piece)).toString("base64"), sr: tts.sampleRate, atMs };
          print(JSON.stringify(line));
        }
        return true;
      } catch (e) {
        pieceError = e;
        return false;
      }
    });
    if (pieceError) throw pieceError;
    const t2 = performance.now();
    // No piece reported (a sherpa-onnx that does not call back): the whole result, cut as before.
    if (pieces.length === 0 && generated.samples.length > 0) pieces.push(tightenPauses(generated.samples, generated.sampleRate || tts.sampleRate));
    const total = pieces.reduce((n, p) => n + p.length, 0);
    if (total === 0) return { ok: false, error: "the model produced no audio" };
    const all = new Float32Array(total);
    let at = 0;
    for (const p of pieces) { all.set(p, at); at += p.length; }
    const rate = generated.sampleRate || tts.sampleRate;
    writeFileSync(req.outPath, encodeWav16(all, rate));
    return {
      ok: true, durationSec: total / rate, sampleRate: rate, loadMs: Math.round(t1 - t0), synthMs: Math.round(t2 - t1),
      ...(firstChunkMs !== undefined ? { firstChunkMs } : {}),
    };
  } finally {
    tts.destroy();
  }
}

async function main(): Promise<void> {
  let res: TtsSynthResponse;
  try {
    const req = JSON.parse(await Bun.stdin.text()) as TtsSynthRequest;
    res = await runSynth(req);
  } catch (e) {
    res = { ok: false, error: (e as Error)?.message ?? String(e) };
  }
  printLine(JSON.stringify(res));
  process.exit(res.ok ? 0 : 1);
}

if (process.argv.includes("__tts_synth__")) await main();
