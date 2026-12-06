/**
 * A voice reply's audio, from text to a file in `uploads/`: the speech process writes a WAV, and
 * where ffmpeg exists it becomes Ogg/Opus (what Telegram's `sendVoice` shows as a voice note, ~110
 * KB per 30 s instead of ~2.6 MB). Without ffmpeg the WAV is kept: PPM's player reads it, and
 * Telegram is skipped (`telegramReady`).
 *
 * The file is named `<8 hex>-voice-reply.{ogg,wav}` directly inside `uploads/`, so it passes
 * `isStoredVoicePath` and plays through the same route and player as a voice message.
 */
import { randomUUID } from "node:crypto";
import { mkdirSync, renameSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { ensureUploadsDir } from "../chat-upload-storage.service.ts";
import { findFfmpegBinary } from "../media-transcode/ffmpeg-capabilities.ts";
import { createLogger } from "../logger.ts";
import { DEFAULT_TTS_MODEL_ID, ttsModelById } from "../text-to-speech/tts-catalog.ts";
import { ttsLibDir, ttsModelDir, ttsTmpDir } from "../text-to-speech/tts-paths.ts";
import { runTtsSynth } from "../text-to-speech/tts-synth-runner.ts";
import { commitExhausted, readSystemCommit } from "../system-commit.ts";

const log = createLogger("voice-reply");

const CONVERT_TIMEOUT_MS = 30_000;
/** ONNX Runtime and the model take ~450 MB while a reply is read. */
export const SYNTH_NEEDS_MB = 600;

export function ffmpegAvailable(): boolean {
  return !!findFfmpegBinary("ffmpeg");
}

/** ffmpeg's arguments for a mono 48 kHz Opus voice note at 32 kbit/s, tuned for speech. */
export function oggOpusArgs(ffmpeg: string, input: string, output: string): string[] {
  return [ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", input,
    "-vn", "-ac", "1", "-ar", "48000", "-c:a", "libopus", "-b:a", "32k", "-application", "voip", output];
}

async function toOggOpus(wavPath: string, oggPath: string): Promise<boolean> {
  const ffmpeg = findFfmpegBinary("ffmpeg");
  if (!ffmpeg) return false;
  let proc;
  try {
    proc = Bun.spawn({ cmd: oggOpusArgs(ffmpeg, wavPath, oggPath), stdin: "ignore", stdout: "ignore", stderr: "pipe", windowsHide: true });
  } catch {
    return false;
  }
  const timer = setTimeout(() => proc.kill(), CONVERT_TIMEOUT_MS);
  const [stderr, code] = await Promise.all([new Response(proc.stderr).text(), proc.exited]);
  clearTimeout(timer);
  if (code !== 0) {
    log.warn(`ffmpeg could not make the voice note: ${stderr.trim().split("\n").slice(-1)[0] || `exit ${code}`}`);
    rmSync(oggPath, { force: true });
    return false;
  }
  return true;
}

export interface VoiceReplyAudio {
  path: string;
  mime: "audio/ogg" | "audio/wav";
  durationSec: number;
  synthMs: number;
  /** How long the first piece took to read, when the run streamed. */
  firstChunkMs?: number;
}

export interface SynthesizeInput {
  text: string;
  lang: string;
  sid: number;
  speed: number;
  steps: number;
  /** Each piece as soon as it is read (16-bit PCM): the reply starts playing before it is all made. */
  onChunk?: (pcm: Uint8Array, sampleRate: number) => void;
}

/**
 * The machine is out of memory now (`commitExhausted`: 2 GB or 5% free), or too short for the ~600 MB
 * a reply takes. Not the memory guard's block floor (10 GB by default): that holds back heavy jobs
 * such as test runs, and a desktop that normally runs with 7-14 GB free would almost never hear a
 * reply under it.
 */
/** The machine has too little memory left for a speech process (~450 MB while it runs). */
export async function memoryTooLow(): Promise<boolean> {
  const commit = await readSystemCommit().catch(() => null);
  return !!commit && (commitExhausted(commit) || commit.freeMB < SYNTH_NEEDS_MB);
}

/**
 * Reads `text` aloud with the installed model and stores the result in `uploads/`. Null (and a log
 * line) when it cannot: not installed, low memory, the speech process failed.
 */
export async function synthesizeVoiceReply(input: SynthesizeInput): Promise<VoiceReplyAudio | null> {
  const model = ttsModelById(DEFAULT_TTS_MODEL_ID)!;
  if (await memoryTooLow()) {
    log.warn("voice reply skipped: the machine is out of memory");
    return null;
  }
  mkdirSync(ttsTmpDir(), { recursive: true });
  const id = randomUUID().slice(0, 8);
  const wav = resolve(ttsTmpDir(), `${id}.wav`);
  try {
    const res = await runTtsSynth({
      libDir: ttsLibDir(), modelDir: ttsModelDir(model.dir), text: input.text, lang: input.lang,
      sid: input.sid, speed: input.speed, steps: input.steps, numThreads: 4, outPath: wav,
      ...(input.onChunk ? { stream: true } : {}),
    }, input.onChunk ? { onChunk: input.onChunk } : {});
    if (!res.ok) {
      log.warn(`voice reply not read: ${res.error}`);
      return null;
    }
    const timing = { durationSec: res.durationSec, synthMs: res.synthMs, ...(res.firstChunkMs !== undefined ? { firstChunkMs: res.firstChunkMs } : {}) };
    const uploads = ensureUploadsDir();
    const ogg = join(uploads, `${id}-voice-reply.ogg`);
    if (await toOggOpus(wav, ogg)) return { path: ogg, mime: "audio/ogg", ...timing };
    const kept = join(uploads, `${id}-voice-reply.wav`);
    renameSync(wav, kept);
    return { path: kept, mime: "audio/wav", ...timing };
  } finally {
    rmSync(wav, { force: true });
  }
}
