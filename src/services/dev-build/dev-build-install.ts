/**
 * The dev channel: build PPM from a local checkout and install it over this machine's bun global
 * install, exactly where `ppm upgrade` would put a release (`bun install -g`), then let the
 * supervisor restart into it the way it does after any upgrade. `rollbackToRelease` puts the
 * published version back. The database is never touched here: the restarted server migrates it
 * itself, after its usual pre-migration snapshot.
 *
 * Steps run through an injectable `Runner` so the sequencing is unit-tested without building.
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { DEV_BUILD_FILE, shortCommit, type DevBuild } from "../../shared/dev-build.ts";
import { bunRuntimeAdvisory } from "../bun-runtime-advisory.ts";
import { readDevBuildMarker, readPackageVersion } from "./dev-build-marker.ts";
import {
  clearDevChannelState, isInstallableVersion, nextDevChannelState, readDevChannelState, writeDevChannelState,
} from "./dev-channel-state.ts";

export type Runner = (cmd: string[], opts: { cwd?: string; showOutput?: boolean }) => Promise<{ code: number; stdout: string; stderr: string }>;

/** Runs a command with no shell. `showOutput` streams it to this terminal (the long build steps). */
export const spawnRunner: Runner = async (cmd, opts) => {
  let proc: ReturnType<typeof Bun.spawn>;
  try {
    proc = Bun.spawn({ cmd, cwd: opts.cwd, stdout: opts.showOutput ? "inherit" : "pipe", stderr: opts.showOutput ? "inherit" : "pipe" });
  } catch (e) {
    // Bun throws, rather than failing the run, when the program is not on PATH (`git`, say).
    return { code: 127, stdout: "", stderr: `${cmd[0]}: ${(e as Error).message}` };
  }
  const [stdout, stderr] = opts.showOutput
    ? ["", ""]
    : await Promise.all([new Response(proc.stdout as ReadableStream).text(), new Response(proc.stderr as ReadableStream).text()]);
  return { code: await proc.exited, stdout, stderr };
};

export interface DevChannelEnv {
  ppmDir: string;
  /** The bun global install of PPM, which `bun install -g` replaces (`bunGlobalPackageRoot`). */
  installRoot: string;
  /** The bun executable running this command, used for every bun step. */
  bunPath: string;
  bunVersion: string;
  platform: NodeJS.Platform;
  installMethod: "bun" | "npm" | "binary";
  run: Runner;
  say: (line: string) => void;
}

export type DevChannelResult<T> = { ok: true; value: T } | { ok: false; error: string };

export interface InstalledDevBuild {
  build: DevBuild;
  /** Things the person should know, such as a database already past what this build knows. */
  notes: string[];
}

/** Tarballs of dev builds live here; the bun global install refers to the newest by path. */
export const DEV_BUILDS_DIR = "dev-builds";
const KEEP_TARBALLS = 2;

function fail<T>(error: string): DevChannelResult<T> {
  return { ok: false, error };
}

const LOCK_FILE = ".lock";

function pidAlive(pid: number): boolean {
  try { process.kill(pid, 0); return true; } catch { return false; }
}

/**
 * One dev-channel command at a time per PPM folder: two would pack over each other's marker and
 * run two `bun install -g` at once. A lock left by a process that died is taken over.
 */
async function withLock<T>(env: DevChannelEnv, work: () => Promise<DevChannelResult<T>>): Promise<DevChannelResult<T>> {
  const dir = resolve(env.ppmDir, DEV_BUILDS_DIR);
  mkdirSync(dir, { recursive: true });
  const lock = resolve(dir, LOCK_FILE);
  try {
    const holder = Number(readFileSync(lock, "utf-8"));
    if (Number.isInteger(holder) && holder > 0 && holder !== process.pid && pidAlive(holder)) {
      return fail(`another dev-channel command is running (pid ${holder}). Wait for it to finish.`);
    }
  } catch { /* no lock */ }
  writeFileSync(lock, String(process.pid));
  try {
    return await work();
  } finally {
    rmSync(lock, { force: true });
  }
}

/**
 * Remove the marker even when the command is interrupted mid-pack: an exit by signal skips
 * `finally`, and a marker left in a checkout would ship in a release cut from it.
 */
async function withMarker<T>(marker: string, content: string, work: () => Promise<T>): Promise<T> {
  const cleanup = () => { rmSync(marker, { force: true }); process.exit(130); };
  process.once("SIGINT", cleanup);
  process.once("SIGTERM", cleanup);
  writeFileSync(marker, content);
  try {
    return await work();
  } finally {
    rmSync(marker, { force: true });
    process.off("SIGINT", cleanup);
    process.off("SIGTERM", cleanup);
  }
}

/** Refusals shared by both directions: a bun global install, on a Bun that does not leak. */
function preflight(env: DevChannelEnv): string | null {
  if (env.installMethod !== "bun") {
    return `the dev channel works only for a PPM installed with bun (\`bun install -g @hienlh/ppm\`); this one is a ${env.installMethod} install.`;
  }
  const advisory = bunRuntimeAdvisory(env.bunVersion, env.platform);
  return advisory ? `refusing to install on this Bun: ${advisory}` : null;
}

/** `CURRENT_SCHEMA_VERSION` in the checkout's db.service.ts, without loading it. */
export function readCheckoutSchemaVersion(checkout: string): number | null {
  try {
    const m = /export const CURRENT_SCHEMA_VERSION = (\d+);/.exec(readFileSync(resolve(checkout, "src/services/db.service.ts"), "utf-8"));
    return m ? Number(m[1]) : null;
  } catch {
    return null;
  }
}

async function git(env: DevChannelEnv, checkout: string, args: string[]): Promise<string | null> {
  const r = await env.run(["git", "-C", checkout, ...args], {});
  return r.code === 0 ? r.stdout.trim() : null;
}

/** Keep the newest `KEEP_TARBALLS` dev tarballs (the installed one among them); `keep: 0` removes all. */
export function pruneDevTarballs(ppmDir: string, keep = KEEP_TARBALLS): void {
  const dir = resolve(ppmDir, DEV_BUILDS_DIR);
  if (!existsSync(dir)) return;
  const tarballs = readdirSync(dir)
    .filter((f) => f.startsWith("ppm-dev-") && f.endsWith(".tgz"))
    .map((f) => ({ path: resolve(dir, f), at: statSync(resolve(dir, f)).mtimeMs }))
    .sort((a, b) => b.at - a.at);
  for (const t of tarballs.slice(keep)) rmSync(t.path, { force: true });
}

/** Build the checkout, pack it with a dev marker, install it globally. The caller restarts PPM. */
export async function installFromLocal(checkoutArg: string, env: DevChannelEnv): Promise<DevChannelResult<InstalledDevBuild>> {
  const refused = preflight(env);
  if (refused) return fail(refused);
  return withLock(env, () => buildAndInstall(checkoutArg, env));
}

async function buildAndInstall(checkoutArg: string, env: DevChannelEnv): Promise<DevChannelResult<InstalledDevBuild>> {
  const checkout = resolve(checkoutArg);
  let pkg: { name?: unknown; version?: unknown };
  try {
    pkg = JSON.parse(readFileSync(resolve(checkout, "package.json"), "utf-8"));
  } catch {
    return fail(`${checkout} has no package.json — give the path of a PPM checkout.`);
  }
  if (pkg.name !== "@hienlh/ppm" || typeof pkg.version !== "string") return fail(`${checkout} is not a PPM checkout.`);
  if (checkout.toLowerCase() === resolve(env.installRoot).toLowerCase()) {
    return fail(`${checkout} is the installed PPM, not a checkout to build.`);
  }
  const installedVersion = readPackageVersion(env.installRoot);
  if (!installedVersion) return fail(`no bun global install of PPM at ${env.installRoot} (\`bun install -g @hienlh/ppm\` first).`);

  const commit = await git(env, checkout, ["rev-parse", "HEAD"]);
  const branch = await git(env, checkout, ["rev-parse", "--abbrev-ref", "HEAD"]);
  if (!commit || !branch) return fail(`${checkout} is not a git checkout.`);
  const dirty = await git(env, checkout, ["status", "--porcelain", "--untracked-files=no"]);
  if (dirty === null) return fail(`could not read git status in ${checkout}.`);
  // A build must be exactly a commit, or "dev <commit>" in the UI would not say what runs.
  if (dirty) return fail(`${checkout} has uncommitted changes to tracked files. Commit them first.`);

  const build: DevBuild = {
    commit, branch, builtAt: new Date().toISOString(), baseVersion: pkg.version,
    schemaVersion: readCheckoutSchemaVersion(checkout),
  };
  env.say(`Building PPM ${pkg.version} from ${branch} @ ${shortCommit(build)} in ${checkout}`);

  const steps: { label: string; cmd: string[]; when?: boolean }[] = [
    // Only when missing: a worktree's dependencies may be a link into another checkout.
    { label: "Installing dependencies", cmd: [env.bunPath, "install", "--frozen-lockfile"], when: !existsSync(resolve(checkout, "node_modules")) },
    { label: "Building the web app", cmd: [env.bunPath, "run", "build:web"] },
    { label: "Staging Monaco", cmd: [env.bunPath, "scripts/copy-monaco.ts"] },
    { label: "Compressing web assets", cmd: [env.bunPath, "scripts/precompress-web.ts"] },
  ];
  for (const step of steps) {
    if (step.when === false) continue;
    env.say(`  ${step.label}…`);
    const r = await env.run(step.cmd, { cwd: checkout, showOutput: true });
    if (r.code !== 0) return fail(`${step.label.toLowerCase()} failed (exit ${r.code}). Nothing was installed.`);
  }

  const outDir = resolve(env.ppmDir, DEV_BUILDS_DIR);
  mkdirSync(outDir, { recursive: true });
  const filename = `ppm-dev-${shortCommit(build)}-${Date.now()}.tgz`;
  const tarball = resolve(outDir, filename);
  const marker = resolve(checkout, DEV_BUILD_FILE);
  env.say("  Packing…");
  // `--filename` takes the whole path: bun refuses it together with `--destination`.
  const packed = await withMarker(marker, JSON.stringify(build, null, 2) + "\n", () =>
    env.run([env.bunPath, "pm", "pack", "--ignore-scripts", "--quiet", "--filename", tarball], { cwd: checkout }));
  if (packed.code !== 0 || !existsSync(tarball)) return fail(`packing failed (exit ${packed.code}): ${packed.stderr.trim().slice(0, 300)}`);

  // Recorded before the install, so a half-finished install can still be rolled back.
  const notes: string[] = [];
  const state = nextDevChannelState(readDevChannelState(env.ppmDir), {
    version: installedVersion,
    isDevBuild: readDevBuildMarker(env.installRoot) !== null,
    schemaVersion: readCheckoutSchemaVersion(env.installRoot),
  });
  if (state) {
    const reached = state.maxDevSchemaVersion;
    if (reached !== null && build.schemaVersion !== null && build.schemaVersion < reached) {
      notes.push(`An earlier dev build migrated the database to schema v${reached}; this build knows v${build.schemaVersion}. ` +
        "It runs on the newer schema, and migrations it adds under those numbers will be skipped.");
    }
    writeDevChannelState(env.ppmDir, { ...state, maxDevSchemaVersion: maxOf(reached, build.schemaVersion) });
  }

  env.say(`  Installing ${filename}…`);
  const installed = await env.run([env.bunPath, "install", "-g", "--no-cache", tarball], {});
  if (installed.code !== 0) return fail(`bun install failed (exit ${installed.code}): ${installed.stderr.trim().slice(0, 300)}`);

  if (readDevBuildMarker(env.installRoot)?.commit !== commit) {
    return fail(`installed, but ${env.installRoot} does not carry the new build's marker — does bun keep its global packages elsewhere?`);
  }
  pruneDevTarballs(env.ppmDir);
  return { ok: true, value: { build, notes } };
}

/** "v90", or "v90–v92" when it spans several. */
function schemaRange(from: number, to: number): string {
  return from === to ? `v${from}` : `v${from}–v${to}`;
}

function maxOf(a: number | null, b: number | null): number | null {
  if (a === null) return b;
  if (b === null) return a;
  return Math.max(a, b);
}

export interface RollbackOutcome {
  version: string;
  /** Set when the dev build migrated the database past what the release knows. */
  schemaNote: string | null;
}

/** Reinstall the published version (the one recorded, or `explicitVersion`). The caller restarts PPM. */
export async function rollbackToRelease(explicitVersion: string | undefined, env: DevChannelEnv): Promise<DevChannelResult<RollbackOutcome>> {
  const refused = preflight(env);
  if (refused) return fail(refused);
  return withLock(env, () => reinstallRelease(explicitVersion, env));
}

async function reinstallRelease(explicitVersion: string | undefined, env: DevChannelEnv): Promise<DevChannelResult<RollbackOutcome>> {
  const state = readDevChannelState(env.ppmDir);
  const running = readDevBuildMarker(env.installRoot);
  if (explicitVersion !== undefined && !isInstallableVersion(explicitVersion)) return fail(`"${explicitVersion}" is not a published version.`);
  if (!explicitVersion && !running) {
    // The record is kept: an install that broke halfway leaves no marker yet still needs it.
    // The next dev build over a release replaces it anyway.
    const hint = state ? ` To reinstall v${state.rollbackVersion} anyway: ppm upgrade --rollback ${state.rollbackVersion}` : "";
    return fail(`the installed PPM (v${readPackageVersion(env.installRoot) ?? "?"}) is not a dev build — nothing to roll back.${hint}`);
  }
  const target = explicitVersion ?? state?.rollbackVersion;
  if (!target) return fail("no release is recorded for this machine. Name one: `ppm upgrade --rollback <version>`.");

  env.say(`Installing @hienlh/ppm@${target} from npm…`);
  // `--force`: a dev build carries its base version, so to bun the release is already there and
  // a plain install only rewrites the manifest, leaving the dev build's files in place.
  const r = await env.run([env.bunPath, "install", "-g", "--no-cache", "--force", `@hienlh/ppm@${target}`], {});
  if (r.code !== 0) return fail(`bun install failed (exit ${r.code}): ${r.stderr.trim().slice(0, 300)}`);
  if (readDevBuildMarker(env.installRoot) || readPackageVersion(env.installRoot) !== target) {
    return fail(`installed, but ${env.installRoot} is not @hienlh/ppm@${target} — does bun keep its global packages elsewhere?`);
  }

  const devSchema = maxOf(state?.maxDevSchemaVersion ?? null, running?.schemaVersion ?? null);
  // Read from the release now installed, whichever version it is.
  const releaseSchema = readCheckoutSchemaVersion(env.installRoot);
  const schemaNote = devSchema !== null && releaseSchema !== null && devSchema > releaseSchema
    ? `Dev builds migrated the database to schema v${devSchema}; v${target} knows v${releaseSchema}. It starts on the newer ` +
      `schema, and a later release skips any migration numbered ${schemaRange(releaseSchema + 1, devSchema)}. Unless those migrations ` +
      "are on main and will ship unchanged, `ppm restore` the snapshot taken before them (`ppm restore --list`)."
    : null;
  clearDevChannelState(env.ppmDir);
  pruneDevTarballs(env.ppmDir, 0);
  return { ok: true, value: { version: target, schemaNote } };
}
