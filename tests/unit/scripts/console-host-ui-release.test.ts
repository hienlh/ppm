/**
 * The viewer package's own version at release: unchanged content keeps its version, its manifest
 * bytes and its signature; changed content gets the next version and no signature until the owner
 * signs it. No key is involved anywhere here.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { contentHash, nextVersion, prepare, record, type RecordPaths } from "../../../scripts/console-host-ui-release.ts";
import { checkBundledUi } from "../../../src/services/console-host/console-host-bundle.ts";

const dirs: string[] = [];
afterEach(() => { while (dirs.length) rmSync(dirs.pop()!, { recursive: true, force: true }); });

function setup(files: Record<string, string> = { "index.html": "<!doctype html>", "viewer-a.js": "1" }) {
  const root = mkdtempSync(join(tmpdir(), "ppm-ui-release-"));
  dirs.push(root);
  const ui = join(root, "ui");
  require("node:fs").mkdirSync(ui);
  for (const [n, t] of Object.entries(files)) writeFileSync(join(ui, n), t);
  // What `build:console-host-ui` leaves: a manifest naming the protocol.
  writeFileSync(join(ui, "manifest.json"), JSON.stringify({ name: "ppm-console-ui", version: "0.0.0", minProtocol: 1, files: [] }));
  const paths: RecordPaths = { record: join(root, "ui-release.json"), signature: join(root, "ui-release.minisig") };
  return { ui, paths };
}
/** Stands in for the owner signing in a terminal: only a signature file appears. */
const sign = (ui: string) => writeFileSync(join(ui, "manifest.json.minisig"), `sig over ${readFileSync(join(ui, "manifest.json"), "utf8").length} bytes`);

describe("viewer package version at release", () => {
  test("the first release is 1.0.0 and unsigned until the owner signs it", () => {
    const { ui, paths } = setup();
    expect(prepare(ui, paths)).toEqual({ state: "changed", version: "1.0.0" });
    expect(existsSync(join(ui, "manifest.json.minisig"))).toBe(false);
    expect(JSON.parse(readFileSync(join(ui, "manifest.json"), "utf8")).version).toBe("1.0.0");
    expect(() => record(ui, paths)).toThrow("sign the package first");
  });

  test("unchanged content keeps its version, the same manifest bytes and the recorded signature", () => {
    const { ui, paths } = setup();
    prepare(ui, paths);
    sign(ui);
    const rec = record(ui, paths);
    const signedManifest = readFileSync(join(ui, "manifest.json"), "utf8");
    const signature = readFileSync(join(ui, "manifest.json.minisig"), "utf8");
    // The next release rebuilds: a fresh manifest, no signature.
    rmSync(join(ui, "manifest.json.minisig"));
    writeFileSync(join(ui, "manifest.json"), JSON.stringify({ name: "ppm-console-ui", version: "0.0.0", minProtocol: 1, files: [] }));
    expect(prepare(ui, paths)).toEqual({ state: "unchanged", version: rec.version });
    expect(readFileSync(join(ui, "manifest.json"), "utf8")).toBe(signedManifest);
    expect(readFileSync(join(ui, "manifest.json.minisig"), "utf8")).toBe(signature);
    expect(checkBundledUi(ui).ok).toBe(true);
  });

  test("changed content gets the next version and loses the old signature", () => {
    const { ui, paths } = setup();
    prepare(ui, paths);
    sign(ui);
    record(ui, paths);
    writeFileSync(join(ui, "viewer-a.js"), "2");
    expect(prepare(ui, paths)).toEqual({ state: "changed", version: "1.0.1" });
    expect(existsSync(join(ui, "manifest.json.minisig"))).toBe(false);
    sign(ui);
    expect(record(ui, paths).version).toBe("1.0.1");
  });

  test("the content hash ignores the version and file order, not the files or the protocol", () => {
    const a = { minProtocol: 1, files: [{ path: "a", size: 1, sha256: "x" }, { path: "b", size: 2, sha256: "y" }] };
    const b = { minProtocol: 1, files: [{ path: "b", size: 2, sha256: "y" }, { path: "a", size: 1, sha256: "x" }] };
    expect(contentHash(a)).toBe(contentHash(b));
    expect(contentHash({ ...a, minProtocol: 2 })).not.toBe(contentHash(a));
    expect(contentHash({ ...a, files: [a.files[0]!] })).not.toBe(contentHash(a));
  });

  test("versions step by one patch; a malformed record is refused", () => {
    expect(nextVersion("1.0.9")).toBe("1.0.10");
    expect(() => nextVersion("1.0.0-beta.1")).toThrow();
  });
});

describe("release.sh never handles the key's password", () => {
  const sh = readFileSync(join(import.meta.dir, "../../../scripts/release.sh"), "utf8");
  test("it signs only a changed package, only at a terminal, by the file's path", () => {
    expect(sh).toContain('if [ "$UI_STATE" = "changed" ]; then');
    expect(sh).toContain("[ -t 0 ] && [ -t 1 ]");
    expect(sh).toContain('--key "$PPM_CONSOLE_UI_SIGNING_KEY"');
    // A reused signature is verified against the release key before it ships; failing stops the release.
    // The branch is found by the `if` line's own indentation, so nesting the block deeper keeps the check meaningful.
    const ifAt = sh.indexOf('if [ "$UI_STATE" = "changed" ]; then');
    const indent = sh.slice(sh.lastIndexOf("\n", ifAt) + 1, ifAt);
    const reuse = sh.slice(ifAt);
    const elseBranch = reuse.slice(reuse.indexOf(`\n${indent}else\n`), reuse.indexOf(`\n${indent}fi\n`));
    expect(elseBranch.length).toBeGreaterThan(0);
    expect(elseBranch).toContain('minisign -V -q -p "$UI_PUB" -m native/ppm-console-host/ui/manifest.json -x native/ppm-console-host/ui/manifest.json.minisig');
    expect(elseBranch).toContain('fail "the reused viewer package signature does not verify with the release key."');
    // No variable holds it, no flag carries it, nothing is piped or fed into the signer.
    expect(sh).not.toMatch(/\$\{?[A-Z_]*(PASSWORD|PASSPHRASE|SECRET)\b/);
    expect(sh).not.toMatch(/--pass(word|phrase)/i);
    expect(sh).not.toMatch(/\|\s*(bun scripts\/sign-console-host-package|minisign)|(sign-console-host-package|minisign)[^\n]*<<</);
  });
});
