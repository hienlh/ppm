#!/usr/bin/env bun
/**
 * The Console Host viewer package's own version, for `scripts/release.sh` (security design D15, D17).
 *
 * The package ships with every PPM release, but it has a version of its own that moves only when
 * its content does, so the owner signs it only then. `native/ppm-console-host/ui-release.json`
 * records the last signed package (version, a hash of its content, the hash of its manifest) and
 * `ui-release.minisig` keeps that manifest's signature.
 *
 *   bun scripts/console-host-ui-release.ts prepare
 *     After `build:console-host-ui`. Writes the manifest the signing script would write. Content
 *     unchanged: the recorded version, byte-identical manifest, the recorded signature put back
 *     beside it. Changed: the next version and no signature. Prints `UI_STATE=unchanged|changed`
 *     and `UI_VERSION=<version>` as its last two lines.
 *   bun scripts/console-host-ui-release.ts record
 *     After the owner signed a changed package (`scripts/sign-console-host-package.ts`): stores the
 *     new version, hashes and signature so the next release reuses them.
 *
 * Nothing here touches a key: signing is the owner's, in a terminal, through minisign.
 */
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { buildManifest } from "./sign-console-host-package.ts";

const ROOT = resolve(import.meta.dir, "..");
export const UI_DIR = join(ROOT, "native/ppm-console-host/ui");
export const RECORD = join(ROOT, "native/ppm-console-host/ui-release.json");
export const RECORDED_SIGNATURE = join(ROOT, "native/ppm-console-host/ui-release.minisig");
const MANIFEST = "manifest.json";
const SIGNATURE = "manifest.json.minisig";

export interface UiRelease { version: string; contentHash: string; manifestSha256: string }
/** Where the last signed package is recorded; tests point these at a scratch folder. */
export interface RecordPaths { record: string; signature: string }
const DEFAULT_PATHS: RecordPaths = { record: RECORD, signature: RECORDED_SIGNATURE };

/** What the package holds: its files and the oldest protocol it accepts, not its version. */
export function contentHash(m: { minProtocol: number; files: { path: string; size: number; sha256: string }[] }): string {
  const files = [...m.files].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0)).map((f) => [f.path, f.size, f.sha256]);
  return createHash("sha256").update(JSON.stringify({ minProtocol: m.minProtocol, files })).digest("hex");
}

/** 1.2.3 → 1.2.4. A package version has no pre-release part. */
export function nextVersion(v: string): string {
  const m = /^(\d+)\.(\d+)\.(\d+)$/.exec(v);
  if (!m) throw new Error(`recorded viewer package version ${JSON.stringify(v)} is not X.Y.Z`);
  return `${m[1]}.${m[2]}.${Number(m[3]) + 1}`;
}

/** Exactly the bytes the signing script writes, so an unchanged package's old signature still verifies. */
export function manifestText(dir: string, version: string, minProtocol: number): string {
  return JSON.stringify(buildManifest(dir, "ppm-console-ui", version, minProtocol), null, 2) + "\n";
}

const sha256 = (s: string) => createHash("sha256").update(s).digest("hex");

function readRecord(paths: RecordPaths): UiRelease | null {
  if (!existsSync(paths.record)) return null;
  const r = JSON.parse(readFileSync(paths.record, "utf8")) as UiRelease;
  if (!/^\d+\.\d+\.\d+$/.test(r.version) || !/^[0-9a-f]{64}$/.test(r.contentHash) || !/^[0-9a-f]{64}$/.test(r.manifestSha256)) {
    throw new Error(`${paths.record} is malformed`);
  }
  return r;
}

export function prepare(dir = UI_DIR, paths: RecordPaths = DEFAULT_PATHS): { state: "unchanged" | "changed"; version: string } {
  const built = JSON.parse(readFileSync(join(dir, MANIFEST), "utf8")) as { minProtocol?: unknown };
  const minProtocol = Number.isInteger(built.minProtocol) ? (built.minProtocol as number) : 1;
  const probe = buildManifest(dir, "ppm-console-ui", "0.0.0", minProtocol);
  const hash = contentHash(probe);
  const rec = readRecord(paths);
  const sig = join(dir, SIGNATURE);
  if (rec && rec.contentHash === hash && existsSync(paths.signature)) {
    const text = manifestText(dir, rec.version, minProtocol);
    if (sha256(text) !== rec.manifestSha256) throw new Error("same content but a different manifest: the signed one cannot be reused");
    writeFileSync(join(dir, MANIFEST), text);
    copyFileSync(paths.signature, sig);
    return { state: "unchanged", version: rec.version };
  }
  const version = rec ? nextVersion(rec.version) : "1.0.0";
  writeFileSync(join(dir, MANIFEST), manifestText(dir, version, minProtocol));
  if (existsSync(sig)) unlinkSync(sig); // never a signature over a manifest it was not made for
  return { state: "changed", version };
}

export function record(dir = UI_DIR, paths: RecordPaths = DEFAULT_PATHS): UiRelease {
  const text = readFileSync(join(dir, MANIFEST), "utf8");
  const m = JSON.parse(text) as { version: string; minProtocol: number; files: { path: string; size: number; sha256: string }[] };
  const sig = join(dir, SIGNATURE);
  if (!existsSync(sig)) throw new Error("no manifest.json.minisig: sign the package first");
  const rec: UiRelease = { version: m.version, contentHash: contentHash(m), manifestSha256: sha256(text) };
  writeFileSync(paths.record, JSON.stringify(rec, null, 2) + "\n");
  copyFileSync(sig, paths.signature);
  return rec;
}

if (import.meta.main) {
  const cmd = process.argv[2];
  try {
    if (cmd === "prepare") {
      const r = prepare();
      console.log(`UI_STATE=${r.state}`);
      console.log(`UI_VERSION=${r.version}`);
    } else if (cmd === "record") {
      const r = record();
      console.log(`recorded viewer package ${r.version}`);
    } else {
      console.error("usage: bun scripts/console-host-ui-release.ts prepare|record");
      process.exit(2);
    }
  } catch (e) {
    console.error(`console-host-ui-release: ${(e as Error).message}`);
    process.exit(1);
  }
}
