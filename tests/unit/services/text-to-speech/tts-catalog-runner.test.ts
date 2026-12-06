import { describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  OPENRAIL_M_RESTRICTIONS, SHERPA_VERSION, SUPERTONIC_3, ttsLibAsset, ttsModelById,
} from "../../../../src/services/text-to-speech/tts-catalog.ts";
import { runTtsSynth, ttsSynthCommand, ttsSynthEnv } from "../../../../src/services/text-to-speech/tts-synth-runner.ts";
import type { TtsSynthRequest } from "../../../../src/services/text-to-speech/tts-synth-protocol.ts";

describe("tts catalog", () => {
  it("pins a library archive for every platform PPM ships for, by release and hash", () => {
    for (const [platform, arch] of [["win32", "x64"], ["win32", "arm64"], ["darwin", "arm64"], ["darwin", "x64"], ["linux", "x64"], ["linux", "arm64"]] as const) {
      const a = ttsLibAsset(platform, arch)!;
      expect(a).not.toBeNull();
      expect(a.url).toBe(`https://github.com/k2-fsa/sherpa-onnx/releases/download/v${SHERPA_VERSION}/${a.file}`);
      expect(a.file).toBe(`${a.root}.tar.bz2`);
      expect(a.file).toContain("-lib.tar.bz2"); // libraries only: no executable from the release
      expect(a.sha256).toMatch(/^[0-9a-f]{64}$/);
      expect(a.bytes).toBeGreaterThan(1_000_000);
    }
  });

  it("offers nothing where sherpa-onnx publishes no library", () => {
    expect(ttsLibAsset("win32", "ia32")).toBeNull();
    expect(ttsLibAsset("linux", "arm")).toBeNull();
    expect(ttsLibAsset("freebsd", "x64")).toBeNull();
  });

  it("describes Supertonic 3: pinned archive, license, ten voices with F1-F5 first", () => {
    expect(ttsModelById("supertonic-3")).toBe(SUPERTONIC_3);
    expect(SUPERTONIC_3.asset.sha256).toBe("82fa96f91c4ef8abaae3a14a3f4153facf88bed821d1f7331cec2700f432c427");
    expect(SUPERTONIC_3.license.id).toBe("openrail-m-2022-08-18");
    expect(SUPERTONIC_3.voices).toHaveLength(10);
    expect(SUPERTONIC_3.voices.slice(0, 5).every((v) => v.gender === "female")).toBe(true);
    expect(SUPERTONIC_3.voices[0]).toEqual({ sid: 0, name: "F1", gender: "female" });
    expect(OPENRAIL_M_RESTRICTIONS.length).toBe(12);
    expect(ttsModelById("nope")).toBeNull();
  });
});

describe("tts synth runner", () => {
  it("puts the library folder first in the platform's search path", () => {
    expect(ttsSynthEnv("C:\\t\\lib", { Path: "C:\\Windows" }, "win32").Path).toBe("C:\\t\\lib;C:\\Windows");
    expect(ttsSynthEnv("/t/lib", { LD_LIBRARY_PATH: "/usr/lib" }, "linux").LD_LIBRARY_PATH).toBe("/t/lib:/usr/lib");
    expect(ttsSynthEnv("/t/lib", {}, "darwin").DYLD_LIBRARY_PATH).toBe("/t/lib");
  });

  it("runs the process file from source and the binary itself when compiled", () => {
    expect(ttsSynthCommand(true)).toEqual([process.execPath, "__tts_synth__"]);
    const src = ttsSynthCommand(false);
    expect(src[1]).toBe("run");
    expect(src[2]).toMatch(/tts-synth-process\.ts$/);
  });

  const dir = mkdtempSync(join(tmpdir(), "ppm-tts-runner-"));
  const script = (body: string) => {
    const p = join(dir, `fake-${Math.random().toString(36).slice(2)}.ts`);
    writeFileSync(p, body);
    return [process.execPath, "run", p];
  };
  const req: TtsSynthRequest = { libDir: dir, modelDir: dir, text: "Dạ anh", lang: "vi", sid: 0, speed: 1, steps: 8, numThreads: 4, outPath: join(dir, "o.wav") };

  it("sends the request as UTF-8 JSON on stdin and reads the answer line", async () => {
    const cmd = script(`const r = JSON.parse(await Bun.stdin.text()); console.log("noise"); console.log(JSON.stringify({ ok: true, durationSec: r.text.length, sampleRate: 44100, loadMs: 1, synthMs: 2 }));`);
    const res = await runTtsSynth(req, { command: cmd });
    expect(res).toEqual({ ok: true, durationSec: "Dạ anh".length, sampleRate: 44100, loadMs: 1, synthMs: 2 });
  });

  it("reports a process that answers nothing it can parse", async () => {
    const res = await runTtsSynth(req, { command: script(`console.error("boom"); process.exit(3);`) });
    expect(res.ok).toBe(false);
    if (!res.ok) expect(res.error).toContain("boom");
  });

  it("kills a process that runs past its time", async () => {
    const res = await runTtsSynth(req, { command: script(`await Bun.sleep(10_000);`), timeoutMs: 300 });
    expect(res.ok).toBe(false);
    if (!res.ok) expect(res.error).toContain("longer than");
  });

  it("runs jobs one at a time, in order", async () => {
    const order: string[] = [];
    const cmd = script(`const r = JSON.parse(await Bun.stdin.text()); await Bun.sleep(r.sid === 1 ? 300 : 10); console.log(JSON.stringify({ ok: true, durationSec: r.sid, sampleRate: 1, loadMs: 0, synthMs: 0 }));`);
    const a = runTtsSynth({ ...req, sid: 1 }, { command: cmd }).then((r) => order.push(`a${r.ok && r.durationSec}`));
    const b = runTtsSynth({ ...req, sid: 2 }, { command: cmd }).then((r) => order.push(`b${r.ok && r.durationSec}`));
    await Promise.all([a, b]);
    expect(order).toEqual(["a1", "b2"]);
  });

  it("returns a failure rather than throwing when the command does not exist", async () => {
    const res = await runTtsSynth(req, { command: [join(dir, "no-such-binary.exe")] });
    expect(res.ok).toBe(false);
    rmSync(dir, { recursive: true, force: true });
  });
});
