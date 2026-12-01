/**
 * The viewer package a PPM release carries: found where a release or a checkout keeps it, refused
 * when any file disagrees with its manifest, and handed to the service only when it is newer.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  bundledUiCandidates,
  checkBundledUi,
  compareVersions,
  findBundledUiDir,
  shouldStageUi,
} from "../../../src/services/console-host/console-host-bundle.ts";

const dirs: string[] = [];
afterEach(() => { while (dirs.length) rmSync(dirs.pop()!, { recursive: true, force: true }); });

/** A package laid out the way `build:console-host-ui` writes one. */
function bundle(files: Record<string, string> = { "index.html": "<!doctype html>", "viewer-abc.js": "console.log(1)" }, over: Record<string, unknown> = {}) {
  const dir = mkdtempSync(join(tmpdir(), "ppm-ch-ui-"));
  dirs.push(dir);
  const listed = Object.entries(files).map(([path, text]) => {
    writeFileSync(join(dir, path), text);
    return { path, size: Buffer.byteLength(text), sha256: createHash("sha256").update(text).digest("hex") };
  });
  writeFileSync(join(dir, "manifest.json"), JSON.stringify({ name: "ppm-console-ui", version: "0.27.0-beta.1", minProtocol: 1, protocol: 1, files: listed, ...over }));
  return dir;
}

describe("checking the bundled viewer package", () => {
  test("a package that matches its manifest is accepted", () => {
    const r = checkBundledUi(bundle());
    expect(r.ok).toBe(true);
    if (r.ok) expect([r.ui.version, r.ui.minProtocol, r.ui.files.length]).toEqual(["0.27.0-beta.1", 1, 2]);
  });
  test("the release signature beside the manifest is allowed", () => {
    const dir = bundle();
    writeFileSync(join(dir, "manifest.json.minisig"), "sig");
    expect(checkBundledUi(dir).ok).toBe(true);
  });
  test.each([
    ["a file the manifest does not list", (d: string) => writeFileSync(join(d, "extra.js"), "x"), "file not in the manifest: extra.js"],
    ["a file changed after the build", (d: string) => writeFileSync(join(d, "viewer-abc.js"), "console.log(2)"), "wrong hash: viewer-abc.js"],
    ["a file missing", (d: string) => rmSync(join(d, "viewer-abc.js")), "missing file: viewer-abc.js"],
    ["a sub-folder", (d: string) => mkdirSync(join(d, "sub")), "file not in the manifest: sub"],
  ])("%s is refused", (_n, spoil, error) => {
    const dir = bundle();
    spoil(dir);
    expect(checkBundledUi(dir)).toEqual({ ok: false, dir, error });
  });
  test.each([
    ["../escape.js"],
    ["sub/file.js"],
    [".hidden"],
    ["manifest.json"],
  ])("a manifest naming %p is refused", (path) => {
    const dir = bundle();
    writeFileSync(join(dir, "manifest.json"), JSON.stringify({
      name: "ppm-console-ui", version: "1.0.0", minProtocol: 1, protocol: 1, files: [{ path, size: 1, sha256: "0".repeat(64) }],
    }));
    const r = checkBundledUi(dir);
    expect(r.ok).toBe(false);
    if (!r.ok) expect(r.error).toStartWith("bad file name in manifest");
  });
  test("something that is not a viewer package, or none at all", () => {
    expect(checkBundledUi(bundle(undefined, { name: "other" })).ok).toBe(false);
    expect(checkBundledUi(bundle(undefined, { version: "latest" })).ok).toBe(false);
    expect(checkBundledUi(null)).toEqual({ ok: false, dir: null, error: "no viewer package in this PPM" });
  });
  test("a release archive's copy is found next to the executable, an override first", () => {
    const c = bundledUiCandidates({ PPM_CONSOLE_HOST_BUNDLE_DIR: "/x/ui" }, "/opt/ppm/ppm");
    expect(c[0]).toContain("ui");
    expect(c[1]!.replace(/\\/g, "/")).toEndWith("/opt/ppm/console-host/ui");
    const dir = bundle();
    expect(findBundledUiDir(["/no/such/dir", dir])).toBe(dir);
  });
});

describe("whether to hand the package to the service", () => {
  test("versions compare with pre-releases below their release", () => {
    expect(compareVersions("0.27.0-beta.2", "0.27.0-beta.1")).toBe(1);
    expect(compareVersions("0.27.0", "0.27.0-beta.9")).toBe(1);
    expect(compareVersions("0.26.9", "0.27.0-beta.1")).toBe(-1);
    expect(compareVersions("1.0.0", "1.0.0")).toBe(0);
    expect(compareVersions("1.0", "1.0.0")).toBeNull();
  });
  const pkg = { version: "0.27.0-beta.2", minProtocol: 1 };
  test.each([
    [{ uiVersion: "0.27.0-beta.1", protocolVersion: 1 }, true],
    [{ uiVersion: null, protocolVersion: 1 }, true],
    [{ uiVersion: "0.27.0-beta.2", protocolVersion: 1 }, false],
    [{ uiVersion: "0.27.0", protocolVersion: 1 }, false],
    [{ uiVersion: "0.27.0-beta.1", protocolVersion: 0 }, false],
    [{ uiVersion: "0.27.0-beta.1" }, false],
    [{ uiVersion: "garbage", protocolVersion: 1 }, false],
  ])("service %p → stage %p", (service, stage) => {
    expect(shouldStageUi(service, pkg).stage).toBe(stage);
  });
});
