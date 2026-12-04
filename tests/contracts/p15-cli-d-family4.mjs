// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 4:
//   lsp (list, install, remove), speech (status, install, remove, learned list/remove/restore) and
//   vault (status, lock).
// Every case runs the same command through both binaries and compares exit code, stdout and
// stderr (minus the per-binary "→ …" / "[config]" notices, the database's file name and the
// side's own home directory). Phase 1 has no server (the routes run inside the CLI), phase 2 runs
// both CLIs against a live server of their own side. Nothing here installs: a real install would
// download Whisper or a language server, and the bwrap has no network.

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8485),
  rs: Number(process.env.PPM_RS_PORT || 8483),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const strip = (s) => String(s ?? "").replace(ANSI_RE, "");
// The notice about how a binary reached the database ("→ …") and the log lines of the server
// code a command runs in-process ("[config] …") differ by name only; so do the database file and
// the home directory a path points into.
const normalize = (s) =>
  s.replaceAll("ppm-rs.db", "ppm.db").replaceAll(HOMES.ts, "<home>").replaceAll(HOMES.rs, "<home>");
const quiet = (s) =>
  normalize(
    strip(s)
      .split("\n")
      .filter((l) => !l.startsWith("→ ") && !/^\[[a-z][a-z0-9-]*\] /.test(l))
      .join("\n"),
  );

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail, null, 1));
  }
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extra,
  };
}

function command(side, args) {
  return side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
}

async function runCli(side, args, extraEnv = {}) {
  const proc = Bun.spawn(command(side, args), {
    env: baseEnv(extraEnv),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout: normalize(strip(stdout)), stderr: quiet(stderr) };
}

async function waitFor(fn, timeoutMs = 10_000, stepMs = 100) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const v = await fn();
      if (v) return v;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return null;
}

function startLiveServer(side, port) {
  return Bun.spawn(command(side, ["__serve__", String(port), "127.0.0.1"]), {
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    cwd: side === "rs" ? "/app" : undefined,
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// The CLI prints the server's own JSON as it came, so the key order inside a row is the server's:
// the Rust route lists `removable` before `origin` and `installWith`, the TS one after. Compare
// those as parsed values (keys sorted) and check each side's text is exactly what
// `JSON.stringify(parsed, null, 2)` makes of itself.
const sortKeys = (v) =>
  Array.isArray(v)
    ? v.map(sortKeys)
    : v && typeof v === "object"
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sortKeys(v[k])]))
      : v;
const JSON_BY_VALUE = new Set(["lspListJson"]);
function view(name, r) {
  if (!JSON_BY_VALUE.has(name) || r === undefined) return r;
  const parsed = JSON.parse(r.stdout);
  const exact = JSON.stringify(parsed, null, 2) + "\n" === r.stdout;
  return { ...r, stdout: JSON.stringify({ exact, value: sortKeys(parsed) }) };
}
const sameResult = (ts, rs) =>
  rs !== undefined && ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr;

// =========================================================================
// What is run: the same list with no server and against a live one
// =========================================================================
const CASES = {
  vaultStatus: ["vault", "status"],
  vaultStatusJson: ["vault", "status", "--json"],
  vaultLock: ["vault", "lock"],
  speechStatus: ["speech", "status"],
  speechStatusJson: ["speech", "status", "--json"],
  speechInstallBadModel: ["speech", "install", "--model", "no-such-model"],
  speechRemove: ["speech", "remove"],
  learnedList: ["speech", "learned", "list"],
  learnedListJson: ["speech", "learned", "list", "--json"],
  learnedListProject: ["speech", "learned", "list", "--project", "  demo  "],
  learnedListBlankProject: ["speech", "learned", "list", "--project", "   ", "--json"],
  learnedRemoveMissing: ["speech", "learned", "remove", "Nothing"],
  learnedRemoveMissingProject: ["speech", "learned", "remove", "Nothing", "--project", "demo"],
  learnedRestoreMissing: ["speech", "learned", "restore", "Nothing"],
  learnedRestoreMissingProject: ["speech", "learned", "restore", "Nothing", "--project", "demo"],
  lspList: ["lsp", "list"],
  lspListJson: ["lsp", "list", "--json"],
  lspInstallUnknown: ["lsp", "install", "no-such-server"],
  lspInstallProjectMissing: ["lsp", "install", "no-such-server", "-p", "no-such-project"],
  lspInstallEmptyProject: ["lsp", "install", "no-such-server", "--project", ""],
  lspRemoveUnknown: ["lsp", "remove", "no-such-server"],
};

// =========================================================================
// Phase 1 — no server
// =========================================================================
console.log("# phase 1: no server");
for (const [name, args] of Object.entries(CASES)) {
  const ts = await runCli("ts", args);
  const rs = await runCli("rs", args);
  check(`offline ${name}: ppm ${args.join(" ")}`, sameResult(view(name, ts), view(name, rs)), { ts, rs });
}

// =========================================================================
// Phase 2 — against a running server of each side
// =========================================================================
console.log("# phase 2: live server");
const results = { ts: {}, rs: {} };
for (const side of SIDES) {
  const port = PORTS[side];
  const proc = startLiveServer(side, port);
  try {
    const ready = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`).catch(() => null);
      return r && r.ok;
    }, 20_000);
    check(`${side}: live server started on port ${port}`, Boolean(ready));
    if (!ready) continue;
    for (const [name, args] of Object.entries(CASES)) results[side][name] = await runCli(side, args);
  } finally {
    proc.kill();
    await proc.exited;
  }
}
for (const name of Object.keys(CASES)) {
  const ts = results.ts[name];
  const rs = results.rs[name];
  check(`live ${name}: ts == rs`, ts !== undefined && sameResult(view(name, ts), view(name, rs)), { ts, rs });
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
