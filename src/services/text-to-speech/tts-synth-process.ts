/**
 * One reply's speech, as a process of its own: `<bin> __tts_synth__` (compiled) or
 * `bun run tts-synth-process.ts __tts_synth__` (source), spawned once per reply by
 * `tts-synth-runner.ts`. It reads one {@link TtsSynthRequest} as JSON from stdin, loads the model,
 * writes a WAV, prints one {@link TtsSynthResponse} line and exits. A streaming request also prints
 * each piece as soon as the model has read it ({@link TtsSynthChunkLine}), before that last line.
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

/** Writes one line to stdout now: during the native call no event loop runs to flush a stream. */
function printLine(line: string): void {
  const buf = Buffer.from(`${line}\n`, "utf8");
  let at = 0;
  while (at < buf.length) at += writeSync(1, buf, at, buf.length - at);
}

export async function runSynth(req: TtsSynthRequest, print: (line: string) => void = printLine): Promise<TtsSynthResponse> {
  const t0 = performance.now();
  const paths = Object.fromEntries(
    Object.entries(SUPERTONIC_MODEL_FILES).map(([k, file]) => [k, join(req.modelDir, file)]),
  ) as Record<keyof typeof SUPERTONIC_MODEL_FILES, string>;
  const tts = await openSupertonic(req.libDir, { paths, numThreads: req.numThreads, provider: req.provider ?? "cpu", silenceScale: SILENCE_SCALE });
  try {
    if (req.sid < 0 || req.sid >= tts.numSpeakers) return { ok: false, error: `voice ${req.sid} is not one of the model's ${tts.numSpeakers}` };
    const t1 = performance.now();
    const pieces: Float32Array[] = [];
    let firstChunkMs: number | undefined;
    const extra = JSON.stringify({ lang: req.lang, max_len: req.maxChunkChars ?? STREAM_MAX_CHUNK_CHARS });
    const { sampleRate } = tts.generate(req.text, {
      sid: req.sid, speed: req.speed, numSteps: req.steps, extra, silenceScale: SILENCE_SCALE,
    }, (samples) => {
      const piece = tightenPauses(samples, tts.sampleRate, { edgeSec: CHUNK_EDGE_SEC });
      if (piece.length === 0) return;
      pieces.push(piece);
      const atMs = Math.round(performance.now() - t1);
      firstChunkMs ??= atMs;
      if (req.stream) {
        const line: TtsSynthChunkLine = { chunk: Buffer.from(pcm16(piece)).toString("base64"), sr: tts.sampleRate, atMs };
        print(JSON.stringify(line));
      }
    });
    const t2 = performance.now();
    const total = pieces.reduce((n, p) => n + p.length, 0);
    if (total === 0) return { ok: false, error: "the model produced no audio" };
    const all = new Float32Array(total);
    let at = 0;
    for (const p of pieces) { all.set(p, at); at += p.length; }
    const rate = sampleRate || tts.sampleRate;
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
