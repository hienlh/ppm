/**
 * The release script's npm step: reading what `npm publish` did from npm's own debug log, and
 * waiting for a submitted version that npm is still reviewing ("Validating") to become visible.
 * The 0.27.0 release (09/12/2026) is the case: npm accepted the upload, `npm view` answered E404
 * for ~17 minutes, and publishing again was refused with 409 "previously staged".
 */
import { afterEach, describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  classifyPublish,
  EXIT_NOT_VISIBLE,
  EXIT_UNREACHABLE,
  waitExitCode,
  firstErrorLine,
  interpretNpmView,
  newestDebugLog,
  type VersionCheck,
  waitForNpmVersion,
} from "../../../scripts/release-npm-publish.ts";

const SCRIPT = resolve(import.meta.dir, "../../../scripts/release-npm-publish.ts");

// Lines in the shape npm 11 writes them (checked against a real debug log).
const SUBMITTED_LOG = [
  "0 verbose cli C:\\Program Files\\nodejs\\node.exe npm-cli.js",
  "41 notice Publishing to https://registry.npmjs.org/ with tag latest and public access",
  "42 http fetch PUT 200 https://registry.npmjs.org/@hienlh%2fppm 5310ms",
  "43 verbose exit 0",
].join("\n");

const STAGED_LOG = [
  "42 http fetch PUT 409 https://registry.npmjs.org/@hienlh%2fppm 812ms",
  "43 verbose stack HttpErrorGeneral: 409 Conflict - PUT https://registry.npmjs.org/@hienlh%2fppm - Cannot publish over previously staged version",
  "50 error code E409",
  "51 error 409 Conflict - PUT https://registry.npmjs.org/@hienlh%2fppm - Cannot publish over previously staged version",
  "52 verbose exit 1",
].join("\n");

const ALREADY_LOG = [
  "42 http fetch PUT 403 https://registry.npmjs.org/@hienlh%2fppm 640ms",
  "50 error code E403",
  "51 error 403 403 Forbidden - PUT https://registry.npmjs.org/@hienlh%2fppm - You cannot publish over the previously published versions: 0.26.52.",
].join("\n");

const OTP_LOG = [
  "42 http fetch PUT 401 https://registry.npmjs.org/@hienlh%2fppm 300ms",
  "50 error code EOTP",
  "51 error This operation requires a one-time password from your authenticator.",
].join("\n");

describe("classifyPublish", () => {
  it("an accepted upload is submitted, even though npm may not show it yet", () => {
    expect(classifyPublish(0, SUBMITTED_LOG)).toBe("submitted");
  });

  it("a 409 'previously staged' means npm already holds the version under review, whatever the exit code", () => {
    expect(classifyPublish(1, STAGED_LOG)).toBe("staged");
    expect(classifyPublish(0, STAGED_LOG)).toBe("staged");
  });

  it("a 403 'previously published' is an already published version, not a failure", () => {
    expect(classifyPublish(1, ALREADY_LOG)).toBe("already-published");
  });

  it("any other non-zero exit is a failure", () => {
    expect(classifyPublish(1, OTP_LOG)).toBe("failed");
    expect(classifyPublish(1, null)).toBe("failed");
    expect(classifyPublish(130, "")).toBe("failed");
  });

  it("exit 0 with no accepted upload in the log is unconfirmed, not success (what 0.27.0 looked like)", () => {
    expect(classifyPublish(0, null)).toBe("unconfirmed");
    expect(classifyPublish(0, "41 notice Publishing to https://registry.npmjs.org/\n43 verbose exit 0")).toBe("unconfirmed");
    // A GET that succeeded is not the upload.
    expect(classifyPublish(0, "12 http fetch GET 200 https://registry.npmjs.org/@hienlh%2fppm 204ms")).toBe("unconfirmed");
  });
});

describe("firstErrorLine", () => {
  it("skips the bare `error code` line and returns the registry's sentence", () => {
    expect(firstErrorLine(STAGED_LOG)).toBe(
      "409 Conflict - PUT https://registry.npmjs.org/@hienlh%2fppm - Cannot publish over previously staged version",
    );
    expect(firstErrorLine(OTP_LOG)).toBe("This operation requires a one-time password from your authenticator.");
  });

  it("is null when npm logged no error", () => {
    expect(firstErrorLine(SUBMITTED_LOG)).toBeNull();
  });
});

describe("interpretNpmView", () => {
  it("a printed version that matches is visible", () => {
    expect(interpretNpmView(0, "0.27.1\n", "", "0.27.1")).toEqual({ state: "visible" });
  });

  it("E404 is absent: unpublished, or still under review", () => {
    expect(interpretNpmView(1, "", "npm error code E404\nnpm error 404 No match found for version 0.27.2", "0.27.2"))
      .toEqual({ state: "absent" });
  });

  it("exit 0 printing nothing (or another version) is absent", () => {
    expect(interpretNpmView(0, "", "", "0.27.2")).toEqual({ state: "absent" });
    expect(interpretNpmView(0, "0.27.20\n", "", "0.27.2")).toEqual({ state: "absent" });
  });

  it("any other failure is an error carrying npm's first line", () => {
    const r = interpretNpmView(1, "", "\nnpm error code ETIMEDOUT\nnpm error network timeout", "0.27.2");
    expect(r).toEqual({ state: "error", detail: "npm error code ETIMEDOUT" });
  });
});

/** A fake clock: `sleep` moves time forward, so a 30-minute wait runs instantly. */
function fakeClock() {
  let t = 1_000_000;
  const slept: number[] = [];
  return {
    now: () => t,
    sleep: async (ms: number) => { slept.push(ms); t += ms; },
    advance: (ms: number) => { t += ms; },
    slept,
  };
}

function checksFrom(results: VersionCheck[]) {
  let i = 0;
  return async () => results[Math.min(i++, results.length - 1)]!;
}

describe("waitForNpmVersion", () => {
  it("returns as soon as npm shows the version (the review finished mid-wait)", async () => {
    const clock = fakeClock();
    const r = await waitForNpmVersion({
      check: checksFrom([{ state: "absent" }, { state: "absent" }, { state: "visible" }]),
      sleep: clock.sleep, now: clock.now, timeoutMs: 30 * 60_000, intervalMs: 30_000,
    });
    expect(r).toEqual({ visible: true, checks: 3, lastError: null });
    expect(clock.slept).toEqual([30_000, 30_000]);
  });

  it("gives up at the deadline without sleeping past it, and says it is not visible", async () => {
    const clock = fakeClock();
    const lines: string[] = [];
    const r = await waitForNpmVersion({
      check: checksFrom([{ state: "absent" }]),
      sleep: clock.sleep, now: clock.now, timeoutMs: 100_000, intervalMs: 30_000, log: (l) => lines.push(l),
    });
    expect(r.visible).toBe(false);
    // Checks at 0, 30, 60, 90 and the deadline 100 — the last sleep is cut to what is left.
    expect(r.checks).toBe(5);
    expect(clock.slept).toEqual([30_000, 30_000, 30_000, 10_000]);
    expect(lines.every((l) => /validating/.test(l))).toBe(true);
  });

  it("a timeout of 0 is a single look", async () => {
    const clock = fakeClock();
    const r = await waitForNpmVersion({
      check: checksFrom([{ state: "absent" }]), sleep: clock.sleep, now: clock.now, timeoutMs: 0, intervalMs: 30_000,
    });
    expect(r).toEqual({ visible: false, checks: 1, lastError: null });
    expect(clock.slept).toEqual([]);
  });

  it("keeps asking through registry errors and reports the last one if it never sees the version", async () => {
    const clock = fakeClock();
    const r = await waitForNpmVersion({
      check: checksFrom([{ state: "error", detail: "ETIMEDOUT" }, { state: "error", detail: "ECONNRESET" }]),
      sleep: clock.sleep, now: clock.now, timeoutMs: 60_000, intervalMs: 30_000,
    });
    expect(r.visible).toBe(false);
    expect(r.lastError).toBe("ECONNRESET");
  });

  it("an error followed by visibility is a plain success", async () => {
    const clock = fakeClock();
    const r = await waitForNpmVersion({
      check: checksFrom([{ state: "error", detail: "ETIMEDOUT" }, { state: "visible" }]),
      sleep: clock.sleep, now: clock.now, timeoutMs: 60_000, intervalMs: 30_000,
    });
    expect(r).toEqual({ visible: true, checks: 2, lastError: null });
  });

  it("a slow check counts against the deadline", async () => {
    const clock = fakeClock();
    const r = await waitForNpmVersion({
      check: async () => { clock.advance(50_000); return { state: "absent" }; },
      sleep: clock.sleep, now: clock.now, timeoutMs: 60_000, intervalMs: 30_000,
    });
    // 0→50s check, sleep 10s, 60→110s check: past the deadline, stop.
    expect(r.checks).toBe(2);
    expect(clock.slept).toEqual([10_000]);
  });
});

describe("newestDebugLog + the publish-state command", () => {
  let dir = "";
  afterEach(() => { if (dir) rmSync(dir, { recursive: true, force: true }); dir = ""; });

  function logsDir(files: Record<string, { text: string; mtime: number }>) {
    dir = mkdtempSync(join(tmpdir(), "ppm-npm-logs-"));
    for (const [name, { text, mtime }] of Object.entries(files)) {
      const p = join(dir, name);
      writeFileSync(p, text);
      utimesSync(p, mtime, mtime);
    }
    return dir;
  }

  it("picks the newest debug log and ignores other files", () => {
    const d = logsDir({
      "2026-12-09T16_38_00_000Z-debug-0.log": { text: SUBMITTED_LOG, mtime: 1000 },
      "2026-12-09T16_49_07_709Z-debug-0.log": { text: STAGED_LOG, mtime: 2000 },
      "2026-12-09T16_50_00_000Z-eresolve-report.txt": { text: "x", mtime: 3000 },
    });
    expect(newestDebugLog(d)).toBe(join(d, "2026-12-09T16_49_07_709Z-debug-0.log"));
  });

  it("is null for a missing or empty folder", () => {
    expect(newestDebugLog(join(tmpdir(), "ppm-no-such-dir-xyz"))).toBeNull();
    expect(newestDebugLog(logsDir({}))).toBeNull();
  });

  it("prints shell assignments the release script can eval, with the log path and npm's error", async () => {
    const d = logsDir({ "2026-12-09T16_49_07_709Z-debug-0.log": { text: STAGED_LOG, mtime: 2000 } });
    const proc = Bun.spawn(["bun", SCRIPT, "publish-state", "1", d], { stdout: "pipe", stderr: "pipe" });
    const out = await new Response(proc.stdout).text();
    expect(await proc.exited).toBe(0);
    expect(out).toContain("PUBLISH_STATE=staged\n");
    expect(out).toContain(`PUBLISH_LOG='${join(d, "2026-12-09T16_49_07_709Z-debug-0.log")}'`);
    expect(out).toContain("PUBLISH_ERROR='409 Conflict - PUT https://registry.npmjs.org/@hienlh%2fppm - Cannot publish over previously staged version'");
  });

  it("refuses bad arguments with a usage message", async () => {
    const proc = Bun.spawn(["bun", SCRIPT, "wait", "@hienlh/ppm"], { stdout: "pipe", stderr: "pipe" });
    expect(await proc.exited).toBe(64);
  });

  it("uses EX_TEMPFAIL for 'not visible yet', which release.sh treats as still validating", () => {
    expect(EXIT_NOT_VISIBLE).toBe(75);
  });
});

describe("waitExitCode", () => {
  it("0 when visible, 75 when npm answered 'not there', 69 when the last check could not ask npm", () => {
    expect(waitExitCode({ visible: true, checks: 1, lastError: null })).toBe(0);
    expect(waitExitCode({ visible: false, checks: 60, lastError: null })).toBe(EXIT_NOT_VISIBLE);
    expect(waitExitCode({ visible: false, checks: 60, lastError: "npm error code E401" })).toBe(EXIT_UNREACHABLE);
  });
});

describe("release.sh wiring", () => {
  const release = Bun.file(resolve(import.meta.dir, "../../../scripts/release.sh"));

  it("keeps npm's log of the publish and reads the outcome from it", async () => {
    const text = await release.text();
    expect(text).toMatch(/npm publish [^\n]*--logs-dir "\$PUBLISH_LOG_DIR" --logs-max=1000/);
    expect(text).toContain('release-npm-publish.ts publish-state "$NPM_CODE" "$PUBLISH_LOG_DIR"');
  });

  it("waits for npm before tagging, and treats a timeout as 'still validating' with the same exit code", async () => {
    const text = await release.text();
    const waitAt = text.indexOf('release-npm-publish.ts wait "$PKG_NAME" "$VERSION" "$((NPM_WAIT_MIN * 60))"');
    const tagAt = text.indexOf('echo "[5/6] Tagging');
    expect(waitAt).toBeGreaterThan(0);
    expect(tagAt).toBeGreaterThan(waitAt);
    expect(text).toMatch(new RegExp(`EXIT_NPM_STILL_VALIDATING=${EXIT_NOT_VISIBLE}\\b`));
    expect(text).toMatch(new RegExp(`EXIT_NPM_UNREACHABLE=${EXIT_UNREACHABLE}\\b`));
    expect(text).toContain("Validating");
  });

  it("a resumed run compiles nothing: the compile step's first branch is the resume one", async () => {
    const text = await release.text();
    const after = text.slice(text.indexOf('echo "[3/6] Compiling binaries..."'));
    expect(after.split("\n")[1]).toBe('if [ -n "$RESUME_FROM" ]; then');
  });

  it("does not eval the publish-state output directly (eval of a failed substitution succeeds)", async () => {
    const text = await release.text();
    expect(text).not.toMatch(/eval "\$\(bun scripts\/release-npm-publish\.ts/);
    expect(text).toMatch(/PS_OUT=\$\(bun scripts\/release-npm-publish\.ts publish-state [^\n]*\) \\\n\s+\|\| fail/);
  });

  it("records the uploaded commit and checks it before trusting a 409 'staged'", async () => {
    const text = await release.text();
    const submitted = text.indexOf("    submitted)");
    const staged = text.indexOf("    staged|already-published)");
    expect(submitted).toBeGreaterThan(0);
    expect(text.slice(submitted, staged)).toContain("NPM_SUBMITTED_COMMIT=%s");
    const stagedBranch = text.slice(staged, text.indexOf("    unconfirmed)", staged));
    expect(stagedBranch).toContain('[ "$STAGED_COMMIT" != "$HEAD_COMMIT" ]');
    expect(stagedBranch).toContain("PPM_RELEASE_NPM_COMMIT");
  });
});
