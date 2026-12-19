"use strict";
// Copied into the npm main package as bin/missing-platform-selfheal.cjs by scripts/npm-packages.ts. The main
// package's launchers (bin/ppm.js, src/services/supervisor.ts, src/index.ts) call it when this machine has no binary:
// no platform package was built for it (linux arm64 at 0.28.0), or npm installed the main package without its
// platform package (the registry had the one and not yet the other).
//
// A TS 0.27.0–0.27.3 install offers 0.28 on such a machine and installs it, and its autostart unit then runs a
// launcher that can only exit 1: PPM never starts again. Instead, once, this puts back the last TS release
// (`@hienlh/ppm@0.27.4`, or PPM_SELFHEAL_VERSION) with the package manager that installed this copy, into the same
// folder, and hands back the command that runs the same entry of that release, so the user's 0.27 data and service
// come back as they were. 0.28 never started here, so the PPM folder holds only 0.27's data.
//
// It never heals when 0.28 data exists (a ppm-rs.db), when the layout is not an npm or bun global install, or when a
// heal of this same 0.28 version already ran or failed: it prints what to run by hand and the launcher exits non-zero.
// Plain CommonJS and Node built-ins only: the launchers run under bun, and the file must load before anything else.

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const PACKAGE = "@hienlh/ppm";
const DEFAULT_TARGET = "0.27.4";
/** Overrides the release put back (an exact version). */
const TARGET_ENV = "PPM_SELFHEAL_VERSION";
/** Set on the process started after a heal: a launcher that sees it never heals again in that chain. */
const CHAIN_ENV = "PPM_SELFHEAL_FROM";
const MARKER = "selfheal-0.28.json";
const LOCK = "selfheal-0.28.lock";
/** A heal that worked for this version is not repeated for this long (something put 0.28 back at once). */
const REPEAT_WINDOW_MS = 10 * 60_000;
/** A lock older than this was left by a heal that died. */
const LOCK_STALE_MS = 15 * 60_000;
const INSTALL_TIMEOUT_MS = 10 * 60_000;

/** The PPM folder TS 0.27 uses: PPM_HOME, else ~/.ppm. */
function ppmDir(env, home) {
  return env.PPM_HOME || path.join(home, ".ppm");
}

/**
 * Where 0.28 keeps databases, and which names:
 * - in a PPM folder (the one PPM_HOME names, and the real ~/.ppm) `ppm-rs.db` or `ppm-rs.<profile>.db`: 0.27 keeps
 *   `ppm.db` and `ppm.<profile>.db` there itself;
 * - in a folder only ppm-rs uses (PPM_RS_HOME, the Rust betas' ~/.ppm-rs) also `ppm.<profile>.db`, never a plain
 *   `ppm.db`. A PPM_RS_HOME that is one of the PPM folders is read as a PPM folder.
 * The real ~/.ppm is always looked at, whatever PPM_HOME says: the package put back serves the whole machine, so a
 * 0.28 living there must never lose its binary because a script ran `ppm` with a scratch PPM_HOME.
 */
function rustDataFolders(env, home) {
  const ppmNamed = /^ppm-rs(\.[^.]+)?\.db$/;
  const rsNamed = /^(ppm-rs|ppm)(\.[^.]+)?\.db$/;
  const out = [];
  const seen = new Set();
  const add = (dir, pattern) => {
    const resolved = path.resolve(dir).replace(/[\\/]+$/, "");
    const key = path.sep === "\\" ? resolved.toLowerCase() : resolved;
    if (seen.has(key)) return;
    seen.add(key);
    out.push([dir, pattern === rsNamed ? { test: (n) => rsNamed.test(n) && n !== "ppm.db" } : pattern]);
  };
  add(ppmDir(env, home), ppmNamed);
  add(path.join(home, ".ppm"), ppmNamed);
  if (env.PPM_RS_HOME) add(env.PPM_RS_HOME, rsNamed);
  add(path.join(home, ".ppm-rs"), rsNamed);
  return out;
}

/** The 0.28 databases on this machine (see `rustDataFolders`). */
function findRustData(env, home, listDir) {
  const found = new Set();
  for (const [dir, pattern] of rustDataFolders(env, home)) {
    let names = [];
    try {
      names = listDir(dir);
    } catch {}
    for (const n of names) if (pattern.test(n)) found.add(path.join(dir, n));
  }
  return [...found];
}

/** A path as compared here: real when it exists, one separator, case-folded on Windows (0.27.4's rule). */
function comparable(p, platform, realpath) {
  let real = p;
  try {
    real = realpath(p);
  } catch {}
  const slashed = real.replace(/[\\/]+/g, "/").replace(/\/$/, "");
  return platform === "win32" ? slashed.toLowerCase() : slashed;
}

const sepOf = (p) => (p.includes("\\") ? "\\" : "/");

/** The folder holding `node_modules/@scope/name` when `packageRoot` is such a package, else null. */
function nodeModulesParent(packageRoot) {
  const parts = packageRoot.replace(/[\\/]+$/, "").split(/[\\/]+/);
  if (parts.length < 3) return null;
  const [nm, scope] = parts.slice(-3, -1);
  if (nm !== "node_modules" || !scope || !scope.startsWith("@")) return null;
  return parts.slice(0, -3).join(sepOf(packageRoot)) || sepOf(packageRoot);
}

/** Where `bun install -g` puts PPM: $BUN_INSTALL_GLOBAL_DIR, else $BUN_INSTALL/install/global, else ~/.bun/… */
function bunGlobalPackageRoot(env, home) {
  const globalDir = env.BUN_INSTALL_GLOBAL_DIR || path.join(env.BUN_INSTALL || path.join(home, ".bun"), "install", "global");
  return path.join(globalDir, "node_modules", "@hienlh", "ppm");
}

/**
 * The npm prefix holding `packageRoot` (`<prefix>/lib/node_modules/@hienlh/ppm`, on Windows
 * `<prefix>\node_modules\@hienlh\ppm`), and only when npm's `ppm` launcher is in it: the same shape in a project, a
 * yarn or a pnpm folder is not npm's to write. Null otherwise.
 */
function npmPrefixOf(packageRoot, platform, exists) {
  const parent = nodeModulesParent(packageRoot);
  if (parent === null) return null;
  const s = sepOf(packageRoot);
  let prefix = null;
  if (platform === "win32") prefix = parent;
  else {
    const parts = parent.split(/[\\/]+/);
    prefix = parts[parts.length - 1] === "lib" ? parts.slice(0, -1).join(s) || s : null;
  }
  if (prefix === null) return null;
  const launcher = platform === "win32" ? `${prefix}${s}ppm.cmd` : `${prefix}${s}bin${s}ppm`;
  return exists(launcher) ? prefix : null;
}

/** How this copy was installed, as TS 0.27.3+ decides it: bun's global folder, else an npm prefix, else unknown. */
function detectInstall({ packageRoot, env, home, platform, exists, realpath }) {
  if (comparable(packageRoot, platform, realpath) === comparable(bunGlobalPackageRoot(env, home), platform, realpath)) {
    return { method: "bun", npmPrefix: null };
  }
  const npmPrefix = npmPrefixOf(packageRoot, platform, exists);
  if (npmPrefix !== null) return { method: "npm", npmPrefix };
  return { method: null, npmPrefix: null };
}

/**
 * The exact version to put back, or null when PPM_SELFHEAL_VERSION is not one, or is not a TS release (below 0.28):
 * putting back a 0.28 would heal into another launcher, and every restart would install again.
 */
function targetVersion(env) {
  const v = (env[TARGET_ENV] || DEFAULT_TARGET).trim();
  const m = /^0\.(\d+)\.\d+(-[0-9A-Za-z.-]+)?$/.exec(v);
  return m && Number(m[1]) < 28 ? v : null;
}

/**
 * Whether this process was started by a heal minutes ago. The variable is `<version>@<ms>`: 0.27.4 hands it on to
 * everything it starts (its server, terminals), so a `ppm` typed there weeks later must not read as part of the heal.
 */
function inChain(value, now) {
  const at = Number(String(value || "").split("@")[1]);
  return Number.isFinite(at) && now - at >= 0 && now - at < REPEAT_WINDOW_MS;
}

/** What to type by hand to go back: the manager that installed this copy, or both when that is unknown. */
function manualCommand(method, target) {
  const spec = `${PACKAGE}@${target || DEFAULT_TARGET}`;
  if (method === "bun") return `bun install -g ${spec}`;
  if (method === "npm") return `npm install -g ${spec}`;
  return `npm install -g ${spec}   (or: bun install -g ${spec}, whichever installed PPM)`;
}

/** Flags asking for the version: the launcher prints it on stdout, as a working `ppm --version` would. */
const VERSION_FLAGS = new Set(["--version", "-v", "-V", "version"]);
/** Commands that only look: they never reinstall anything, and still end well (exit 0). */
const READ_ONLY = new Set([...VERSION_FLAGS, "--help", "-h", "help", "status", "logs"]);
/** What starts PPM: `ppm start`, the supervisor 0.27's systemd/launchd units and self-replace run, Windows' task. */
const STARTS_PPM = new Set(["start", "__supervise__", "__ensure_supervisor__"]);
/** 0.27's global options that take a value, so `ppm --profile dev start` still reads as `start`. */
const OPTIONS_WITH_VALUE = new Set(["--profile", "-p", "--port", "--host", "-c", "--config"]);

/** The command the arguments name: the first word that is not an option or an option's value. */
function commandOf(args) {
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (OPTIONS_WITH_VALUE.has(a)) i++;
    else if (!a.startsWith("-") || READ_ONLY.has(a)) return a;
  }
  return undefined;
}

/**
 * What the launcher was asked to do: "start" (it runs PPM, the only case that may heal), "read-only" or "other".
 * The supervisor's `__supervise__`, Windows' `__ensure_supervisor__` and `ppm start` are starts; no command at all
 * (help) only looks.
 */
function commandKind(entry, args) {
  const command = commandOf(args);
  if (command === undefined || READ_ONLY.has(command)) return "read-only";
  return STARTS_PPM.has(command) ? "start" : "other";
}

/** 0.27's own database in the PPM folder (`ppm.db`, `ppm.<profile>.db`): this machine is upgrading, not new. */
function has027Data(env, home, listDir) {
  try {
    return listDir(ppmDir(env, home)).some((n) => /^ppm(\.[^.]+)?\.db$/.test(n) && !n.startsWith("ppm-rs"));
  } catch {
    return false;
  }
}

/**
 * Whether to heal, from facts gathered beforehand. Pure, so every refusal is a table row in the tests. Only a
 * command that starts PPM, on a machine that has 0.27 data, ever reinstalls by itself.
 *   facts: { kind, upgrading, installedVersion, target, method, chainFrom, rustData: string[],
 *            marker: {fromVersion, at, ok}|null, now }
 *   → { action: "heal" } | { action: "refuse", why }
 */
function decide(facts) {
  if (facts.kind === "read-only") return { action: "refuse", why: "read-only" };
  if (facts.kind !== "start") return { action: "refuse", why: "not-a-start" };
  if (facts.chainFrom) return { action: "refuse", why: "chain" };
  if (!facts.target) return { action: "refuse", why: "bad-target" };
  if (facts.rustData.length > 0) return { action: "refuse", why: "rust-data" };
  if (!facts.upgrading) return { action: "refuse", why: "fresh" };
  if (!facts.method) return { action: "refuse", why: "unknown-install" };
  // One heal per 0.28 version, whatever came of it: a second one means this version keeps coming back without its
  // binary (npm set to omit optional dependencies), and reinstalling every time it does helps no one.
  const m = facts.marker;
  if (m && m.fromVersion === facts.installedVersion) return { action: "refuse", why: m.ok === true ? "healed-before" : "failed-before" };
  return { action: "heal" };
}

/** The lines printed for a refusal: why, then what to run. */
function refusalText(why, ctx) {
  const cmd = manualCommand(ctx.method, ctx.target);
  const head = `ppm: ${ctx.problem}.`;
  const noBuild = `ppm: 0.28 has no build for this machine yet. PPM ${ctx.target || DEFAULT_TARGET} runs here: ${cmd}`;
  switch (why) {
    case "read-only":
      return [head, noBuild];
    case "not-a-start":
      return [head, noBuild, "ppm: this command did not run."];
    case "fresh":
      return [head, noBuild, "ppm: then: ppm init, ppm start"];
    case "rust-data":
      return [
        head,
        `ppm: PPM 0.28 data is already here (${ctx.rustData.join(", ")}), so PPM did not go back to 0.27 by itself.`,
        `ppm: to go back by hand, follow "Going back to 0.27" in https://github.com/hienlh/ppm/blob/main/docs/upgrade-from-0.27.md (it installs with: ${cmd})`,
      ];
    case "failed-before":
      return [
        head,
        `ppm: going back to ${ctx.target} already failed once for ${PACKAGE} ${ctx.installedVersion} (${ctx.markerPath}); it is not tried again.`,
        `ppm: run it by hand: ${cmd}   then: ppm start`,
      ];
    case "healed-before":
      return [
        head,
        `ppm: PPM already went back to ${ctx.target} once from ${PACKAGE} ${ctx.installedVersion}, and ${ctx.installedVersion} is here again without its binary: it does not go back twice.`,
        `ppm: if npm is set to skip optional dependencies (omit=optional), the binary is never installed; clear that setting before upgrading again.`,
        `ppm: run it by hand: ${cmd}   then: ppm start   (or delete ${ctx.markerPath} to let PPM go back by itself once more)`,
      ];
    case "chain":
      return [head, `ppm: this was started right after going back to ${ctx.target}, so it does not try again.`, `ppm: run it by hand: ${cmd}   then: ppm start`];
    case "bad-target":
      return [head, `ppm: ${TARGET_ENV} is not an exact 0.27 (or older) version; PPM did not go back by itself.`, `ppm: run it by hand: ${cmd}   then: ppm start`];
    case "busy":
      return [head, `ppm: another PPM process is going back to ${ctx.target} right now (${ctx.lockPath}). Run your command again in a minute.`];
    case "unwritable":
      return [head, `ppm: PPM cannot write in ${path.dirname(ctx.lockPath)} (${ctx.writeError}), so it did not go back by itself.`, `ppm: run it by hand: ${cmd}   then: ppm start`];
    default:
      return [head, `ppm: this copy was not installed with npm -g or bun -g, so PPM did not go back by itself.`, `ppm: run it by hand: ${cmd}   then: ppm start`];
  }
}

function readJson(readFile, file) {
  try {
    return JSON.parse(readFile(file).replace(/^﻿/, ""));
  } catch {
    return null;
  }
}

/** The installer and its arguments, and the environment it runs with (0.27.4's `buildUpgradeCommand`). */
function installCommand({ method, npmPrefix, platform, exists, execPath, which, env, target }) {
  const spec = `${PACKAGE}@${target}`;
  const runningBun = /(^|[\\/])bun(\.exe)?$/i.test(execPath);
  if (method === "bun") {
    return { cmd: [runningBun ? execPath : which("bun") || "bun", "install", "-g", "--no-cache", spec], env: { ...env } };
  }
  const s = sepOf(npmPrefix);
  const inPrefix = platform === "win32" ? `${npmPrefix}${s}npm.cmd` : `${npmPrefix}${s}bin${s}npm`;
  const npm = exists(inPrefix) ? inPrefix : which(platform === "win32" ? "npm.cmd" : "npm") || which("npm") || "npm";
  const key = Object.keys(env).find((k) => k.toUpperCase() === "PATH") || "PATH";
  const dir = path.dirname(npm);
  const pathValue = dir && dir !== "." ? [dir, env[key]].filter(Boolean).join(path.delimiter) : env[key];
  // The prefix goes in through the environment, as 0.27.4 does: npm installs where this copy is, not its default.
  return { cmd: [npm, "install", "-g", spec], env: { ...env, [key]: pathValue, npm_config_prefix: npmPrefix } };
}

/** Real dependencies; the tests pass their own. */
function realDeps() {
  return {
    env: process.env,
    platform: process.platform,
    arch: process.arch,
    home: os.homedir(),
    now: () => Date.now(),
    pid: process.pid,
    execPath: process.execPath,
    // As 0.27 does: the `systemd-notify` binary (the unit has NotifyAccess=all).
    sdNotify: (state) => {
      try {
        require("node:child_process").spawnSync("systemd-notify", [state], { stdio: "ignore", timeout: 5000 });
      } catch {}
    },
    exists: (p) => fs.existsSync(p),
    realpath: (p) => fs.realpathSync(p),
    readFile: (p) => fs.readFileSync(p, "utf8"),
    writeFile: (p, s) => {
      fs.mkdirSync(path.dirname(p), { recursive: true });
      const tmp = `${p}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, s);
      fs.renameSync(tmp, p);
    },
    appendFile: (p, s) => {
      fs.mkdirSync(path.dirname(p), { recursive: true });
      fs.appendFileSync(p, s);
    },
    createExclusive: (p, s) => {
      fs.mkdirSync(path.dirname(p), { recursive: true });
      fs.writeFileSync(p, s, { flag: "wx" });
    },
    remove: (p) => {
      try {
        fs.unlinkSync(p);
      } catch {}
    },
    listDir: (p) => fs.readdirSync(p),
    alive: (pid) => {
      try {
        process.kill(pid, 0);
        return true;
      } catch (e) {
        return e.code === "EPERM";
      }
    },
    mtime: (p) => fs.statSync(p).mtimeMs,
    which: (name) => (typeof Bun !== "undefined" ? Bun.which(name) : null),
    spawnSync: (cmd, opts) => {
      // Bun runs npm.cmd itself on Windows, as 0.27.4's upgrade does; node needs a shell and a quoted path for it.
      if (typeof Bun !== "undefined") {
        try {
          const r = Bun.spawnSync({ cmd, env: opts.env, stdout: "pipe", stderr: "pipe", timeout: opts.timeout, windowsHide: true });
          return { status: r.exitCode, error: null, output: `${r.stdout.toString()}${r.stderr.toString()}` };
        } catch (e) {
          return { status: null, error: e.message, output: "" };
        }
      }
      const shell = /\.(cmd|bat)$/i.test(cmd[0]);
      const r = require("node:child_process").spawnSync(shell ? `"${cmd[0]}"` : cmd[0], cmd.slice(1), {
        env: opts.env,
        encoding: "utf8",
        timeout: opts.timeout,
        windowsHide: true,
        shell,
      });
      return { status: r.status, error: r.error ? r.error.message : null, output: `${r.stdout || ""}${r.stderr || ""}` };
    },
    print: (line) => console.error(line),
    printOut: (line) => console.log(line),
  };
}

/**
 * Called by a launcher that found no binary.
 *   opts: { packageRoot, installedVersion, problem (one sentence, no "ppm:"), entry: "bin" | <absolute TS entry file>,
 *           args (the arguments the launcher got) }
 *   → { exitCode } when the launcher must stop, or { run: [program, ...args], env } to run instead of the binary.
 */
function heal(opts, deps = realDeps()) {
  const { env, home, platform } = deps;
  const dir = ppmDir(env, home);
  const markerPath = path.join(dir, MARKER);
  const lockPath = path.join(dir, LOCK);
  const target = targetVersion(env);
  const install = detectInstall({ packageRoot: opts.packageRoot, env, home, platform, exists: deps.exists, realpath: deps.realpath });
  const rustData = findRustData(env, home, deps.listDir);
  const now = deps.now();
  const ctx = { problem: opts.problem, method: install.method, target, installedVersion: opts.installedVersion, rustData, markerPath, lockPath, writeError: null };
  const log = (level, text) => {
    try {
      deps.appendFile(path.join(dir, "ppm.log"), `[${new Date(deps.now()).toISOString()}] [${level}] [selfheal] ${text}\n`);
    } catch {}
  };
  // A refusal is logged once per reason and version: systemd restarts a failing unit every 3 s, forever, and with no
  // supervisor running nothing rotates ppm.log. The journal still gets every refusal (stderr).
  const refusedPath = path.join(dir, "selfheal-0.28.refused");
  const refuse = (why) => {
    for (const line of refusalText(why, ctx)) deps.print(line);
    const key = `${why} ${opts.installedVersion}`;
    let last = null;
    try {
      last = deps.readFile(refusedPath).trim();
    } catch {}
    // Nothing is written for a command that does not start PPM, nor on a machine with no 0.27 data (no PPM folder
    // to write in), nor while another heal runs.
    const quiet = ["read-only", "not-a-start", "fresh", "busy"].includes(why);
    if (!quiet && last !== key) {
      log("ERROR", `${opts.problem}; not going back to 0.27 by itself (${why})`);
      try {
        deps.writeFile(refusedPath, `${key}\n`);
      } catch {}
    }
    // `ppm --version` still answers on stdout (scripts read it); the notice above went to stderr.
    if (why === "read-only" && VERSION_FLAGS.has(commandOf(opts.args))) deps.printOut(opts.installedVersion);
    return { exitCode: why === "read-only" ? 0 : 1 };
  };

  const facts = {
    kind: commandKind(opts.entry, opts.args),
    upgrading: has027Data(env, home, deps.listDir),
    installedVersion: opts.installedVersion,
    target,
    method: install.method,
    chainFrom: inChain(env[CHAIN_ENV], now),
    rustData,
    now,
  };
  // The marker is read under the lock: a heal running now has written one that says "not done", not "failed".
  const early = decide({ ...facts, marker: null });
  if (early.action === "refuse") return refuse(early.why);

  // One heal at a time: systemd restarting the supervisor and a `ppm start` typed meanwhile would run two installs.
  // The lock names its holder; a dead holder's lock, or one older than LOCK_STALE_MS, is taken over.
  const take = () => deps.createExclusive(lockPath, JSON.stringify({ pid: deps.pid, at: now }));
  try {
    take();
  } catch (e) {
    if (!e || e.code !== "EEXIST") {
      ctx.writeError = (e && e.message) || String(e);
      return refuse("unwritable");
    }
    const held = readJson(deps.readFile, lockPath);
    let age = Infinity;
    try {
      age = now - deps.mtime(lockPath);
    } catch {}
    const holderGone = held && Number.isInteger(held.pid) && !deps.alive(held.pid);
    if (age < LOCK_STALE_MS && !holderGone) return refuse("busy");
    deps.remove(lockPath);
    try {
      take();
    } catch {
      return refuse("busy");
    }
  }

  // Two launchers that both found a stale lock can each remove it and take it: only the one it names goes on.
  const ours = () => {
    const holder = readJson(deps.readFile, lockPath);
    return !!holder && holder.pid === deps.pid;
  };
  if (!ours()) return refuse("busy");

  try {
    const verdict = decide({ ...facts, marker: readJson(deps.readFile, markerPath) });
    if (verdict.action === "refuse") return refuse(verdict.why);
    const note = (ok, extra = {}) =>
      deps.writeFile(markerPath, `${JSON.stringify({ fromVersion: opts.installedVersion, toVersion: target, platform: `${platform}-${deps.arch}`, method: install.method, problem: opts.problem, at: deps.now(), ok, ...extra }, null, 2)}\n`);
    // Written before the install: a heal killed half-way counts as a failure, never as a reason to try again.
    try {
      note(null);
    } catch (e) {
      ctx.writeError = e.message;
      return refuse("unwritable");
    }
    deps.print(`ppm: ${opts.problem}. Going back to PPM ${target} with ${install.method} (your data is not touched)…`);
    log("WARN", `${opts.problem}; reinstalling ${PACKAGE}@${target} with ${install.method}`);
    holdTheStart({ opts, deps, dir, log });
    const { cmd, env: installEnv } = installCommand({ ...install, platform, exists: deps.exists, execPath: deps.execPath, which: deps.which, env, target });
    const r = deps.spawnSync(cmd, { env: installEnv, timeout: INSTALL_TIMEOUT_MS });
    const installed = readJson(deps.readFile, path.join(opts.packageRoot, "package.json"));
    const got = installed && installed.version;
    if (r.status !== 0 || got !== target) {
      const why = r.error || (r.status !== 0 ? `exit ${r.status}` : `the install left ${got || "nothing"} in ${opts.packageRoot}`);
      note(false, { error: why });
      const tail = (r.output || "").trim().split(/\r?\n/).slice(-8);
      for (const line of tail) if (line) deps.print(`  ${line}`);
      deps.print(`ppm: going back to ${target} failed (${why}). Run it by hand: ${manualCommand(install.method, target)}   then: ppm start`);
      log("ERROR", `reinstalling ${PACKAGE}@${target} failed: ${why}`);
      return { exitCode: 1 };
    }

    const file = opts.entry === "bin" ? binEntry(installed, opts.packageRoot) : opts.entry;
    if (!file || !deps.exists(file)) {
      note(false, { error: `no entry ${file || "(bin)"} in ${target}` });
      deps.print(`ppm: ${target} was installed but has no ${file || "ppm command"}. Run: ${manualCommand(install.method, target)}   then: ppm start`);
      return { exitCode: 1 };
    }
    note(true);
    const said = `0.28 has no build for this machine yet; PPM went back to ${target}`;
    deps.print(`ppm: ${said}.`);
    log("WARN", `${said} (${opts.problem}). Marker: ${markerPath}`);
    // 0.27.4's restart news reads this when its supervisor starts the server: the reason reaches the Assistant too.
    try {
      deps.writeFile(path.join(dir, ".restart-reason"), JSON.stringify({ kind: "upgrade", detail: `${said} (${opts.problem})`.slice(0, 200), at: deps.now() }));
    } catch {}
    const bun = /(^|[\\/])bun(\.exe)?$/i.test(deps.execPath) ? deps.execPath : deps.which("bun") || "bun";
    deps.remove(refusedPath);
    return { run: [bun, file, ...opts.args], env: { ...env, [CHAIN_ENV]: `${opts.installedVersion}@${now}` } };
  } finally {
    if (ours()) deps.remove(lockPath);
  }
}

/**
 * Keeps whoever started this supervisor waiting through the install, which takes longer than either waits:
 * - TS 0.27's own upgrade, outside a service manager, spawns the new supervisor and gives it 30 s to write its PID to
 *   status.json; after that it kills it and keeps itself (whose files npm has replaced). This claims the hand-over at
 *   once, leaving the state "upgrading", so the old supervisor exits and 0.27.4's adopts the tunnel it kept alive.
 * - 0.27's systemd unit is Type=notify with TimeoutStartSec=60 and NotifyAccess=all: systemd is asked for more time
 *   (`EXTEND_TIMEOUT_USEC`); 0.27.4's supervisor then sends READY=1 itself.
 */
function holdTheStart({ opts, deps, dir, log }) {
  const supervising = opts.entry !== "bin" && /[\\/]src[\\/]services[\\/]supervisor\.ts$/.test(opts.entry) && opts.args[0] === "__supervise__";
  if (!supervising) return;
  const statusPath = path.join(dir, "status.json");
  const status = readJson(deps.readFile, statusPath);
  if (status && status.state === "upgrading" && status.supervisorPid !== deps.pid) {
    try {
      deps.writeFile(statusPath, JSON.stringify({ ...status, supervisorPid: deps.pid }));
      log("INFO", `taking over from supervisor ${status.supervisorPid} while ${PACKAGE} is reinstalled (state stays upgrading)`);
    } catch {}
  }
  if (deps.env.NOTIFY_SOCKET && deps.platform === "linux") deps.sdNotify(`EXTEND_TIMEOUT_USEC=${INSTALL_TIMEOUT_MS * 1000 + 60_000_000}`);
}

/** The file the `ppm` command runs in the release just installed (its package.json `bin`). */
function binEntry(pkg, packageRoot) {
  const bin = typeof pkg.bin === "string" ? pkg.bin : pkg.bin && pkg.bin.ppm;
  return bin ? path.join(packageRoot, bin) : null;
}

module.exports = { heal, decide, commandKind, has027Data, detectInstall, installCommand, manualCommand, findRustData, inChain, targetVersion, refusalText, CHAIN_ENV, TARGET_ENV, MARKER, DEFAULT_TARGET };
