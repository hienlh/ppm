import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { _resetPpmDir } from "../../../../src/services/ppm-dir.ts";
import {
  _resetTtsInstallState, getTtsStatus, LicenseNotAcceptedError, missingArchiveTool, startTtsInstall, tarCommand, uninstallTts,
} from "../../../../src/services/text-to-speech/tts-install.service.ts";
import { sherpaLibraryName } from "../../../../src/services/text-to-speech/sherpa-onnx-ffi.ts";
import { SUPERTONIC_MODEL_FILES } from "../../../../src/services/text-to-speech/tts-synth-protocol.ts";
import { ttsLibDir, ttsLicenseFile, ttsModelDir } from "../../../../src/services/text-to-speech/tts-paths.ts";
import type { TtsAsset } from "../../../../src/services/text-to-speech/tts-catalog.ts";

let home: string;
let work: string;
const prevHome = process.env.PPM_HOME;

beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), "ppm-tts-install-"));
  work = mkdtempSync(join(tmpdir(), "ppm-tts-archives-"));
  process.env.PPM_HOME = home;
  _resetPpmDir();
  _resetTtsInstallState();
});

afterEach(() => {
  rmSync(home, { recursive: true, force: true });
  rmSync(work, { recursive: true, force: true });
  if (prevHome === undefined) delete process.env.PPM_HOME;
  else process.env.PPM_HOME = prevHome;
  _resetPpmDir();
});

/** A real `.tar.bz2` holding `<root>/<files>`, served by a fake fetch; returns its asset entry. */
async function archive(root: string, files: Record<string, string>): Promise<{ asset: TtsAsset; bytes: Uint8Array }> {
  const src = join(work, `src-${root}`);
  for (const [rel, body] of Object.entries(files)) {
    mkdirSync(join(src, root, rel, ".."), { recursive: true });
    writeFileSync(join(src, root, rel), body);
  }
  const out = join(work, `${root}.tar.bz2`);
  const p = Bun.spawn({ cmd: [tarCommand(), "-cjf", out, "-C", src, root], stdout: "ignore", stderr: "pipe" });
  expect(await p.exited).toBe(0);
  const bytes = new Uint8Array(readFileSync(out));
  return {
    asset: { file: `${root}.tar.bz2`, url: `https://example.test/${root}.tar.bz2`, sha256: createHash("sha256").update(bytes).digest("hex"), bytes: bytes.length, root },
    bytes,
  };
}

function fakeFetch(served: Record<string, Uint8Array>): typeof fetch {
  return (async (url: string | URL) => {
    const body = served[String(url)];
    return body ? new Response(body, { headers: { "content-length": String(body.length) } }) : new Response("nope", { status: 404 });
  }) as unknown as typeof fetch;
}

// GNU tar (Linux) needs bzip2 to build and read the fixtures; bsdtar does it itself.
const bz2 = missingArchiveTool() === null;
const okSynth = [process.execPath, "-e", `await Bun.stdin.text(); console.log(JSON.stringify({ ok: true, durationSec: 1, sampleRate: 44100, loadMs: 1, synthMs: 1 }))`];
const badSynth = [process.execPath, "-e", `await Bun.stdin.text(); console.log(JSON.stringify({ ok: false, error: "cannot load the library" }))`];

async function fixtures() {
  const lib = await archive("sherpa-lib", { [`lib/${sherpaLibraryName()}`]: "dll", "lib/onnxruntime.bin": "ort" });
  const model = await archive("supertonic", Object.fromEntries(Object.values(SUPERTONIC_MODEL_FILES).map((f) => [f, f])));
  return { lib, model, fetchFn: fakeFetch({ [lib.asset.url]: lib.bytes, [model.asset.url]: model.bytes }) };
}

async function settle(): Promise<void> {
  for (let i = 0; i < 200; i++) {
    const job = getTtsStatus().job;
    if (job?.done) return;
    await Bun.sleep(25);
  }
  throw new Error("install never settled");
}

describe("voice reply engine install", () => {
  it("names bzip2 when a Linux host lacks it, since GNU tar cannot read .tar.bz2 without it", () => {
    expect(missingArchiveTool("linux", () => null)).toBe("bzip2");
    expect(missingArchiveTool("linux", () => "/usr/bin/bzip2")).toBeNull();
    expect(missingArchiveTool("win32", () => null)).toBeNull();
    expect(missingArchiveTool("darwin", () => null)).toBeNull();
  });

  it("refuses to download before the model's license is accepted", () => {
    expect(() => startTtsInstall("supertonic-3", false)).toThrow(LicenseNotAcceptedError);
    expect(existsSync(ttsLicenseFile())).toBe(false);
    expect(getTtsStatus().job).toBeNull();
  });

  it.skipIf(!bz2)("downloads, checks, verifies and installs the library and the model, and records the agreement", async () => {
    const { lib, model, fetchFn } = await fixtures();
    startTtsInstall("supertonic-3", true, { fetchFn, libAsset: lib.asset, modelAsset: model.asset, synth: { command: okSynth }, now: () => new Date("2026-12-03T02:00:00Z") });
    await settle();
    const status = getTtsStatus();
    expect(status.job?.error).toBeNull();
    expect(existsSync(join(ttsLibDir(), sherpaLibraryName()))).toBe(true);
    expect(existsSync(join(ttsLibDir(), "onnxruntime.bin"))).toBe(true);
    for (const f of Object.values(SUPERTONIC_MODEL_FILES)) expect(existsSync(join(ttsModelDir("supertonic-3"), f))).toBe(true);
    expect(JSON.parse(readFileSync(ttsLicenseFile(), "utf8"))).toEqual({ model: "supertonic-3", license: "openrail-m-2022-08-18", at: "2026-12-03T02:00:00.000Z" });
  });

  it.skipIf(!bz2)("installs nothing when a download does not match its hash", async () => {
    const { lib, model, fetchFn } = await fixtures();
    startTtsInstall("supertonic-3", true, { fetchFn, libAsset: { ...lib.asset, sha256: "0".repeat(64) }, modelAsset: model.asset, synth: { command: okSynth } });
    await settle();
    expect(getTtsStatus().job?.error).toContain("checksum mismatch");
    expect(existsSync(ttsLibDir())).toBe(false);
    expect(existsSync(ttsModelDir("supertonic-3"))).toBe(false);
  });

  it.skipIf(!bz2)("swaps nothing in when the downloaded engine cannot read a word", async () => {
    const { lib, model, fetchFn } = await fixtures();
    startTtsInstall("supertonic-3", true, { fetchFn, libAsset: lib.asset, modelAsset: model.asset, synth: { command: badSynth } });
    await settle();
    expect(getTtsStatus().job?.error).toContain("does not run on this machine");
    expect(existsSync(ttsLibDir())).toBe(false);
    expect(existsSync(ttsModelDir("supertonic-3"))).toBe(false);
  });

  it.skipIf(!bz2)("refuses an archive whose top folder is not the pinned one", async () => {
    const { lib, model, fetchFn } = await fixtures();
    startTtsInstall("supertonic-3", true, { fetchFn, libAsset: { ...lib.asset, root: "something-else" }, modelAsset: model.asset, synth: { command: okSynth } });
    await settle();
    expect(getTtsStatus().job?.error).toContain("unexpected archive layout");
  });

  it.skipIf(!bz2)("Remove deletes the engine, the model and the agreement", async () => {
    const { lib, model, fetchFn } = await fixtures();
    startTtsInstall("supertonic-3", true, { fetchFn, libAsset: lib.asset, modelAsset: model.asset, synth: { command: okSynth } });
    await settle();
    uninstallTts();
    expect(existsSync(ttsLibDir())).toBe(false);
    expect(existsSync(ttsLicenseFile())).toBe(false);
    expect(getTtsStatus().installed).toBe(false);
  });
});
