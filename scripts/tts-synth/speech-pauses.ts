/**
 * Shortens the long silences Supertonic leaves in its own output. Measured on a four-sentence
 * Vietnamese answer, 10.4 s of the 25.4 s it made was silence: 1.1-2.7 s after almost every comma
 * and full stop, which is what made a reply sound halting. `silence_scale` does not change them
 * (the length stayed 25.4 s from 0.1 to 0.4), so they are trimmed here, after generation.
 *
 * Works on 10 ms frames: a run of frames whose RMS stays under `threshold` and lasts longer than
 * `maxPauseSec` is cut down to `keepSec`, taken from the middle of the run so both edges of the
 * speech around it keep their natural fade. Silence at the very start and end is cut to `edgeSec`.
 */

export interface PauseOptions {
  /** RMS below which a frame counts as silent (0.018 ≈ -35 dBFS). */
  threshold?: number;
  /** A silence longer than this is shortened. */
  maxPauseSec?: number;
  /** What a shortened silence keeps. */
  keepSec?: number;
  /** What is kept of the silence before the first sound and after the last. */
  edgeSec?: number;
}

/**
 * Chosen by ear and by measurement on the same answer: cutting at 0.5 s took its silence from
 * 10.4 s to 3.3 s (25.4 s → 18.2 s) with every word still there; cutting harder (0.25 s) ran
 * clauses into each other.
 */
export const DEFAULT_PAUSES: Required<PauseOptions> = { threshold: 0.018, maxPauseSec: 0.5, keepSec: 0.4, edgeSec: 0.1 };

export function tightenPauses(samples: Float32Array, sampleRate: number, opts: PauseOptions = {}): Float32Array {
  const o = { ...DEFAULT_PAUSES, ...opts };
  const frame = Math.max(1, Math.round(sampleRate / 100));
  const frames = Math.ceil(samples.length / frame);
  if (frames === 0) return samples;
  const silent = new Uint8Array(frames);
  for (let f = 0; f < frames; f++) {
    let sum = 0;
    const start = f * frame, end = Math.min(samples.length, start + frame);
    for (let i = start; i < end; i++) sum += samples[i]! * samples[i]!;
    silent[f] = Math.sqrt(sum / Math.max(1, end - start)) < o.threshold ? 1 : 0;
  }
  const keepFrames = Math.round(o.keepSec * 100);
  const maxFrames = Math.round(o.maxPauseSec * 100);
  const edgeFrames = Math.round(o.edgeSec * 100);

  // Frame ranges to keep, in order.
  const keep: Array<[number, number]> = [];
  let f = 0;
  while (f < frames) {
    let g = f;
    while (g < frames && silent[g] === silent[f]) g++;
    const len = g - f;
    if (!silent[f]) keep.push([f, g]);
    else if (f === 0) keep.push([g - Math.min(len, edgeFrames), g]);
    else if (g === frames) keep.push([f, f + Math.min(len, edgeFrames)]);
    else if (len > maxFrames) {
      // Never more than the run itself, or the window would reach into the speech either side.
      const k = Math.min(keepFrames, len);
      const start = f + Math.floor((len - k) / 2);
      keep.push([start, start + k]);
    } else keep.push([f, g]);
    f = g;
  }

  let total = 0;
  for (const [a, b] of keep) total += Math.min(samples.length, b * frame) - a * frame;
  if (total >= samples.length) return samples;
  const out = new Float32Array(total);
  let at = 0;
  for (const [a, b] of keep) {
    const piece = samples.subarray(a * frame, Math.min(samples.length, b * frame));
    out.set(piece, at);
    at += piece.length;
  }
  return out;
}
