#!/usr/bin/env bun
/**
 * Signs a PPM Console Host package (security design D15, D17): writes `manifest.json` for a flat
 * folder of files and signs it with minisign, giving `manifest.json.minisig`. The core accepts the
 * folder on `stage-ui` / `stage-core` only if that signature verifies against a release key built
 * into it.
 *
 *   bun scripts/sign-console-host-package.ts <folder> --name ppm-console-ui|ppm-console-host \
 *     --version 1.2.3 --key <minisign secret key> [--pub <minisign public key>] [--min-protocol 1]
 *   bun scripts/sign-console-host-package.ts <folder> --name ... --version ... --dry-run
 *
 * The secret key is encrypted with a password, and minisign asks for it itself, on the terminal. This
 * script never reads, passes or stores the password, and refuses to run without an interactive
 * terminal, so no other program (an AI chat included) can type it in. `--dry-run` only writes the
 * manifest.
 */
import { createHash } from "node:crypto";
import { existsSync, lstatSync, readdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

// The core's own limits and name rule (src/ui_package.rs), so a package it would refuse is refused here.
const MAX_FILES = 64;
const MAX_FILE_BYTES = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES = 32 * 1024 * 1024;
const NAMES = ["ppm-console-ui", "ppm-console-host"] as const;
const MANIFEST = "manifest.json";
const SIGNATURE = "manifest.json.minisig";

function fail(message: string): never {
  console.error(`sign-console-host-package: ${message}`);
  process.exit(1);
}

function validName(name: string): boolean {
  return (
    name.length > 0 &&
    name.length <= 100 &&
    !name.startsWith(".") &&
    !name.includes("..") &&
    /^[A-Za-z0-9._-]+$/.test(name) &&
    name.toLowerCase() !== MANIFEST &&
    name.toLowerCase() !== SIGNATURE
  );
}

function validVersion(v: string): boolean {
  return /^\d+\.\d+\.\d+(-[A-Za-z0-9]+(\.[A-Za-z0-9]+)*)?$/.test(v);
}

function parseArgs(argv: string[]) {
  const out: Record<string, string | boolean> = {};
  const rest: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--dry-run") out.dryRun = true;
    else if (a.startsWith("--")) {
      const value = argv[++i];
      if (value === undefined) fail(`${a} needs a value`);
      out[a.slice(2)] = value;
    } else rest.push(a);
  }
  return { folder: rest[0], opts: out };
}

/** The manifest for `folder`: every plain file, flat, with size and SHA-256. */
export function buildManifest(folder: string, name: string, version: string, minProtocol: number) {
  const files: { path: string; size: number; sha256: string }[] = [];
  let total = 0;
  for (const entry of readdirSync(folder).sort()) {
    if (entry === MANIFEST || entry === SIGNATURE) continue;
    const full = join(folder, entry);
    const st = lstatSync(full);
    if (st.isSymbolicLink() || !st.isFile()) fail(`${entry} is not a plain file (links and folders are not allowed)`);
    if (!validName(entry)) fail(`file name ${JSON.stringify(entry)} is not allowed`);
    if (st.size > MAX_FILE_BYTES) fail(`${entry} is larger than ${MAX_FILE_BYTES} bytes`);
    total += st.size;
    if (total > MAX_TOTAL_BYTES) fail("the package is larger than the core accepts");
    files.push({ path: entry, size: st.size, sha256: createHash("sha256").update(readFileSync(full)).digest("hex") });
  }
  if (files.length === 0 || files.length > MAX_FILES) fail(`${files.length} files; the core accepts 1-${MAX_FILES}`);
  if (name === "ppm-console-ui" && !files.some((f) => f.path === "index.html")) fail("a viewer package needs index.html");
  if (name === "ppm-console-host" && !files.some((f) => f.path === "ppm-console-host.exe")) fail("a core package needs ppm-console-host.exe");
  return { name, version, minProtocol, files };
}

function main() {
  const { folder, opts } = parseArgs(process.argv.slice(2));
  if (!folder) fail("usage: <folder> --name ppm-console-ui|ppm-console-host --version X.Y.Z --key <secret key> [--pub <public key>] [--min-protocol N] [--dry-run]");
  const dir = resolve(folder);
  const name = String(opts.name ?? "");
  const version = String(opts.version ?? "");
  const minProtocol = Number(opts["min-protocol"] ?? 1);
  if (!NAMES.includes(name as (typeof NAMES)[number])) fail(`--name must be one of ${NAMES.join(", ")}`);
  if (!validVersion(version)) fail("--version must look like 1.2.3 or 1.2.3-beta.1");
  if (!Number.isInteger(minProtocol) || minProtocol < 1) fail("--min-protocol must be a whole number from 1");

  const manifest = buildManifest(dir, name, version, minProtocol);
  const text = JSON.stringify(manifest, null, 2) + "\n";
  const sig = join(dir, SIGNATURE);
  if (existsSync(sig)) unlinkSync(sig); // never leave a signature over an older manifest
  writeFileSync(join(dir, MANIFEST), text);
  const manifestHash = createHash("sha256").update(text).digest("hex");
  console.log(`manifest.json written: ${manifest.files.length} files, ${name} ${version}, SHA-256 ${manifestHash}`);
  if (opts.dryRun) {
    console.log("dry run: not signed.");
    return;
  }

  const key = opts.key ? resolve(String(opts.key)) : "";
  if (!key || !existsSync(key)) fail("--key <minisign secret key file> is required");
  if (!process.stdin.isTTY || !process.stdout.isTTY) fail("run this in an interactive terminal: minisign asks for the key's password there, and only a person types it");
  const which = spawnSync("minisign", ["-v"], { encoding: "utf8" });
  if (which.error) fail("minisign is not installed (https://jedisct1.github.io/minisign/)");

  // minisign prompts for the password on the terminal itself; stdio is inherited and nothing is piped in.
  const signed = spawnSync("minisign", ["-S", "-s", key, "-m", join(dir, MANIFEST), "-x", sig, "-t", `ppm ${name} ${version}`], { stdio: "inherit" });
  if (signed.status !== 0 || !existsSync(sig)) fail("minisign did not sign the manifest");
  if (opts.pub) {
    const verified = spawnSync("minisign", ["-V", "-p", resolve(String(opts.pub)), "-m", join(dir, MANIFEST), "-x", sig], { stdio: "inherit" });
    if (verified.status !== 0) fail("the signature does not verify with the public key given");
  }
  console.log(`signed: ${sig}`);
}

if (import.meta.main) main();
