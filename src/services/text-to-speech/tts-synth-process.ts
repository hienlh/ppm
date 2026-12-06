/**
 * One reply's speech, as a process of its own: `<bin> __tts_synth__` (compiled) or
 * `bun run tts-synth-process.ts __tts_synth__` (source), spawned once per reply by
 * `tts-synth-runner.ts`. It reads one {@link TtsSynthRequest} as JSON from stdin, loads the model,
 * writes a WAV, prints one {@link TtsSynthResponse} line and exits.
 *
 * A process per reply rather than one kept warm, because a kept one is slower: measured on an
 * i7-14700KF, the first generation in a process took 8.5 s for 37.6 s of speech and every later
 * one 12.7 s (any thread count, 2 to 8), while loading the model costs 0.5-0.8 s. Exiting also
 * hands back the ~450 MB the model and ONNX Runtime hold. The work never runs on the server's
 * thread either way: one reply is seconds of CPU.
 *
 * Nothing here may reach the config store or the database: the request arrives resolved.
 */
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { encodeWav16, openSupertonic } from "./sherpa-onnx-ffi.ts";
import { tightenPauses } from "./speech-pauses.ts";
import { SUPERTONIC_MODEL_FILES, type TtsSynthRequest, type TtsSynthResponse } from "./tts-synth-protocol.ts";

/** Supertonic's own pause between sentences, the CLI's default. */
const SILENCE_SCALE = 0.2;

export async function runSynth(req: TtsSynthRequest): Promise<TtsSynthResponse> {
  const t0 = performance.now();
  const paths = Object.fromEntries(
    Object.entries(SUPERTONIC_MODEL_FILES).map(([k, file]) => [k, join(req.modelDir, file)]),
  ) as Record<keyof typeof SUPERTONIC_MODEL_FILES, string>;
  const tts = await openSupertonic(req.libDir, { paths, numThreads: req.numThreads, provider: "cpu", silenceScale: SILENCE_SCALE });
  try {
    if (req.sid < 0 || req.sid >= tts.numSpeakers) return { ok: false, error: `voice ${req.sid} is not one of the model's ${tts.numSpeakers}` };
    const t1 = performance.now();
    const { samples, sampleRate } = tts.generate(req.text, {
      sid: req.sid, speed: req.speed, numSteps: req.steps, extra: JSON.stringify({ lang: req.lang }), silenceScale: SILENCE_SCALE,
    });
    const t2 = performance.now();
    if (samples.length === 0) return { ok: false, error: "the model produced no audio" };
    // The model leaves 1-3 s of silence after most commas and full stops: what made replies halt.
    const spoken = tightenPauses(samples, sampleRate);
    writeFileSync(req.outPath, encodeWav16(spoken, sampleRate));
    return { ok: true, durationSec: spoken.length / sampleRate, sampleRate, loadMs: Math.round(t1 - t0), synthMs: Math.round(t2 - t1) };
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
  process.stdout.write(`${JSON.stringify(res)}\n`);
  process.exit(res.ok ? 0 : 1);
}

if (process.argv.includes("__tts_synth__")) await main();
