#!/usr/bin/env bun
// Lays out the npm packages the Rust build is released as (anh, card 7cc8d315), esbuild-style:
//
//   <NPM_PACKAGE>             bin/ppm.js, a shim run by bun (as TS 0.27's `ppm` was; node is not needed) that runs
//                             the binary of this machine's platform package;
//                             src/services/supervisor.ts and src/index.ts, the TS build's entry files, which
//                             autostart units written by TS 0.27 still run under bun: both start the same binary
//                             (`tsEntryLauncher`); `os` limited to the systems a release supports (`MAIN_OS`);
//                             one optionalDependency per platform built, so npm installs only the matching one;
//                             and the Claude Agent SDK, pinned exactly, as a dependency the SDK host loads
//   <NPM_PACKAGE>-<platform>  `os`/`cpu` set; ppm[.exe], ppm-walk[.exe] and web/ — the layout the updater
//                             (`ops/upgrade.rs` `apply_binary_upgrade`) unpacks and swaps — the Console Host's
//                             signed viewer page as console-host/ui/ in the win32 package only, and app/: the
//                             extension host, its worker, the converters and the SDK host bundled to `.js`, and
//                             the extensions
//                             PPM ships (`packages/ext-git-graph`), which the server finds beside its binary
//                             (`ppm-server/src/app_files.rs`) whatever directory it is started from
//
// Bundling needs the checkout's dependencies installed (`bun install`), as building the web UI does.
//
// The name is read from `NPM_PACKAGE` in ppm-server/src/ops/upgrade.rs and the version from ppm-server/Cargo.toml,
// so the packages and the updater can never disagree.
//
// This script never publishes, logs in, or talks to the npm registry. `--dry-run` runs `npm pack --offline` into a
// scratch folder with an empty npm user config. Publishing waits for anh's OK on a card.
//
//   bun scripts/npm-packages.ts --bin linux-x64=target/release/ppm-server \
//       [--walk linux-x64=target/release/ppm-walk] [--bin win32-x64=…] [--web dist/web] [--out DIR] [--dry-run | --pack]
//       [--partial]
//
// `--pack` (with `--out`) packs the packages into `<out>/tarballs` as `--dry-run` does: the tarballs the publish
// workflow publishes, with `scripts/npm-publish.sh`. It needs a `--bin` for every platform in `PLATFORMS`: a main package
// missing one would install, on that platform, a launcher with no binary, and PPM 0.27.0-0.27.3 offer such a release
// with no check of their own (ppm/393 decided the release refuses it). `--partial` lifts that for a test candidate or a
// CI artifact that is never published as it is.
//
// `--stage` (with `--out`, never with `--dry-run`) makes each platform folder a release folder that runs as it is, the
// way one is staged under ~/.local/share/ppm-rs-release/: npm is not there to install the main package's dependency,
// so the pinned SDK is copied from the checkout's node_modules into `<folder>/node_modules/` beside app/, and the
// staged SDK host is started once and must answer `hello` with that SDK, or staging fails. `--check-staged DIR` runs
// that check alone on a folder staged earlier.

import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";

const repo = resolve(import.meta.dir, "..");

/** npm's `process.platform`-`process.arch` names, the suffix of each platform package (`npm_platform_for` in upgrade.rs). */
export const PLATFORMS = {
  "linux-x64": { os: "linux", cpu: "x64", exe: "" },
  "linux-arm64": { os: "linux", cpu: "arm64", exe: "" },
  "darwin-arm64": { os: "darwin", cpu: "arm64", exe: "" },
  "darwin-x64": { os: "darwin", cpu: "x64", exe: "" },
  "win32-x64": { os: "win32", cpu: "x64", exe: ".exe" },
} as const;
export type Platform = keyof typeof PLATFORMS;

/** The command the main package installs: the TS build's, so scripts and habits keep working (anh, 2026-12-09). */
const BIN_NAME = "ppm";

/**
 * The systems the main package installs on: every system a platform package exists for. Windows joined with its
 * win32-x64 package (ppm/285, route B: 0.28.0 ships for Windows too). A system left out here is refused by npm
 * (EBADPLATFORM) and skipped by `bun install -g` (which exits 0; tests/packaging/npm-main-os-refusal.sh), leaving its TS
 * install in place; `--pack` refuses a main package that lists a system without every platform package (`requireEvery`).
 */
export const MAIN_OS = ["darwin", "linux", "win32"];

/**
 * The TS build's entry files, kept at the same paths in the main package. TS 0.27's autostart runs them under bun:
 * systemd and launchd run `<bun> run <pkg>/src/services/supervisor.ts __supervise__ <port> <host> …`, and Windows'
 * task runs `<bun> run <pkg>/src/index.ts __ensure_supervisor__` (`autostart-generator.ts` `buildExecCommand`), so
 * after an upgrade those units land here, and so does TS's own self-replace, which runs its original argv again.
 */
export const TS_ENTRY_FILES = ["src/services/supervisor.ts", "src/index.ts"];

/**
 * Modules a TS 0.27 supervisor still `await import()`s on its way out of an upgrade, after npm or bun has replaced its
 * package with this one, kept at their paths as inert stand-ins: `cloud-ws.service.ts` just before `process.exit(0)`
 * under systemd and launchd (0.27.0–0.27.2 `selfReplace`, b22b8718 supervisor.ts:2047, to disconnect PPM Cloud), and
 * `ppm-instance-locks.ts` when it hands over without a service manager (:2105, and :1962 when that fails). On Bun 1.3
 * an import of a file that is gone never settles — neither resolves nor rejects, so its `catch {}` never runs — and
 * 0.27 hangs with the port dead instead of exiting, so the new build never starts (ppm/95 T11,
 * tests/packaging/ts-upgrade-container.sh A). Each stand-in exports what any 0.27 caller takes from it, as no-ops,
 * and imports nothing: a stand-in that pulled in another missing file would hang the same way. The Rust build has its
 * own Cloud connection and instance locks.
 */
export const TS_IMPORT_STANDINS: Record<string, string> = {
  "src/services/cloud-ws.service.ts": `// Stand-in kept for TS 0.27 supervisors that import it while handing over to the Rust build (scripts/npm-packages.ts).
export function connect(_opts?: unknown): void {}
export function disconnect(): void {}
export function send(_msg?: unknown): void {}
export function onCommand(_handler?: unknown): void {}
export function isConnected(): boolean {
  return false;
}
`,
  "src/services/ppm-instance-locks.ts": `// Stand-in kept for TS 0.27 supervisors that import it while handing over to the Rust build (scripts/npm-packages.ts).
export function handOffSupervisorInstance(): void {}
export async function reclaimSupervisorInstance(): Promise<null> {
  return null;
}
`,
};

export function readPackageName(): string {
  const src = readFileSync(join(repo, "ppm-server/src/ops/upgrade.rs"), "utf8");
  const m = src.match(/^pub const NPM_PACKAGE: &str = "([^"]+)";$/m);
  if (!m) throw new Error("NPM_PACKAGE not found in ppm-server/src/ops/upgrade.rs");
  return m[1];
}

export function readVersion(): string {
  const toml = readFileSync(join(repo, "ppm-server/Cargo.toml"), "utf8");
  const pkg = toml.split(/^\[/m).find((s) => s.startsWith("package]"));
  const m = pkg?.match(/^version\s*=\s*"([^"]+)"$/m);
  if (!m) throw new Error("version not found in ppm-server/Cargo.toml [package]");
  return m[1];
}

/** `@scope/name` → `name`, the folder and tarball stem npm uses. */
const stem = (name: string) => name.replace(/^@[^/]+\//, "").replace(/\//g, "-");

function parseArgs(argv: string[]) {
  const bins = new Map<Platform, string>();
  const walks = new Map<Platform, string>();
  let web = join(repo, "dist/web");
  let out: string | null = null;
  let dryRun = false;
  let stage = false;
  let packOut = false;
  let partial = false;
  const pair = (flag: string, value: string | undefined): [Platform, string] => {
    const m = value?.match(/^([a-z0-9]+-[a-z0-9]+)=(.+)$/);
    if (!m || !(m[1] in PLATFORMS)) {
      throw new Error(`${flag} wants <platform>=<path>, platform one of ${Object.keys(PLATFORMS).join(", ")}; got ${value}`);
    }
    return [m[1] as Platform, resolve(m[2])];
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--bin") bins.set(...pair(a, argv[++i]));
    else if (a === "--walk") walks.set(...pair(a, argv[++i]));
    else if (a === "--web") web = resolve(argv[++i]);
    else if (a === "--out") out = resolve(argv[++i]);
    else if (a === "--dry-run") dryRun = true;
    else if (a === "--pack") packOut = true;
    else if (a === "--stage") stage = true;
    else if (a === "--partial") partial = true;
    else throw new Error(`unknown argument ${a}`);
  }
  if (bins.size === 0) throw new Error("no --bin given");
  for (const p of walks.keys()) if (!bins.has(p)) throw new Error(`--walk ${p} without --bin ${p}`);
  for (const [p, bin] of bins) requireReleasableBinary(bin, `--bin ${p}`);
  if (!out && !dryRun) throw new Error("--out is required unless --dry-run (which packs into a scratch folder)");
  if (stage && (dryRun || !out)) throw new Error("--stage lays out release folders: it needs --out and cannot be a --dry-run (packages never carry the SDK)");
  if (packOut && (!out || stage)) throw new Error("--pack packs the packages into <out>/tarballs: it needs --out and cannot be a --stage");
  if (packOut && !partial) requireEvery(bins);
  return { bins, walks, web, out, dryRun, stage, pack: packOut };
}

/** A packed release has a binary for every platform (see `--pack` in the header); `--partial` lifts this. */
export function requireEvery(bins: Map<string, string>) {
  const missing = (Object.keys(PLATFORMS) as Platform[]).filter((p) => !bins.has(p));
  if (missing.length) {
    throw new Error(
      `--pack needs a --bin for every platform, and ${missing.join(", ")} has none: a main package without them installs a ` +
        "launcher with no binary there, and PPM 0.27.0-0.27.3 offer it without checking. Build them, or pass --partial for " +
        "a candidate that is never published as it is",
    );
  }
}

function requireFile(path: string, what: string) {
  if (!existsSync(path) || !statSync(path).isFile()) throw new Error(`${what} is not a file: ${path}`);
}

// A `--features contract-tests` build reads PPM_RS_TEST_NPM_PACKAGE, which points its updater at any package: only
// an ordinary build may be released (`upgrade.rs`).
const CONTRACT_TEST_MARK = "PPM_RS_TEST_NPM_PACKAGE";

function requireReleasableBinary(path: string, what: string) {
  requireFile(path, what);
  if (readFileSync(path).includes(CONTRACT_TEST_MARK)) {
    throw new Error(`${what} is a contract-test build (it reads ${CONTRACT_TEST_MARK}); build it without --features contract-tests: ${path}`);
  }
}

/**
 * The main package's copy of `scripts/npm-launcher/missing-platform-selfheal.cjs`: what a launcher runs when this
 * machine has no binary (none built for it, or npm installed the main package without its platform package).
 */
export const SELFHEAL_FILE = "bin/missing-platform-selfheal.cjs";
const SELFHEAL_SOURCE = join(repo, "scripts/npm-launcher/missing-platform-selfheal.cjs");

/** The two sentences a launcher says when it has no binary, as JS expressions over `key` and `entry`. */
const noBuildProblem = (name: string, version: string) =>
  `"${name} ${version} has no prebuilt binary for " + key + " (built: " + Object.keys(PLATFORMS).join(", ") + ")"`;
const notInstalledProblem = (version: string) =>
  `entry[0] + "@${version} is not installed (npm skipped the optional dependency: --omit=optional, or the registry did not have it yet)"`;

function shim(name: string, version: string, platforms: Platform[]): string {
  const table = Object.fromEntries(platforms.map((p) => [`${PLATFORMS[p].os} ${PLATFORMS[p].cpu}`, [`${name}-${p}`, `ppm${PLATFORMS[p].exe}`]]));
  return `#!/usr/bin/env bun
"use strict";
// Runs the ppm binary from this machine's platform package (an optionalDependency of ${name}).
const { spawnSync } = require("node:child_process");
const { join } = require("node:path");
const PLATFORMS = ${JSON.stringify(table, null, 2)};
const key = process.platform + " " + process.arch;
const entry = PLATFORMS[key];
let bin;
let args = process.argv.slice(2);
let env = process.env;
// No binary for this machine: go back to the last TS release once, and run its \`ppm\` instead (${SELFHEAL_FILE}).
function noBinary(problem) {
  const healed = require("./missing-platform-selfheal.cjs").heal({ packageRoot: join(__dirname, ".."), installedVersion: "${version}", problem, entry: "bin", args });
  if (healed.exitCode !== undefined) process.exit(healed.exitCode);
  [bin, ...args] = healed.run;
  env = healed.env;
}
if (!entry) noBinary(${noBuildProblem(name, version)});
else {
  try {
    bin = require.resolve(entry[0] + "/" + entry[1]);
  } catch {
    noBinary(${notInstalledProblem(version)});
  }
}
const result = spawnSync(bin, args, { stdio: "inherit", windowsHide: false, env });
if (result.error) {
  console.error("ppm: could not start " + bin + ": " + result.error.message);
  process.exit(1);
}
if (result.signal) process.kill(process.pid, result.signal);
process.exit(result.status === null ? 1 : result.status);
`;
}

/**
 * One of the TS entry files: runs this machine's binary with the same arguments, as a child that stays attached.
 * - Signals the launcher gets (systemd's stop, `ppm`'s SIGUSR1/SIGUSR2 to the supervisor PID) are passed on, and the
 *   launcher ends the way the binary did: its exit code, or the same signal.
 * - `NOTIFY_SOCKET` passes through, and `PPM_SHIM_PID` names the launcher: the supervisor sends `MAINPID=<its pid>`
 *   with `READY=1` when its parent is that launcher (`supervisor/sd_notify.rs` `ready_state`), so systemd watches and
 *   signals the binary, not bun.
 * - `PPM_SHIM_ENTRY` is the file that was run, for diagnosis. Being started by the launcher (`launched_by_shim`) is
 *   what lets the supervisor rewrite a TS-era unit or plist to run the binary itself (ppm/95 T3); the binary reads both
 *   variables once at start and removes them, so none of its children inherits them.
 */
export function tsEntryLauncher(name: string, version: string, platforms: Platform[], entry: string): string {
  const table = Object.fromEntries(platforms.map((p) => [`${PLATFORMS[p].os} ${PLATFORMS[p].cpu}`, [`${name}-${p}`, `ppm${PLATFORMS[p].exe}`]]));
  const up = "../".repeat(entry.split("/").length - 1);
  return `// ${entry} of ${name}: TS 0.27 installs started PPM from this file under bun, and their autostart units still do.
// It runs the Rust build's binary from this machine's platform package (an optionalDependency of ${name}).
import { spawn } from "node:child_process";
import { createRequire } from "node:module";
import { constants } from "node:os";
import { join } from "node:path";

const PLATFORMS: Record<string, [string, string]> = ${JSON.stringify(table, null, 2)};
const key = process.platform + " " + process.arch;
const entry = PLATFORMS[key];
const load = createRequire(import.meta.url);
let bin = "";
let args = process.argv.slice(2);
let env: Record<string, string | undefined> = { ...process.env, PPM_SHIM_PID: String(process.pid), PPM_SHIM_ENTRY: import.meta.path };
// No binary for this machine: go back to the last TS release once, and run this same file of it (${SELFHEAL_FILE}).
function noBinary(problem: string): void {
  const healed = load("${up}${SELFHEAL_FILE}").heal({ packageRoot: join(import.meta.dir, "${up || "."}"), installedVersion: "${version}", problem, entry: import.meta.path, args });
  if (healed.exitCode !== undefined) process.exit(healed.exitCode);
  [bin, ...args] = healed.run;
  env = healed.env;
}
if (!entry) noBinary(${noBuildProblem(name, version)});
else {
  try {
    bin = load.resolve(entry[0] + "/" + entry[1]);
  } catch {
    noBinary(${notInstalledProblem(version)});
  }
}
const child = spawn(bin, args, {
  stdio: "inherit",
  env,
  windowsHide: true,
});
const FORWARDED: NodeJS.Signals[] = process.platform === "win32" ? ["SIGTERM", "SIGINT"] : ["SIGTERM", "SIGINT", "SIGHUP", "SIGUSR1", "SIGUSR2"];
for (const sig of FORWARDED) {
  process.on(sig, () => {
    try {
      child.kill(sig);
    } catch {}
  });
}
child.on("error", (e) => {
  console.error("ppm: could not start " + bin + ": " + e.message);
  process.exit(1);
});
child.on("exit", (code, signal) => {
  if (signal) {
    // End the same way: the default action of the signal, or its shell-style code if that does not end us.
    for (const sig of FORWARDED) process.removeAllListeners(sig);
    process.kill(process.pid, signal);
    setTimeout(() => process.exit(128 + (constants.signals[signal] ?? 0)), 1000);
    return;
  }
  process.exit(code ?? 1);
});
`;
}

/**
 * The main package's launchers in folder `main`: `bin/ppm.js`, the TS entry files, and the self-heal they call when
 * this machine has no binary. Also used by tests/packaging/selfheal-repack-main.ts on an already packed main package.
 */
export function writeLaunchers(main: string, name: string, version: string, platforms: Platform[]) {
  mkdirSync(join(main, "bin"), { recursive: true });
  writeFileSync(join(main, "bin/ppm.js"), shim(name, version, platforms));
  chmodSync(join(main, "bin/ppm.js"), 0o755);
  copyFileSync(SELFHEAL_SOURCE, join(main, SELFHEAL_FILE));
  for (const entry of TS_ENTRY_FILES) {
    mkdirSync(dirname(join(main, entry)), { recursive: true });
    writeFileSync(join(main, entry), tsEntryLauncher(name, version, platforms, entry));
  }
}

/** The scripts the server runs with bun, bundled with everything they import (`app_files::script` finds them). */
const APP_ENTRIES = [
  "scripts/extension-host/main.ts",
  "src/services/extension-host-worker.ts",
  "scripts/converters/docx.mjs",
  "scripts/converters/draft.ts",
  "scripts/converters/spec-view.ts",
  // The SDK host and its Worker (docs/design/sdk-host.md §4, option C). The SDK itself is not bundled: the host
  // resolves it at run time from node_modules up the tree, where npm installs the main package's dependency.
  "scripts/sdk-host/main.ts",
  "scripts/sdk-host/session-worker.ts",
  // Voice replies: one process per reply reads the text aloud with sherpa-onnx over bun:ffi (speech/tts/runner.rs).
  "scripts/tts-synth/main.ts",
];
/** The SDK the host must load, pinned exactly; the main package depends on it. */
export const SDK_PACKAGE = "@anthropic-ai/claude-agent-sdk";

/**
 * The exact SDK version: the checkout's package.json pin, which must be the one the host checks in `hello`
 * (`SDK_VERSION` in ppm-sdk-host/src/host.rs), so an install never loads an SDK the server refuses.
 */
export function readSdkVersion(): string {
  const pin = JSON.parse(readFileSync(join(repo, "package.json"), "utf8")).dependencies?.[SDK_PACKAGE];
  const rust = readFileSync(join(repo, "ppm-sdk-host/src/host.rs"), "utf8").match(/^pub const SDK_VERSION: &str = "([^"]+)";$/m)?.[1];
  if (!pin || !/^\d+\.\d+\.\d+$/.test(pin)) throw new Error(`package.json must pin ${SDK_PACKAGE} to an exact version, got ${pin}`);
  if (pin !== rust) throw new Error(`package.json pins ${SDK_PACKAGE} ${pin} but the SDK host expects ${rust} (ppm-sdk-host/src/host.rs)`);
  return pin;
}
/** Copies the checkout's SDK, which must be the pin, into `<dir>/node_modules/` beside app/. Only the SDK package: the
 * host loads `sdk.mjs` alone (it imports Node built-ins only), and the CLI it runs is the one Rust resolves. */
export function stageSdk(dir: string, version: string) {
  const from = join(repo, "node_modules", SDK_PACKAGE);
  const found = existsSync(join(from, "package.json")) ? JSON.parse(readFileSync(join(from, "package.json"), "utf8")).version : null;
  if (found !== version) {
    throw new Error(`the checkout's ${SDK_PACKAGE} is ${found ?? "not installed"}, not the pin ${version}: run \`bun install\``);
  }
  cpSync(from, join(dir, "node_modules", SDK_PACKAGE), { recursive: true, dereference: true });
}

/**
 * Starts the staged SDK host as the server does (no env file, no auto-install, an empty bunfig, a cleared env) with its
 * stdin closed, and requires its `hello` to name `version`, loaded from this folder's own node_modules: what turning
 * the switch on needs, so a folder without it fails here rather than with "could not load SDK" in a chat.
 */
export function checkStagedSdk(dir: string, version: string) {
  const host = join(dir, "app/scripts/sdk-host/main.js");
  requireFile(host, "the SDK host");
  const own = join(dir, "node_modules", SDK_PACKAGE, "package.json");
  requireFile(own, `${SDK_PACKAGE} beside app/`);
  const scratch = mkdtempSync(join(tmpdir(), "ppm-stage-check-"));
  const bunfig = join(scratch, "bunfig.toml");
  writeFileSync(bunfig, "");
  const r = Bun.spawnSync(["bun", `--config=${bunfig}`, "--no-env-file", "--no-install", host], {
    cwd: scratch,
    env: { PATH: process.env.PATH ?? "", PPM_RS_HOME: scratch },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: 30_000,
  });
  const first = r.stdout.toString().split("\n")[0];
  let hello: { t?: string; sdk?: string | null } = {};
  try {
    hello = JSON.parse(first);
  } catch {}
  if (hello.t !== "hello" || hello.sdk !== version) {
    throw new Error(`the staged SDK host in ${dir} could not load ${SDK_PACKAGE} ${version} (hello: ${first || "none"}): ${r.stderr.toString().trim()}`);
  }
}

/** The extensions PPM ships, by the relative folder the catalog stores (`extensions/catalog.rs` `seed`). */
const SHIPPED_EXTENSIONS = ["packages/ext-git-graph"];

/** Builds app/ once into `dir`; every platform package gets a copy. */
export function buildApp(dir: string) {
  if (!existsSync(join(repo, "node_modules"))) {
    throw new Error("the checkout has no node_modules: run `bun install` first (the app/ bundles need its dependencies)");
  }
  const r = Bun.spawnSync(
    ["bun", "build", ...APP_ENTRIES, "--target", "bun", "--root", ".", "--outdir", dir, "--external", SDK_PACKAGE],
    { cwd: repo, stdout: "pipe", stderr: "pipe" },
  );
  if (r.exitCode !== 0) throw new Error(`bun build of app/ failed:\n${r.stderr.toString()}${r.stdout.toString()}`);
  for (const entry of APP_ENTRIES) {
    const out = join(dir, entry.replace(/\.(ts|mjs)$/, ".js"));
    if (!existsSync(out)) throw new Error(`bun build did not write ${out}`);
  }
  for (const ext of SHIPPED_EXTENSIONS) {
    // An extension runs from its TypeScript source under bun; its tests and test harness stay behind.
    cpSync(join(repo, ext, "package.json"), join(dir, ext, "package.json"));
    cpSync(join(repo, ext, "src"), join(dir, ext, "src"), {
      recursive: true,
      filter: (src) => !/(\.test\.ts|test-harness\.ts)$/.test(src),
    });
  }
}

function copyLegal(dir: string) {
  for (const f of ["LICENSE", "THIRD-PARTY-NOTICES.md"]) {
    if (existsSync(join(repo, f))) copyFileSync(join(repo, f), join(dir, f));
  }
}

export function layOut(opts: ReturnType<typeof parseArgs>, root: string) {
  const name = readPackageName();
  const version = readVersion();
  const sdkVersion = readSdkVersion();
  requireFile(join(opts.web, "index.html"), "web/index.html");
  const platforms = [...opts.bins.keys()];
  const dirs: string[] = [];
  const app = join(root, "..", "app-build");
  buildApp(app);
  const common = {
    version,
    license: "SEE LICENSE IN LICENSE",
    homepage: "https://github.com/hienlh/ppm",
    // npm checks a provenance statement against this: the publish workflow runs in hienlh/ppm, and a package whose
    // `repository.url` names another repository (or none) is refused (E422).
    repository: { type: "git", url: "git+https://github.com/hienlh/ppm.git" },
    // A scoped package is private on its first publish unless told otherwise.
    publishConfig: { access: "public" },
  };

  for (const p of platforms) {
    const { os, cpu, exe } = PLATFORMS[p];
    const dir = join(root, stem(`${name}-${p}`));
    mkdirSync(dir, { recursive: true });
    const bin = opts.bins.get(p)!;
    copyFileSync(bin, join(dir, `ppm${exe}`));
    chmodSync(join(dir, `ppm${exe}`), 0o755);
    const files = [`ppm${exe}`, "web", "app", "LICENSE", "THIRD-PARTY-NOTICES.md"];
    const walk = opts.walks.get(p);
    if (walk) {
      requireFile(walk, `--walk ${p}`);
      copyFileSync(walk, join(dir, `ppm-walk${exe}`));
      chmodSync(join(dir, `ppm-walk${exe}`), 0o755);
      files.splice(1, 0, `ppm-walk${exe}`);
    }
    cpSync(opts.web, join(dir, "web"), { recursive: true });
    cpSync(app, join(dir, "app"), { recursive: true });
    if (os === "win32") {
      // The Console Host's signed viewer page, as TS's release carries it (`console-host/ui`): an administrator
      // installs it with the service's `update.ps1 -Ui`. Vendored from the TS pin (`native/ppm-console-host/ui-pin.json`).
      // An in-app upgrade of a release folder swaps it with the other parts after checking its signature
      // (`ppm-server/src/ops/release_upgrade/viewer_package.rs`).
      requireFile(join(repo, "native/ppm-console-host/ui/manifest.json.minisig"), "native/ppm-console-host/ui/manifest.json.minisig");
      cpSync(join(repo, "native/ppm-console-host/ui"), join(dir, "console-host", "ui"), { recursive: true });
      files.push("console-host");
    }
    copyLegal(dir);
    writeFileSync(join(dir, "package.json"), `${JSON.stringify({
      name: `${name}-${p}`,
      ...common,
      description: `The ${p} binary of ${name}.`,
      os: [os],
      cpu: [cpu],
      files,
      preferUnplugged: true,
    }, null, 2)}\n`);
    dirs.push(dir);
  }

  const main = join(root, stem(name));
  writeLaunchers(main, name, version, platforms);
  for (const [file, source] of Object.entries(TS_IMPORT_STANDINS)) {
    mkdirSync(dirname(join(main, file)), { recursive: true });
    writeFileSync(join(main, file), source);
  }
  copyLegal(main);
  // The page npm shows for the package is the repository's README.md, so the install steps are written once.
  requireFile(join(repo, "README.md"), "README.md");
  copyFileSync(join(repo, "README.md"), join(main, "README.md"));
  writeFileSync(join(main, "package.json"), `${JSON.stringify({
    name,
    ...common,
    description: "PPM (Project & Process Manager), the Rust build.",
    bin: { [BIN_NAME]: "bin/ppm.js" },
    files: ["bin", "src", "README.md", "LICENSE", "THIRD-PARTY-NOTICES.md"],
    os: MAIN_OS,
    // The platform package's app/scripts/sdk-host/main.js finds the SDK here: npm nests the platform package under
    // the main one (or, installed in a project, hoists both), so `node_modules` up its tree has it.
    dependencies: { [SDK_PACKAGE]: sdkVersion },
    optionalDependencies: Object.fromEntries(platforms.map((p) => [`${name}-${p}`, version])),
  }, null, 2)}\n`);
  dirs.unshift(main);

  if (opts.stage) {
    for (const dir of dirs.slice(1)) {
      stageSdk(dir, sdkVersion);
      checkStagedSdk(dir, sdkVersion);
    }
  }

  const missing = (Object.keys(PLATFORMS) as Platform[]).filter((p) => !opts.bins.has(p));
  const noWalk = platforms.filter((p) => !opts.walks.has(p));
  return { name, version, dirs, missing, noWalk };
}

function pack(dirs: string[], dest: string) {
  mkdirSync(dest, { recursive: true });
  // An empty user config: no token from ~/.npmrc is read, and --offline keeps npm off the network.
  const userconfig = join(dest, ".npmrc-empty");
  writeFileSync(userconfig, "");
  for (const dir of dirs) {
    const r = Bun.spawnSync(
      ["npm", "pack", "--offline", "--ignore-scripts", "--json", "--pack-destination", dest],
      { cwd: dir, env: { ...process.env, NPM_CONFIG_USERCONFIG: userconfig }, stdout: "pipe", stderr: "pipe" },
    );
    if (r.exitCode !== 0) throw new Error(`npm pack failed in ${dir}:\n${r.stderr.toString()}`);
    const [info] = JSON.parse(r.stdout.toString());
    console.log(`  ${info.filename}  ${(info.size / 1024 / 1024).toFixed(1)} MiB packed, ${info.entryCount} files, ${info.integrity}`);
  }
}

if (import.meta.main) {
  try {
    if (process.argv[2] === "--check-staged") {
      const dir = resolve(process.argv[3] ?? ".");
      checkStagedSdk(dir, readSdkVersion());
      console.log(`${dir}: its SDK host loads ${SDK_PACKAGE} ${readSdkVersion()}`);
      process.exit(0);
    }
    const opts = parseArgs(process.argv.slice(2));
    // Always a fresh folder: laying out over an earlier run would ship whatever it left (a renamed web asset, a
    // binary of a platform not built this time).
    if (opts.out && existsSync(opts.out) && readdirSync(opts.out).length > 0) {
      throw new Error(`--out ${opts.out} is not empty; give a new folder (an earlier run's files would be packed)`);
    }
    const root = opts.out ?? mkdtempSync(join(tmpdir(), "ppm-npm-packages-"));
    const laid = layOut(opts, join(root, "packages"));
    console.log(`${laid.name}@${laid.version}: ${laid.dirs.map((d) => basename(d)).join(", ")} in ${join(root, "packages")}`);
    if (laid.missing.length) console.log(`not built (left out of optionalDependencies): ${laid.missing.join(", ")}`);
    if (laid.noWalk.length) console.log(`no ppm-walk given for: ${laid.noWalk.join(", ")}`);
    if (opts.stage) console.log(`staged: ${SDK_PACKAGE} ${readSdkVersion()} beside app/ in each platform folder; its SDK host loads it`);
    if (opts.dryRun || opts.pack) {
      pack(laid.dirs, join(root, "tarballs"));
      console.log(`${opts.dryRun ? "dry run" : "packed"}: tarballs in ${join(root, "tarballs")}: ${readdirSync(join(root, "tarballs")).filter((f) => f.endsWith(".tgz")).join(", ")}`);
    }
    console.log("Nothing was published. Publishing waits for anh's OK.");
  } catch (e) {
    console.error(`npm-packages: ${(e as Error).message}`);
    process.exit(1);
  }
}
