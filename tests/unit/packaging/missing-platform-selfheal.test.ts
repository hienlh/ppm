// The self-heal a 0.28 launcher runs when this machine has no binary (scripts/npm-launcher/missing-platform-selfheal.cjs):
// the decision table, npm/bun detection on Linux and Windows layouts, and what heal() does against a fake file system
// and a fake installer. No real install runs here; tests/packaging/npm-selfheal-e2e.sh installs for real.
import { describe, expect, test } from "bun:test";
import { join, posix, win32 } from "node:path";

const selfheal = require("../../../scripts/npm-launcher/missing-platform-selfheal.cjs");
const { heal, decide, commandKind, has027Data, detectInstall, installCommand, findRustData, inChain, targetVersion, CHAIN_ENV, MARKER } = selfheal;

const NOW = 1_800_000_000_000;
const base = { kind: "start", upgrading: true, installedVersion: "0.28.0", target: "0.27.4", method: "npm", chainFrom: undefined, rustData: [], marker: null, now: NOW };

describe("decide", () => {
  test("heals a plain 0.27 machine", () => {
    expect(decide(base)).toEqual({ action: "heal" });
  });
  test("never heals when 0.28 data exists", () => {
    expect(decide({ ...base, rustData: ["/h/.ppm/ppm-rs.db"] })).toEqual({ action: "refuse", why: "rust-data" });
  });
  test("never heals twice in one chain", () => {
    expect(decide({ ...base, chainFrom: "0.28.0" })).toEqual({ action: "refuse", why: "chain" });
  });
  test("an unknown install layout is left to the user", () => {
    expect(decide({ ...base, method: null })).toEqual({ action: "refuse", why: "unknown-install" });
  });
  test("a failed (or half-done) heal of this version is never retried", () => {
    for (const ok of [false, null]) {
      expect(decide({ ...base, marker: { fromVersion: "0.28.0", at: NOW - 86_400_000, ok } })).toEqual({ action: "refuse", why: "failed-before" });
    }
  });
  test("one heal per 0.28 version, even after a success and however long ago; another version may heal once", () => {
    expect(decide({ ...base, marker: { fromVersion: "0.28.0", at: NOW - 60_000, ok: true } })).toEqual({ action: "refuse", why: "healed-before" });
    expect(decide({ ...base, marker: { fromVersion: "0.28.0", at: NOW - 30 * 86_400_000, ok: true } })).toEqual({ action: "refuse", why: "healed-before" });
    expect(decide({ ...base, marker: { fromVersion: "0.28.0", at: NOW, ok: false }, installedVersion: "0.28.1" })).toEqual({ action: "heal" });
  });
  test("a target that is not an exact version", () => {
    expect(decide({ ...base, target: null })).toEqual({ action: "refuse", why: "bad-target" });
  });
});

describe("only a start on an upgrade machine heals", () => {
  test("commandKind: what starts PPM, what only looks, the rest", () => {
    for (const a of [["start"], ["start", "-p", "8080"], ["__supervise__", "8080", "0.0.0.0"], ["__ensure_supervisor__"]]) expect(commandKind("x", a)).toBe("start");
    for (const a of [[], ["--version"], ["-v"], ["-V"], ["--help"], ["-h"], ["help"], ["status"], ["logs"]]) expect(commandKind("x", a)).toBe("read-only");
    for (const a of [["stop"], ["init"], ["config", "set", "port", "1"], ["restart"]]) expect(commandKind("x", a)).toBe("other");
  });
  test("decide: read-only, other commands and a fresh machine never heal", () => {
    expect(decide({ ...base, kind: "read-only" })).toEqual({ action: "refuse", why: "read-only" });
    expect(decide({ ...base, kind: "other" })).toEqual({ action: "refuse", why: "not-a-start" });
    expect(decide({ ...base, upgrading: false })).toEqual({ action: "refuse", why: "fresh" });
  });
  test("has027Data: ppm.db or a profile's ppm.<profile>.db, not 0.28's", () => {
    const at = (names: string[]) => (d: string) => (d.replace(/\\/g, "/") === "/h/.ppm" ? names : []);
    expect(has027Data({}, "/h", at(["ppm.db"]))).toBe(true);
    expect(has027Data({}, "/h", at(["ppm.dev.db"]))).toBe(true);
    expect(has027Data({}, "/h", at(["ppm-rs.db", "ppm.log"]))).toBe(false);
    expect(has027Data({}, "/h", () => { throw new Error("ENOENT"); })).toBe(false);
  });
});

describe("targetVersion", () => {
  test("0.27.4 by default, the env var when it is an exact version", () => {
    expect(targetVersion({})).toBe("0.27.4");
    expect(targetVersion({ PPM_SELFHEAL_VERSION: "0.27.5" })).toBe("0.27.5");
    expect(targetVersion({ PPM_SELFHEAL_VERSION: "latest" })).toBeNull();
    expect(targetVersion({ PPM_SELFHEAL_VERSION: "0.27.4 && rm -rf /" })).toBeNull();
    // A 0.28 would heal into another launcher: every restart would install again.
    expect(targetVersion({ PPM_SELFHEAL_VERSION: "0.28.1" })).toBeNull();
    expect(targetVersion({ PPM_SELFHEAL_VERSION: "1.0.0" })).toBeNull();
  });
});

describe("findRustData", () => {
  const dirs: Record<string, string[]> = {
    "/rs": ["ppm.work.db", "notes.txt"],
    "/p": ["ppm.db", "ppm-rs.dev.db"],
    "/h/.ppm": ["ppm.db", "ppm.db.bak-v90-20261222", "ppm-rs.db"],
    "/h/.ppm-rs": ["ppm-rs.db"],
  };
  const list = (d: string) => {
    const v = dirs[d.replace(/\\/g, "/")];
    if (!v) throw new Error("ENOENT");
    return v;
  };
  test("ppm-rs[.<profile>].db in PPM folders (the real ~/.ppm too), any .db where only ppm-rs lives", () => {
    const found = findRustData({ PPM_RS_HOME: "/rs", PPM_HOME: "/p" }, "/h", list).map((p: string) => p.replace(/\\/g, "/"));
    expect(found.sort()).toEqual(["/h/.ppm-rs/ppm-rs.db", "/h/.ppm/ppm-rs.db", "/p/ppm-rs.dev.db", "/rs/ppm.work.db"]);
  });
  test("PPM_RS_HOME naming the 0.27 folder itself: 0.27's ppm.db and ppm.<profile>.db there are not 0.28 data", () => {
    const list = (d: string) => (d.replace(/\\/g, "/").endsWith("/h/.ppm") ? ["ppm.db", "ppm.dev.db", "ppm.db-wal"] : []);
    expect(findRustData({ PPM_HOME: "/h/.ppm", PPM_RS_HOME: "/h/.ppm" }, "/h", list)).toEqual([]);
    expect(findRustData({ PPM_RS_HOME: "/h/.ppm/" }, "/h", list)).toEqual([]);
  });

  test("0.27's own ppm.db and its backups are not 0.28 data", () => {
    expect(findRustData({}, "/h", (d: string) => (d.replace(/\\/g, "/") === "/h/.ppm" ? ["ppm.db", "ppm.dev.db", "ppm.db.bak-v90-20261222"] : []))).toEqual([]);
  });
});

describe("inChain", () => {
  test("only a heal minutes ago, not a variable 0.27.4 handed on to a terminal weeks later", () => {
    expect(inChain(`0.28.0@${NOW - 60_000}`, NOW)).toBe(true);
    expect(inChain(`0.28.0@${NOW - 86_400_000}`, NOW)).toBe(false);
    expect(inChain("0.28.0", NOW)).toBe(false);
    expect(inChain(undefined, NOW)).toBe(false);
  });
});

describe("detectInstall (0.27.4's rules)", () => {
  const id = (p: string) => p;
  test("npm on Linux: <prefix>/lib/node_modules/@hienlh/ppm with <prefix>/bin/ppm", () => {
    const exists = (p: string) => p === "/usr/local/bin/ppm";
    expect(detectInstall({ packageRoot: "/usr/local/lib/node_modules/@hienlh/ppm", env: {}, home: "/h", platform: "linux", exists, realpath: id }))
      .toEqual({ method: "npm", npmPrefix: "/usr/local" });
  });
  test("bun's global folder, from BUN_INSTALL", () => {
    expect(detectInstall({ packageRoot: "/b/install/global/node_modules/@hienlh/ppm", env: { BUN_INSTALL: "/b" }, home: "/h", platform: "linux", exists: () => false, realpath: id }).method)
      .toBe("bun");
  });
  test("npm on Windows: <prefix>\\node_modules\\@hienlh\\ppm with <prefix>\\ppm.cmd, compared case-insensitively", () => {
    const prefix = "C:\\Users\\U\\AppData\\Roaming\\npm";
    const exists = (p: string) => p === `${prefix}\\ppm.cmd`;
    expect(detectInstall({ packageRoot: `${prefix}\\node_modules\\@hienlh\\ppm`, env: {}, home: "C:\\Users\\U", platform: "win32", exists, realpath: id }))
      .toEqual({ method: "npm", npmPrefix: prefix });
    const bunRoot = "c:\\users\\u\\.bun\\install\\global\\node_modules\\@hienlh\\ppm";
    expect(detectInstall({ packageRoot: bunRoot, env: {}, home: "C:\\Users\\U", platform: "win32", exists: () => false, realpath: id }).method).toBe("bun");
  });
  test("a project dependency or a pnpm store is not npm's global folder", () => {
    expect(detectInstall({ packageRoot: "/proj/node_modules/@hienlh/ppm", env: {}, home: "/h", platform: "linux", exists: () => false, realpath: id }).method).toBeNull();
  });
});

describe("installCommand", () => {
  test("npm in the prefix, with the prefix in the environment and its folder first on PATH", () => {
    const r = installCommand({ method: "npm", npmPrefix: "/opt/n", platform: "linux", exists: (p: string) => p === "/opt/n/bin/npm", execPath: "/b/bun", which: () => null, env: { PATH: "/usr/bin" }, target: "0.27.4" });
    expect(r.cmd).toEqual(["/opt/n/bin/npm", "install", "-g", "@hienlh/ppm@0.27.4"]);
    expect(r.env.npm_config_prefix).toBe("/opt/n");
    expect(r.env.PATH.split(posix.delimiter === ":" ? /[:;]/ : ";")[0]).toBe("/opt/n/bin");
  });
  test("npm.cmd on Windows, found on Path when the prefix has none", () => {
    const r = installCommand({ method: "npm", npmPrefix: "C:\\n", platform: "win32", exists: () => false, execPath: "C:\\b\\bun.exe", which: (n: string) => (n === "npm.cmd" ? "C:\\Program Files\\nodejs\\npm.cmd" : null), env: { Path: "C:\\Windows" }, target: "0.27.4" });
    expect(r.cmd[0]).toBe("C:\\Program Files\\nodejs\\npm.cmd");
    expect(r.env.Path.startsWith(win32.dirname("C:\\Program Files\\nodejs\\npm.cmd"))).toBe(true);
  });
  test("bun: the running bun", () => {
    const r = installCommand({ method: "bun", npmPrefix: null, platform: "win32", exists: () => false, execPath: "C:\\b\\bun.exe", which: () => null, env: {}, target: "0.27.4" });
    expect(r.cmd).toEqual(["C:\\b\\bun.exe", "install", "-g", "--no-cache", "@hienlh/ppm@0.27.4"]);
  });
});

/** An in-memory machine: files, a clock, an installer that writes the package it was asked for (or fails). */
function machine(opts: { files?: Record<string, string>; installOk?: boolean; env?: Record<string, string>; fresh?: boolean } = {}) {
  const files = new Map(Object.entries(opts.files ?? {}));
  const printed: string[] = [];
  const stdout: string[] = [];
  const spawned: { cmd: string[]; env: Record<string, string> }[] = [];
  const notified: string[] = [];
  const livePids = new Set<number>([4242]);
  const pkg = "/n/lib/node_modules/@hienlh/ppm";
  files.set("/n/bin/ppm", "");
  // An upgrade machine by default: 0.27's database is in the PPM folder.
  if (!opts.fresh) files.set(opts.env?.PPM_HOME ? `${opts.env.PPM_HOME}/ppm.db` : "/h/.ppm/ppm.db", "");
  files.set(`${pkg}/package.json`, JSON.stringify({ name: "@hienlh/ppm", version: "0.28.0", bin: { ppm: "bin/ppm.js" } }));
  const norm = (p: string) => p.replace(/\\/g, "/");
  const deps = {
    env: { PATH: "/usr/bin", ...(opts.env ?? {}) },
    platform: "linux",
    arch: "arm64",
    home: "/h",
    now: () => NOW,
    pid: 4242,
    sdNotify: (state: string) => void notified.push(state),
    execPath: "/b/bun",
    exists: (p: string) => files.has(norm(p)),
    realpath: (p: string) => p,
    readFile: (p: string) => {
      const v = files.get(norm(p));
      if (v === undefined) throw new Error("ENOENT");
      return v;
    },
    writeFile: (p: string, s: string) => void files.set(norm(p), s),
    appendFile: (p: string, s: string) => void files.set(norm(p), (files.get(norm(p)) ?? "") + s),
    createExclusive: (p: string, s: string) => {
      if (files.has(norm(p))) throw Object.assign(new Error("EEXIST: file already exists"), { code: "EEXIST" });
      files.set(norm(p), s);
    },
    remove: (p: string) => void files.delete(norm(p)),
    listDir: (d: string) => {
      const dir = `${norm(d).replace(/\/$/, "")}/`;
      const names = [...files.keys()].filter((k) => k.startsWith(dir) && !k.slice(dir.length).includes("/")).map((k) => k.slice(dir.length));
      if (names.length === 0) throw new Error("ENOENT");
      return names;
    },
    alive: (pid: number) => livePids.has(pid),
    mtime: () => NOW,
    which: () => null,
    spawnSync: (cmd: string[], o: { env: Record<string, string> }) => {
      spawned.push({ cmd, env: o.env });
      if (opts.installOk === false) return { status: 1, error: null, output: "npm ERR! code E404\nnpm ERR! 404 Not Found" };
      files.set(`${pkg}/package.json`, JSON.stringify({ name: "@hienlh/ppm", version: "0.27.4", bin: { ppm: "src/index.ts" } }));
      files.set(`${pkg}/src/index.ts`, "// 0.27.4");
      files.set(`${pkg}/src/services/supervisor.ts`, "// 0.27.4");
      return { status: 0, error: null, output: "added 1 package" };
    },
    print: (line: string) => void printed.push(line),
    printOut: (line: string) => void stdout.push(line),
  };
  return { deps, files, printed, stdout, spawned, notified, livePids, pkg };
}
const problem = "@hienlh/ppm 0.28.0 has no prebuilt binary for linux arm64 (built: linux x64)";

describe("heal", () => {
  test("bin/ppm.js: reinstalls 0.27.4 with npm into the same prefix, then runs 0.27.4's ppm with the same arguments", () => {
    const m = machine();
    const r = heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps);
    expect(m.spawned).toHaveLength(1);
    expect(m.spawned[0].cmd.slice(1)).toEqual(["install", "-g", "@hienlh/ppm@0.27.4"]);
    expect(m.spawned[0].env.npm_config_prefix).toBe("/n");
    expect(r.run.map((p: string) => p.replace(/\\/g, "/"))).toEqual(["/b/bun", `${m.pkg}/src/index.ts`, "start"]);
    expect(r.env[CHAIN_ENV]).toBe(`0.28.0@${NOW}`);
    expect(m.printed.at(-1)).toBe("ppm: 0.28 has no build for this machine yet; PPM went back to 0.27.4.");
    const marker = JSON.parse(m.files.get(`/h/.ppm/${MARKER}`)!);
    expect(marker).toMatchObject({ fromVersion: "0.28.0", toVersion: "0.27.4", ok: true, method: "npm", platform: "linux-arm64" });
    expect(m.files.get("/h/.ppm/ppm.log")).toContain("PPM went back to 0.27.4");
    expect(JSON.parse(m.files.get("/h/.ppm/.restart-reason")!)).toMatchObject({ kind: "upgrade", at: NOW });
    expect(m.files.has("/h/.ppm/selfheal-0.28.lock")).toBe(false);
  });

  test("a TS entry file: runs that same file of 0.27.4", () => {
    const m = machine();
    const file = `${m.pkg}/src/services/supervisor.ts`;
    const r = heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: file, args: ["__supervise__", "8080", "0.0.0.0"] }, m.deps);
    expect(r.run).toEqual(["/b/bun", file, "__supervise__", "8080", "0.0.0.0"]);
  });

  test("the supervisor 0.27's upgrade started: claims the hand-over and asks systemd for time before installing", () => {
    const status = { state: "upgrading", supervisorPid: 100, tunnelPid: 7, shareUrl: "https://x.trycloudflare.com" };
    const m = machine({ files: { "/h/.ppm/status.json": JSON.stringify(status) }, env: { NOTIFY_SOCKET: "/run/user/1/systemd/notify" } });
    let claimedBeforeInstall = false;
    const install = m.deps.spawnSync;
    m.deps.spawnSync = (cmd: string[], o: { env: Record<string, string> }) => {
      claimedBeforeInstall = JSON.parse(m.files.get("/h/.ppm/status.json")!).supervisorPid === 4242 && m.notified.length === 1;
      return install(cmd, o);
    };
    const file = `${m.pkg}/src/services/supervisor.ts`;
    heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: file, args: ["__supervise__", "8080", "0.0.0.0"] }, m.deps);
    expect(claimedBeforeInstall).toBe(true);
    // Only the PID changes: the state stays "upgrading" so 0.27.4 adopts the tunnel the old supervisor kept alive.
    expect(JSON.parse(m.files.get("/h/.ppm/status.json")!)).toEqual({ ...status, supervisorPid: 4242 });
    expect(m.notified[0]).toMatch(/^EXTEND_TIMEOUT_USEC=\d+$/);
    expect(Number(m.notified[0].split("=")[1])).toBeGreaterThan(600_000_000);
  });

  test("not an upgrade hand-over (a running supervisor, or the ppm command): status.json is left alone", () => {
    for (const [status, entry, args] of [
      [{ state: "running", supervisorPid: 100 }, "src/services/supervisor.ts", ["__supervise__", "8080"]],
      [{ state: "upgrading", supervisorPid: 100 }, "bin", ["start"]],
    ] as const) {
      const m = machine({ files: { "/h/.ppm/status.json": JSON.stringify(status) } });
      heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: entry === "bin" ? "bin" : `${m.pkg}/${entry}`, args: [...args] }, m.deps);
      expect(JSON.parse(m.files.get("/h/.ppm/status.json")!)).toEqual(status);
      expect(m.notified).toHaveLength(0);
    }
  });

  test("0.28 data present: nothing installed, the way back printed, exit 1", () => {
    const m = machine({ files: { "/h/.ppm/ppm-rs.db": "" } });
    const r = heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps);
    expect(r).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(0);
    expect(m.printed.join("\n")).toContain("PPM 0.28 data is already here");
    expect(m.printed.join("\n")).toContain("npm install -g @hienlh/ppm@0.27.4");
    expect(m.files.has(`/h/.ppm/${MARKER}`)).toBe(false);
  });

  test("the reinstall fails: the manual command printed, exit 1, and the next launch does not try again", () => {
    const m = machine({ installOk: false });
    const opts = { packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] };
    expect(heal(opts, m.deps)).toEqual({ exitCode: 1 });
    expect(m.printed.join("\n")).toContain("npm ERR! 404 Not Found");
    expect(m.printed.at(-1)).toContain("Run it by hand: npm install -g @hienlh/ppm@0.27.4");
    expect(JSON.parse(m.files.get(`/h/.ppm/${MARKER}`)!)).toMatchObject({ ok: false, error: "exit 1" });
    // systemd starts the launcher again: no second install.
    expect(heal(opts, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(1);
    expect(m.printed.join("\n")).toContain("already failed once");
  });

  test("an install that exits 0 but leaves another version is a failure", () => {
    const m = machine();
    m.deps.spawnSync = () => ({ status: 0, error: null, output: "" });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(JSON.parse(m.files.get(`/h/.ppm/${MARKER}`)!).error).toContain("left 0.28.0");
  });

  test("started by a heal: never heals again", () => {
    const m = machine({ env: { [CHAIN_ENV]: `0.28.0@${NOW - 1000}` } });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(0);
  });

  test("another heal holds the lock: no second install", () => {
    const m = machine({ files: { "/h/.ppm/selfheal-0.28.lock": String(NOW) } });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(0);
    expect(m.printed.join("\n")).toContain("right now");
  });

  test("a heal in progress (lock held, marker not done yet) reads as busy, never as a failure", () => {
    const marker = JSON.stringify({ fromVersion: "0.28.0", toVersion: "0.27.4", at: NOW, ok: null });
    const m = machine({ files: { "/h/.ppm/selfheal-0.28.lock": String(NOW), [`/h/.ppm/${MARKER}`]: marker } });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.printed.join("\n")).toContain("right now");
    expect(m.printed.join("\n")).not.toContain("failed");
    // The lock of a heal that was killed goes stale: then the half-done marker counts as a failure.
    m.deps.mtime = () => NOW - 20 * 60_000;
    m.printed.length = 0;
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.printed.join("\n")).toContain("already failed once");
    expect(m.spawned).toHaveLength(0);
    expect(m.files.has("/h/.ppm/selfheal-0.28.lock")).toBe(false);
  });

  test("ppm --version / --help / status: the line, exit 0, nothing installed or written", () => {
    for (const args of [["--version"], ["--help"], ["status"], []]) {
      const m = machine();
      const before = new Map(m.files);
      expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args }, m.deps)).toEqual({ exitCode: 0 });
      expect(m.spawned).toHaveLength(0);
      expect(m.files).toEqual(before);
      expect(m.printed.join("\n")).toContain("0.28 has no build for this machine yet. PPM 0.27.4 runs here: npm install -g @hienlh/ppm@0.27.4");
    }
  });

  test("ppm --version answers the installed version on stdout; the notice stays on stderr", () => {
    for (const args of [["--version"], ["-v"], ["-V"], ["version"]]) {
      const m = machine();
      heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args }, m.deps);
      expect(m.stdout).toEqual(["0.28.0"]);
      expect(m.printed.join("\n")).not.toContain("0.28.0\n");
    }
    const help = machine();
    heal({ packageRoot: help.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["--help"] }, help.deps);
    expect(help.stdout).toEqual([]);
  });

  test("ppm --profile dev start is a start; ppm -p 9000 start too", () => {
    expect(commandKind("bin", ["--profile", "dev", "start"])).toBe("start");
    expect(commandKind("bin", ["-p", "9000", "start"])).toBe("start");
    expect(commandKind("bin", ["--profile", "dev", "--version"])).toBe("read-only");
    expect(commandKind("bin", ["--profile", "dev", "stop"])).toBe("other");
    expect(commandKind("bin", ["chat", "start"])).toBe("other");
  });

  test("a heal that worked is not repeated for that version, and says why (omit=optional)", () => {
    const m = machine();
    const opts = { packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] };
    expect(heal(opts, m.deps).run).toBeDefined();
    // npm put 0.28.0 back without its binary again.
    m.files.set(`${m.pkg}/package.json`, JSON.stringify({ name: "@hienlh/ppm", version: "0.28.0" }));
    expect(heal(opts, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(1);
    expect(m.printed.join("\n")).toContain("omit=optional");
  });

  test("a lock taken from under us (two launchers took over a stale one) stops the one it does not name", () => {
    const m = machine();
    const create = m.deps.createExclusive;
    m.deps.createExclusive = (p: string, s: string) => {
      create(p, s);
      // Another launcher removes it and takes it just after.
      m.files.set(p.replace(/\\/g, "/"), JSON.stringify({ pid: 5555, at: NOW }));
    };
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(0);
    expect(m.files.has(`/h/.ppm/${MARKER}`)).toBe(false);
    // Its lock is left to its holder.
    expect(JSON.parse(m.files.get("/h/.ppm/selfheal-0.28.lock")!).pid).toBe(5555);
  });

  test("another command (ppm stop, config set): the line and the command, exit 1, nothing installed", () => {
    const m = machine();
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["stop"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(0);
    expect(m.printed.join("\n")).toContain("this command did not run");
  });

  test("the supervisor entry run without __supervise__ is not a start", () => {
    const m = machine();
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: `${m.pkg}/src/services/supervisor.ts`, args: ["--version"] }, m.deps)).toEqual({ exitCode: 0 });
    expect(m.spawned).toHaveLength(0);
  });

  test("a fresh machine (no 0.27 data): ppm start prints the exact install command, exit 1, writes nothing", () => {
    for (const [root, bunEnv, cmd] of [
      ["/n/lib/node_modules/@hienlh/ppm", {}, "npm install -g @hienlh/ppm@0.27.4"],
      ["/b/install/global/node_modules/@hienlh/ppm", { BUN_INSTALL: "/b" }, "bun install -g @hienlh/ppm@0.27.4"],
    ] as const) {
      const m = machine({ fresh: true, env: { ...bunEnv } });
      const before = new Map(m.files);
      expect(heal({ packageRoot: root, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
      expect(m.spawned).toHaveLength(0);
      expect(m.files).toEqual(before);
      expect(m.printed.join("\n")).toContain(`PPM 0.27.4 runs here: ${cmd}`);
    }
  });

  test("a scratch PPM_HOME does not hide a 0.28 running in the real ~/.ppm", () => {
    const m = machine({ env: { PPM_HOME: "/tmp/scratch" }, files: { "/h/.ppm/ppm-rs.db": "" } });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.spawned).toHaveLength(0);
  });

  test("a profile's 0.28 database counts as 0.28 data", () => {
    const m = machine({ files: { "/h/.ppm/ppm.db": "", "/h/.ppm/ppm-rs.dev.db": "" } });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.printed.join("\n")).toContain("ppm-rs.dev.db");
  });

  test("a refusal repeated by systemd every 3 s reaches ppm.log once", () => {
    const m = machine({ files: { "/h/.ppm/ppm-rs.db": "" } });
    for (let i = 0; i < 5; i++) heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps);
    expect(m.files.get("/h/.ppm/ppm.log")!.trim().split("\n")).toHaveLength(1);
    // Every run still says why on stderr (the journal).
    expect(m.printed.filter((l) => l.includes("0.28 data is already here"))).toHaveLength(5);
  });

  test("the lock of a holder that died is taken over at once", () => {
    const m = machine({ files: { "/h/.ppm/selfheal-0.28.lock": JSON.stringify({ pid: 999, at: NOW }) } });
    const r = heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps);
    expect(r.run).toBeDefined();
    expect(m.spawned).toHaveLength(1);
  });

  test("a live holder keeps its lock", () => {
    const m = machine({ files: { "/h/.ppm/selfheal-0.28.lock": JSON.stringify({ pid: 777, at: NOW }) } });
    m.livePids.add(777);
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.printed.join("\n")).toContain("right now");
  });

  test("a folder PPM cannot write: says so (not 'busy'), installs nothing", () => {
    const m = machine();
    m.deps.createExclusive = () => {
      throw Object.assign(new Error("EROFS: read-only file system"), { code: "EROFS" });
    };
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps)).toEqual({ exitCode: 1 });
    expect(m.printed.join("\n")).toContain("cannot write");
    expect(m.spawned).toHaveLength(0);
  });

  test("a chain variable 0.27.4 handed on long ago does not block a heal", () => {
    const m = machine({ env: { [CHAIN_ENV]: `0.28.0@${NOW - 30 * 86_400_000}` } });
    expect(heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps).run).toBeDefined();
  });

  test("PPM_HOME is where the marker and the log go", () => {
    const m = machine({ env: { PPM_HOME: "/data/p" } });
    heal({ packageRoot: m.pkg, installedVersion: "0.28.0", problem, entry: "bin", args: ["start"] }, m.deps);
    expect(m.files.has(join("/data/p", MARKER).replace(/\\/g, "/"))).toBe(true);
  });
});
