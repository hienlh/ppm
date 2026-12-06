/**
 * Runs one speech job in its own process (`tts-synth-process.ts`), one job at a time across the
 * server. The process loads the library, reads the text, writes a WAV and exits — see that file
 * for why a process per job is faster than one kept warm.
 *
 * The library's own dependencies (ONNX Runtime) sit beside it, and an OS looks for them in its
 * search path rather than next to the library, so the child gets the library folder at the front
 * of `PATH` (Windows), `LD_LIBRARY_PATH` (Linux) or `DYLD_LIBRARY_PATH` (macOS), and as its cwd.
 */
import { resolve } from "node:path";
import { isCompiledBinary } from "../autostart-generator.ts";
import { createLogger } from "../logger.ts";
import { TTS_SYNTH_SENTINEL, type TtsSynthChunkLine, type TtsSynthRequest, type TtsSynthResponse } from "./tts-synth-protocol.ts";

const log = createLogger("tts");

/** Longest a job may take. 60 s of speech at steps 8 is ~15 s on a desktop CPU; a slow laptop gets room. */
export const SYNTH_TIMEOUT_MS = 90_000;

/** The command line of a speech process: the binary itself when compiled, `bun run` from source. */
export function ttsSynthCommand(compiled: boolean = isCompiledBinary()): string[] {
  return compiled
    ? [process.execPath, TTS_SYNTH_SENTINEL]
    : [process.execPath, "run", resolve(import.meta.dir, "tts-synth-process.ts"), TTS_SYNTH_SENTINEL];
}

/** The child's environment: the library folder first in the platform's library search path. */
export function ttsSynthEnv(
  libDir: string, base: NodeJS.ProcessEnv = process.env, platform: NodeJS.Platform = process.platform,
): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(base)) if (v !== undefined) env[k] = v;
  const sep = platform === "win32" ? ";" : ":";
  const key = platform === "win32" ? (Object.keys(env).find((k) => k.toUpperCase() === "PATH") ?? "PATH")
    : platform === "darwin" ? "DYLD_LIBRARY_PATH" : "LD_LIBRARY_PATH";
  env[key] = env[key] ? `${libDir}${sep}${env[key]}` : libDir;
  return env;
}

export interface SynthRunOptions {
  command?: string[];
  timeoutMs?: number;
  /** A streaming request's pieces, as each is read: 16-bit PCM at `sampleRate`. */
  onChunk?: (pcm: Uint8Array, sampleRate: number) => void;
}

/**
 * Splits the speech process's stdout into lines as they arrive: each piece line goes to `onChunk`
 * at once, and the last line (the result) is handed back when the stream ends.
 */
export async function readSynthOutput(stdout: ReadableStream<Uint8Array>, onChunk?: SynthRunOptions["onChunk"]): Promise<string> {
  const decoder = new TextDecoder();
  let buffered = "";
  let last = "";
  const take = (line: string) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    if (trimmed.startsWith("{\"chunk\"")) {
      try {
        const piece = JSON.parse(trimmed) as TtsSynthChunkLine;
        onChunk?.(new Uint8Array(Buffer.from(piece.chunk, "base64")), piece.sr);
      } catch { /* a malformed piece is skipped; the WAV still holds it */ }
      return;
    }
    last = trimmed;
  };
  const reader = stdout.getReader();
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    buffered += decoder.decode(value, { stream: true });
    let nl: number;
    while ((nl = buffered.indexOf("\n")) >= 0) {
      take(buffered.slice(0, nl));
      buffered = buffered.slice(nl + 1);
    }
  }
  take(buffered + decoder.decode());
  return last;
}

let queue: Promise<unknown> = Promise.resolve();
let running = 0;

/** Whether a speech job is running or waiting (Remove must not delete files under one). */
export function ttsBusy(): boolean {
  return running > 0;
}

/** Runs `req` after every job queued before it. Never throws: a failure is `{ ok: false }`. */
export function runTtsSynth(req: TtsSynthRequest, opts: SynthRunOptions = {}): Promise<TtsSynthResponse> {
  running++;
  const job = queue.then(() => runOnce(req, opts));
  queue = job.catch(() => {});
  return job.finally(() => { running--; });
}

async function runOnce(req: TtsSynthRequest, opts: SynthRunOptions): Promise<TtsSynthResponse> {
  const cmd = opts.command ?? ttsSynthCommand();
  let proc: ReturnType<typeof spawnSynth>;
  try {
    proc = spawnSynth(cmd, req.libDir);
  } catch (e) {
    // Bun.spawn throws (rather than failing the run) when the binary cannot be found.
    return { ok: false, error: `the speech process could not start: ${(e as Error).message}` };
  }
  let timedOut = false;
  // SIGKILL, by this PID: a process stuck inside the native library may not act on SIGTERM.
  const timer = setTimeout(() => { timedOut = true; proc.kill("SIGKILL"); }, opts.timeoutMs ?? SYNTH_TIMEOUT_MS);
  try {
    try {
      proc.stdin.write(JSON.stringify(req));
      await proc.stdin.end();
    } catch {
      // The process died before reading its request (the library failed to load): what it said
      // on stderr, below, is the reason.
    }
    const [line, stderr, code] = await Promise.all([
      readSynthOutput(proc.stdout, opts.onChunk), new Response(proc.stderr).text(), proc.exited,
    ]);
    if (timedOut) return { ok: false, error: `reading the reply aloud took longer than ${Math.round((opts.timeoutMs ?? SYNTH_TIMEOUT_MS) / 1000)} s` };
    try {
      return JSON.parse(line) as TtsSynthResponse;
    } catch {
      const detail = stderr.trim().split("\n").slice(-1)[0] || `exit ${code}`;
      log.warn(`speech process failed: ${detail}`);
      return { ok: false, error: `the speech process failed: ${detail}` };
    }
  } catch (e) {
    return { ok: false, error: `the speech process failed: ${(e as Error)?.message ?? e}` };
  } finally {
    clearTimeout(timer);
  }
}

// Named so `ReturnType` keeps the narrowed pipe types (see the voice-audio ffmpeg spawn).
const spawnSynth = (cmd: string[], libDir: string) =>
  Bun.spawn({ cmd, cwd: libDir, env: ttsSynthEnv(libDir), stdin: "pipe", stdout: "pipe", stderr: "pipe", windowsHide: true });
