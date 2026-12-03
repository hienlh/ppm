/**
 * Installs the voice reply engine: the sherpa-onnx library for this platform, then one model,
 * each downloaded onto a `.part` file and kept only if its SHA-256 matches (`downloadVerified`),
 * unpacked into a staging folder beside its target, and swapped in whole. Nothing replaces a
 * working install until the new files have read one sentence aloud.
 *
 * The model is licensed under OpenRAIL-M, whose use restrictions must bind the person using it
 * (section 4(a)), so an install without `acceptLicense` is refused before anything downloads, and
 * the agreement is written to `license-accepted.json`.
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createLogger } from "../logger.ts";
import { downloadVerified, type FetchFn } from "../speech-to-text/whisper-download.ts";
import { ttsLibAsset, ttsModelById, DEFAULT_TTS_MODEL_ID, type TtsAsset, type TtsModel } from "./tts-catalog.ts";
import {
  libraryInstalled, supertonicInstalled, ttsDir, ttsLibDir, ttsLicenseFile, ttsModelDir, ttsModelsDir, ttsTmpDir,
} from "./tts-paths.ts";
import { runTtsSynth, ttsBusy, type SynthRunOptions } from "./tts-synth-runner.ts";

const log = createLogger("tts");

export type TtsInstallPhase = "library" | "model" | "verify";

export interface TtsInstallJob {
  modelId: string;
  phase: TtsInstallPhase;
  receivedBytes: number;
  totalBytes: number;
  done: boolean;
  error: string | null;
}

export interface TtsLicenseAcceptance { model: string; license: string; at: string }

export interface TtsStatus {
  /** sherpa-onnx publishes a library for this platform. */
  supported: boolean;
  /** Everything needed to read a reply aloud is on disk. */
  installed: boolean;
  modelId: string;
  /** Bytes still to download for a fresh install. */
  downloadBytes: number;
  license: TtsModel["license"];
  licenseAccepted: TtsLicenseAcceptance | null;
  job: TtsInstallJob | null;
  /** A program the install needs that this host lacks (`bzip2`, for GNU tar to read `.tar.bz2`). */
  missingTool: string | null;
}

let currentJob: TtsInstallJob | null = null;

function readAcceptance(): TtsLicenseAcceptance | null {
  try {
    const v = JSON.parse(readFileSync(ttsLicenseFile(), "utf8")) as TtsLicenseAcceptance;
    return typeof v?.license === "string" ? v : null;
  } catch {
    return null;
  }
}

export function ttsModelInstalled(model: TtsModel): boolean {
  return libraryInstalled() && supertonicInstalled(ttsModelDir(model.dir));
}

export function getTtsStatus(platform: NodeJS.Platform = process.platform, arch: string = process.arch): TtsStatus {
  const model = ttsModelById(DEFAULT_TTS_MODEL_ID)!;
  const lib = ttsLibAsset(platform, arch);
  const installed = !!lib && ttsModelInstalled(model);
  return {
    supported: !!lib,
    installed,
    modelId: model.id,
    downloadBytes: (lib && !libraryInstalled() ? lib.bytes : 0) + (supertonicInstalled(ttsModelDir(model.dir)) ? 0 : model.asset.bytes),
    license: model.license,
    licenseAccepted: readAcceptance(),
    job: currentJob,
    missingTool: missingArchiveTool(platform),
  };
}

/**
 * The program the archives cannot be unpacked without, if this host lacks it. bsdtar (Windows 10+,
 * macOS) reads bzip2 itself; GNU tar runs `bzip2`, which a minimal Linux install often does not have.
 */
export function missingArchiveTool(
  platform: NodeJS.Platform = process.platform, which: (cmd: string) => string | null = (c) => Bun.which(c),
): string | null {
  if (platform === "win32" || platform === "darwin") return null;
  return which("bzip2") ? null : "bzip2";
}

/**
 * The `tar` to unpack with. `.tar.bz2` is read everywhere PPM runs: bsdtar on Windows 10+ and macOS,
 * GNU tar + bzip2 on Linux. On Windows it is Windows' own `tar.exe` by full path: a GNU tar earlier on
 * `PATH` (Git for Windows puts one there) reads `C:\…` as a remote host named `C` and fails.
 */
export function tarCommand(platform: NodeJS.Platform = process.platform, systemRoot = process.env.SystemRoot): string {
  if (platform === "win32") {
    const own = join(systemRoot ?? "C:\\Windows", "System32", "tar.exe");
    if (existsSync(own)) return own;
  }
  return "tar";
}

async function extract(archive: string, destDir: string): Promise<void> {
  const proc = Bun.spawn({ cmd: [tarCommand(), "-xjf", archive, "-C", destDir], stdout: "ignore", stderr: "pipe", windowsHide: true });
  const code = await proc.exited;
  if (code !== 0) {
    const stderr = await new Response(proc.stderr).text();
    throw new Error(`could not unpack ${archive.split(/[\\/]/).pop()} (tar exit ${code}): ${stderr.trim().slice(0, 200)}`);
  }
}

/** Replace `target` with `staged` whole; the old folder comes back if the rename fails. */
function swapIn(staged: string, target: string): void {
  const old = `${target}.old`;
  rmSync(old, { recursive: true, force: true });
  if (existsSync(target)) renameSync(target, old);
  try {
    renameSync(staged, target);
  } catch (e) {
    if (existsSync(old)) renameSync(old, target);
    throw e;
  }
  rmSync(old, { recursive: true, force: true });
}

/**
 * Downloads `asset`, unpacks it into a fresh staging folder and returns the folder the archive's
 * root became. Refuses an archive whose root is not the one pinned (`tar` keeps paths inside it).
 */
async function fetchAndUnpack(asset: TtsAsset, staging: string, job: TtsInstallJob, fetchFn?: FetchFn): Promise<string> {
  mkdirSync(ttsTmpDir(), { recursive: true });
  const archive = resolve(ttsTmpDir(), asset.file);
  try {
    job.receivedBytes = 0;
    job.totalBytes = asset.bytes;
    await downloadVerified({
      url: asset.url, dest: archive, sha256: asset.sha256, fetchFn,
      onProgress: (received, total) => { job.receivedBytes = received; job.totalBytes = total || asset.bytes; },
    });
    rmSync(staging, { recursive: true, force: true });
    mkdirSync(staging, { recursive: true });
    await extract(archive, staging);
    const entries = readdirSync(staging);
    if (entries.length !== 1 || entries[0] !== asset.root) throw new Error(`unexpected archive layout in ${asset.file}`);
    return join(staging, asset.root);
  } finally {
    rmSync(archive, { force: true });
  }
}

async function runInstall(model: TtsModel, lib: TtsAsset, job: TtsInstallJob, opts: TtsInstallOptions): Promise<void> {
  mkdirSync(ttsModelsDir(), { recursive: true });
  const libStaging = `${ttsLibDir()}.new`;
  const modelStaging = `${ttsModelDir(model.dir)}.new`;
  try {
    let libDir = ttsLibDir();
    if (!libraryInstalled()) {
      job.phase = "library";
      const root = await fetchAndUnpack(lib, `${libStaging}-unpack`, job, opts.fetchFn);
      // The archive's `lib/` holds the libraries; nothing else is kept.
      rmSync(libStaging, { recursive: true, force: true });
      renameSync(join(root, "lib"), libStaging);
      if (!libraryInstalled(libStaging)) throw new Error("the sherpa-onnx library is missing from the download");
      libDir = libStaging;
    }

    let modelDir = ttsModelDir(model.dir);
    if (!supertonicInstalled(modelDir)) {
      job.phase = "model";
      const root = await fetchAndUnpack(model.asset, `${modelStaging}-unpack`, job, opts.fetchFn);
      rmSync(modelStaging, { recursive: true, force: true });
      renameSync(root, modelStaging);
      if (!supertonicInstalled(modelStaging)) throw new Error("the model files are missing from the download");
      modelDir = modelStaging;
    }

    // Read one word before anything is swapped in: a library this host cannot load fails here.
    job.phase = "verify";
    mkdirSync(ttsTmpDir(), { recursive: true });
    const probe = resolve(ttsTmpDir(), `verify-${Date.now()}.wav`);
    const res = await runTtsSynth(
      { libDir, modelDir, text: "OK.", lang: "en", sid: 0, speed: 1, steps: 2, numThreads: 2, outPath: probe },
      opts.synth,
    );
    rmSync(probe, { force: true });
    if (!res.ok) throw new Error(`the downloaded engine does not run on this machine: ${res.error}`);

    if (libDir === libStaging) swapIn(libStaging, ttsLibDir());
    if (modelDir === modelStaging) swapIn(modelStaging, ttsModelDir(model.dir));
  } finally {
    for (const d of [libStaging, `${libStaging}-unpack`, modelStaging, `${modelStaging}-unpack`]) rmSync(d, { recursive: true, force: true });
  }
}

export interface TtsInstallOptions {
  platform?: NodeJS.Platform;
  arch?: string;
  fetchFn?: FetchFn;
  synth?: SynthRunOptions;
  now?: () => Date;
  /** Test seams: archives other than the pinned ones (a test builds its own and knows their hashes). */
  libAsset?: TtsAsset;
  modelAsset?: TtsAsset;
}

/**
 * Starts an install in the background and returns at once; the UI polls `getTtsStatus()`. Throws
 * when the license was not accepted, when the platform has no library, or while a job runs.
 */
export function startTtsInstall(modelId: string, acceptLicense: boolean, opts: TtsInstallOptions = {}): TtsInstallJob {
  if (currentJob && !currentJob.done) throw new Error("An install is already running");
  const model = ttsModelById(modelId);
  if (!model) throw new Error(`unknown voice model: ${modelId}`);
  if (!acceptLicense) throw new LicenseNotAcceptedError(model.license.name);
  const missing = missingArchiveTool(opts.platform ?? process.platform);
  if (missing) throw new Error(`Installing needs ${missing} on this host (for example: sudo apt install ${missing})`);
  const lib = opts.libAsset ?? ttsLibAsset(opts.platform ?? process.platform, opts.arch ?? process.arch);
  if (!lib) throw new Error(`sherpa-onnx publishes no library for ${opts.platform ?? process.platform}/${opts.arch ?? process.arch}`);

  mkdirSync(ttsDir(), { recursive: true });
  const acceptance: TtsLicenseAcceptance = { model: model.id, license: model.license.id, at: (opts.now?.() ?? new Date()).toISOString() };
  writeFileSync(ttsLicenseFile(), JSON.stringify(acceptance));

  const job: TtsInstallJob = { modelId, phase: "library", receivedBytes: 0, totalBytes: 0, done: false, error: null };
  currentJob = job;
  const startedAt = Date.now();
  log.info(`voice reply install started: ${model.id} with sherpa-onnx (${lib.file})`);
  runInstall(opts.modelAsset ? { ...model, asset: opts.modelAsset } : model, lib, job, opts)
    .then(() => {
      job.done = true;
      log.info(`voice reply engine installed (${model.id}) in ${((Date.now() - startedAt) / 1000).toFixed(1)} s`);
    })
    .catch((e: unknown) => {
      job.error = (e as Error)?.message ?? String(e);
      job.done = true;
      log.error(`voice reply install failed (phase=${job.phase}): ${job.error}`);
    });
  return job;
}

export class LicenseNotAcceptedError extends Error {
  constructor(license: string) {
    super(`The voice model's license (${license}) has to be accepted before it is downloaded`);
    this.name = "LicenseNotAcceptedError";
  }
}

/** Removes everything voice replies downloaded, the license agreement included. */
export function uninstallTts(): void {
  if (currentJob && !currentJob.done) throw new Error("An install is running");
  if (ttsBusy()) throw new Error("A reply is being read aloud; try again in a moment");
  rmSync(ttsDir(), { recursive: true, force: true });
  currentJob = null;
}

/** Test seam: forget any finished job. */
export function _resetTtsInstallState(): void {
  currentJob = null;
}
