// Paired TS==Rust contract for Family (3): watchdog (__ensure_supervisor__),
// ensure-supervisor decision table, leftover recovery, recorded-pid reuse guard,
// system-commit exhaustion math, and live end-to-end __ensure_supervisor__ recovery.
//
// Runs strictly inside bwrap on reserved ports 8413 (Rust) and 8415 (TS).
// Never touches ~/.ppm or the real host.
import {
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { Database } from "bun:sqlite";

const BUN = "/tools/bun";
const RS_BIN = "/tools/ppm-server";
const RS_PORT = Number(process.env.PPM_RS_PORT || 8413);
const TS_PORT = Number(process.env.PPM_TS_PORT || 8415);
const SCRATCH = "/scratch";

let passed = 0;
let failed = 0;

function pass(msg) {
  passed++;
  console.log(`PASS ${msg}`);
}

function fail(msg, detail) {
  failed++;
  console.error(`FAIL ${msg}${detail ? `: ${detail}` : ""}`);
}

function assert(cond, msg, detail) {
  if (cond) pass(msg);
  else fail(msg, detail);
}

function deepEq(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

function isAlive(pid) {
  if (!pid || pid <= 0) return false;
  try {
    process.kill(pid, 0);
  } catch {
    return false;
  }
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf-8");
    const rp = stat.lastIndexOf(")");
    const st = stat.slice(rp + 1).trim().split(/\s+/)[0];
    if (st === "Z" || st === "X") return false;
  } catch {}
  return true;
}

async function waitFor(fn, timeoutMs = 15_000, stepMs = 150) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const v = await fn();
    if (v) return v;
    await Bun.sleep(stepMs);
  }
  return null;
}

async function probeHealth(port) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/api/health`, {
      signal: AbortSignal.timeout(1000),
    });
    return r.ok;
  } catch {
    return false;
  }
}

function runCmd(cmd, env, timeout = 15_000) {
  const proc = Bun.spawnSync({
    cmd,
    env,
    stdout: "pipe",
    stderr: "pipe",
    timeout,
  });
  return {
    exitCode: proc.exitCode ?? 124,
    stdout: proc.stdout.toString(),
    stderr: proc.stderr.toString(),
  };
}

function runRsHelper(flag, payloadObj) {
  const r = runCmd(
    [RS_BIN, "__ensure_supervisor__", flag, JSON.stringify(payloadObj)],
    {
      HOME: "/scratch/home",
      PATH: "/tools:/usr/bin",
      PPM_RS_HOME: "/scratch/rust",
      // Guard against pre-implementation binary falling through to HTTP server bind.
      PPM_RS_PORT: "0",
    },
    5000,
  );
  let json = null;
  try {
    const lines = r.stdout.trim().split("\n").filter(Boolean);
    json = JSON.parse(lines[lines.length - 1]);
  } catch {}
  return { ...r, json };
}

function seedTunnelOffTs(dir) {
  mkdirSync(dir, { recursive: true });
  const db = new Database(join(dir, "ppm.db"));
  db.exec(
    "CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT DEFAULT (datetime('now')))",
  );
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('tunnel', ?)").run(
    JSON.stringify({ enabled: false }),
  );
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('port', ?)").run(
    String(TS_PORT),
  );
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('host', ?)").run(
    "127.0.0.1",
  );
  db.close();
}

function seedTunnelOffRs(dir) {
  mkdirSync(dir, { recursive: true });
  const db = new Database(join(dir, "ppm-rs.db"));
  db.exec(
    "CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)",
  );
  db.query("INSERT OR REPLACE INTO settings(key, value) VALUES('tunnel', ?)").run(
    JSON.stringify({ enabled: false }),
  );
  db.close();
}

function cleanupStatusTree(dir) {
  try {
    const st = JSON.parse(readFileSync(join(dir, "status.json"), "utf-8"));
    for (const k of ["supervisorPid", "pid", "edgePid"]) {
      const p = st[k];
      if (typeof p === "number" && p > 1) {
        try {
          process.kill(p, "SIGTERM");
        } catch {}
      }
    }
  } catch {}
}

// ─── 1. Pure decideEnsure parity ──────────────────────────────────────────────
async function testDecideEnsure() {
  const mod = await import("/oracle/src/services/supervisor-watchdog/ensure-supervisor-decision.ts");
  const { decideEnsure, MAX_STARTS, START_WINDOW_MS, MAX_MEMORY_WAIT_MS, UPGRADE_GRACE_MS } = mod;

  const NOW = 10_000_000_000;
  const BOOT = NOW - 5 * 60 * 60_000;
  const base = {
    now: NOW,
    bootAt: BOOT,
    statusState: "running",
    statusAgeMs: 5_000,
    supervisorAlive: false,
    state: { starts: [], bootHandledAt: BOOT + 1000 },
    memoryExhausted: false,
  };

  const fullStarts = Array.from(
    { length: MAX_STARTS },
    (_, i) => NOW - 60_000 * (MAX_STARTS - i),
  );

  const cases = [
    ["running", { ...base, supervisorAlive: true, state: { starts: [] } }],
    ["died-start", { ...base }],
    ["not-wanted-null", { ...base, statusState: null }],
    ["not-wanted-stopped", { ...base, statusState: "stopped" }],
    ["not-wanted-stopping", { ...base, statusState: "stopping" }],
    ["boot-pending-before-boot", { ...base, statusState: null, state: { starts: [], bootHandledAt: BOOT - 1 } }],
    ["boot-pending-empty-memory-exhausted", { ...base, statusState: null, memoryExhausted: true, state: { starts: [] } }],
    ["upgrading-within-grace", { ...base, statusState: "upgrading", statusAgeMs: UPGRADE_GRACE_MS - 1 }],
    ["upgrading-expired", { ...base, statusState: "upgrading", statusAgeMs: UPGRADE_GRACE_MS }],
    ["low-mem-first-wait", { ...base, memoryExhausted: true }],
    ["low-mem-second-wait", { ...base, now: NOW + 120_000, memoryExhausted: true, state: { starts: [], bootHandledAt: BOOT + 1000, waitingSince: NOW } }],
    ["low-mem-recovered", { ...base, now: NOW + 240_000, memoryExhausted: false, state: { starts: [], bootHandledAt: BOOT + 1000, waitingSince: NOW } }],
    ["low-mem-max-wait-start", { ...base, now: NOW + MAX_MEMORY_WAIT_MS, memoryExhausted: true, state: { starts: [], bootHandledAt: BOOT + 1000, waitingSince: NOW } }],
    ["rate-limit-give-up", { ...base, state: { starts: fullStarts, bootHandledAt: BOOT + 1 } }],
    ["rate-limit-already-gave-up", { ...base, now: NOW + 120_000, state: { starts: fullStarts, bootHandledAt: BOOT + 1, gaveUpAt: NOW } }],
    ["rate-limit-aged-out", { ...base, now: NOW + START_WINDOW_MS, state: { starts: fullStarts, bootHandledAt: BOOT + 1, gaveUpAt: NOW } }],
  ];

  // Clean undefined keys for JSON equality
  const clean = (v) => JSON.parse(JSON.stringify(v));

  let tsOk = true;
  const tsResults = {};
  for (const [name, facts] of cases) {
    tsResults[name] = clean(decideEnsure(facts));
  }
  assert(
    tsOk &&
      tsResults["running"].decision.reason === "running" &&
      tsResults["died-start"].decision.why === "died" &&
      tsResults["boot-pending-empty-memory-exhausted"].decision.why === "boot" &&
      tsResults["upgrading-within-grace"].decision.reason === "upgrading" &&
      tsResults["upgrading-expired"].decision.why === "died" &&
      tsResults["low-mem-max-wait-start"].decision.afterWaitMs === MAX_MEMORY_WAIT_MS &&
      tsResults["rate-limit-give-up"].decision.action === "give-up" &&
      tsResults["rate-limit-already-gave-up"].decision.reason === "gave-up" &&
      tsResults["rate-limit-aged-out"].decision.action === "start",
    "decideEnsure: TS matches expected 16-case decision table",
    JSON.stringify(tsResults),
  );

  const rsMismatches = [];
  for (const [name, facts] of cases) {
    const rs = runRsHelper("--decide-json", facts);
    if (rs.exitCode !== 0 || !rs.json || !deepEq(clean(rs.json), tsResults[name])) {
      rsMismatches.push(`${name}: TS=${JSON.stringify(tsResults[name])} RS=${JSON.stringify(rs.json)} exit=${rs.exitCode} err=${rs.stderr.trim()}`);
    }
  }
  assert(
    rsMismatches.length === 0,
    "decideEnsure: TS == Rust exact parity across all 16 cases",
    rsMismatches.slice(0, 3).join(" | "),
  );
}

// ─── 2. Pure leftover-recovery + recorded-pid + system-commit parity ──────────
async function testLeftoverAndRecordedPidAndCommit() {
  const { leftoverPidsToKill, edgeHoldsPort } = await import(
    "/oracle/src/services/supervisor-watchdog/leftover-recovery.ts"
  );
  const { isRecordedProcess } = await import(
    "/oracle/src/services/supervisor-watchdog/recorded-pid.ts"
  );
  const { parseLinuxMeminfo, commitExhausted, describeCommit } = await import(
    "/oracle/src/services/system-commit.ts"
  );

  const leftoverCases = [
    {
      name: "live-running-keeps-tunnel",
      prev: { state: "running", supervisorPid: 101, pid: 102, tunnelPid: 103 },
      alivePids: [101, 102, 103],
      boot: { bootAt: 1000, statusWrittenAt: 2000 },
    },
    {
      name: "stopped-kills-tunnel-too",
      prev: { state: "stopped", supervisorPid: 101, pid: 102, tunnelPid: 103 },
      alivePids: [102, 103],
      boot: { bootAt: 1000, statusWrittenAt: 2000 },
    },
    {
      name: "earlier-boot-kills-nothing",
      prev: { state: "running", supervisorPid: 101, pid: 102, tunnelPid: 103 },
      alivePids: [101, 102, 103],
      boot: { bootAt: 5000, statusWrittenAt: 2000 },
    },
    {
      name: "dedupes-same-pid",
      prev: { state: "stopped", supervisorPid: 101, pid: 101, tunnelPid: 101 },
      alivePids: [101],
      boot: {},
    },
  ];

  const edgeCases = [
    { name: "matching-alive-edge", prev: { edgePid: 555 }, alivePids: [555], listener: 555 },
    { name: "unknown-listener-zero", prev: { edgePid: 555 }, alivePids: [555], listener: 0 },
    { name: "different-listener", prev: { edgePid: 555 }, alivePids: [555], listener: 777 },
    { name: "dead-edge", prev: { edgePid: 555 }, alivePids: [], listener: 555 },
  ];

  const recordedCases = [
    { name: "before-write", alive: true, startedAt: 10_000, recordedAt: 20_000 },
    { name: "within-2s-grace", alive: true, startedAt: 21_999, recordedAt: 20_000 },
    { name: "reused-after-grace", alive: true, startedAt: 22_001, recordedAt: 20_000 },
    { name: "dead", alive: false, startedAt: 10_000, recordedAt: 20_000 },
    { name: "unknown-start", alive: true, startedAt: null, recordedAt: 20_000 },
    { name: "unknown-recorded", alive: true, startedAt: 30_000, recordedAt: null },
  ];

  const tsLeftover = leftoverCases.map((c) => {
    const set = new Set(c.alivePids);
    return [c.name, leftoverPidsToKill(c.prev, (p) => set.has(p), c.boot)];
  });
  const tsEdge = edgeCases.map((c) => {
    const set = new Set(c.alivePids);
    return [c.name, edgeHoldsPort(c.prev, (p) => set.has(p), c.listener)];
  });
  const tsRecorded = recordedCases.map((c) => [
    c.name,
    isRecordedProcess(c.alive, c.startedAt === null ? undefined : c.startedAt, c.recordedAt),
  ]);

  assert(
    tsLeftover[0][1].tunnel === null &&
      deepEq(tsLeftover[0][1].pids, [101, 102]) &&
      tsLeftover[1][1].tunnel === 103 &&
      tsLeftover[2][1].pids.length === 0 &&
      tsEdge[0][1] === true &&
      tsEdge[1][1] === false &&
      tsRecorded[1][1] === true &&
      tsRecorded[2][1] === false,
    "leftover + edgeHoldsPort + isRecordedProcess: TS matches expected contract",
    JSON.stringify({ tsLeftover, tsEdge, tsRecorded }),
  );

  const rsLeft = runRsHelper("--leftover-json", { leftoverCases, edgeCases, recordedCases });
  const expectedCombined = {
    leftover: Object.fromEntries(tsLeftover),
    edge: Object.fromEntries(tsEdge),
    recorded: Object.fromEntries(tsRecorded),
  };
  assert(
    rsLeft.exitCode === 0 && rsLeft.json && deepEq(rsLeft.json, expectedCombined),
    "leftover + edgeHoldsPort + isRecordedProcess: TS == Rust exact parity",
    `TS=${JSON.stringify(expectedCombined)} RS=${JSON.stringify(rsLeft.json)} exit=${rsLeft.exitCode} err=${rsLeft.stderr.trim()}`,
  );

  // System commit parity
  const memHealthy =
    "MemTotal:       32768000 kB\nMemFree:         8000000 kB\nMemAvailable:   16384000 kB\nSwapTotal:       8192000 kB\nSwapFree:        8192000 kB\n";
  const memExhausted =
    "MemTotal:       32768000 kB\nMemFree:          100000 kB\nMemAvailable:    1024000 kB\nSwapTotal:       8192000 kB\nSwapFree:         512000 kB\n";
  const memShareExhausted =
    "MemTotal:      104857600 kB\nMemAvailable:    4096000 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n";
  const memMissing = "MemTotal: 1024 kB\n";

  const evalTsCommit = (text) => {
    const c = parseLinuxMeminfo(text);
    return {
      commit: c,
      exhausted: commitExhausted(c),
      description: c ? describeCommit(c) : null,
    };
  };
  const tsCommit = {
    healthy: evalTsCommit(memHealthy),
    exhaustedMb: evalTsCommit(memExhausted),
    exhaustedShare: evalTsCommit(memShareExhausted),
    missing: evalTsCommit(memMissing),
  };
  assert(
    tsCommit.healthy.exhausted === false &&
      tsCommit.exhaustedMb.exhausted === true &&
      tsCommit.exhaustedShare.exhausted === true &&
      tsCommit.missing.commit === null &&
      tsCommit.missing.exhausted === false,
    "system-commit: TS matches expected thresholds (<=2048MB or <=5%)",
    JSON.stringify(tsCommit),
  );
  const rsCommit = runRsHelper("--commit-json", {
    healthy: memHealthy,
    exhaustedMb: memExhausted,
    exhaustedShare: memShareExhausted,
    missing: memMissing,
  });
  assert(
    rsCommit.exitCode === 0 && rsCommit.json && deepEq(rsCommit.json, tsCommit),
    "system-commit: TS == Rust exact parity",
    `TS=${JSON.stringify(tsCommit)} RS=${JSON.stringify(rsCommit.json)} exit=${rsCommit.exitCode} err=${rsCommit.stderr.trim()}`,
  );
}

// ─── 3. Live end-to-end __ensure_supervisor__ runs (inside bwrap) ────────────
async function testLiveEnsureSupervisor() {
  const tsDir = join(SCRATCH, "wd-live-ts");
  const rsDir = join(SCRATCH, "wd-live-rs");
  seedTunnelOffTs(tsDir);
  seedTunnelOffRs(rsDir);

  // Spawn an unrelated non-PPM process (`sleep 30`) to test the reused-PID image check!
  const decoy = Bun.spawn({ cmd: ["/usr/bin/sleep", "30"], stdout: "ignore", stderr: "ignore" });
  const decoyPid = decoy.pid;

  try {
    // 3a. Dead supervisor (status.json says state=running, supervisorPid points to decoy `sleep`!)
    // Both TS and Rust must see decoy's image is NOT a supervisor, leave decoy ALIVE,
    // record a start, write .restart-reason, log "its last run did not stop", and bring up PPM!
    const now = Date.now();
    const recentBootHandled = { starts: [], bootHandledAt: now - 1000 };
    writeFileSync(join(tsDir, "watchdog-state.json"), JSON.stringify(recentBootHandled));
    writeFileSync(join(rsDir, "watchdog-state.json"), JSON.stringify(recentBootHandled));
    writeFileSync(
      join(tsDir, "status.json"),
      JSON.stringify({ supervisorPid: decoyPid, state: "running", port: TS_PORT, host: "127.0.0.1" }),
    );
    writeFileSync(
      join(rsDir, "status.json"),
      JSON.stringify({ supervisorPid: decoyPid, state: "running", port: RS_PORT, host: "127.0.0.1" }),
    );

    // Run TS __ensure_supervisor__ (via runEnsureSupervisor with detached __supervise__ launcher
    // so it stays self-contained in the bwrap scratch dir without needing real host CLI install)
    const tsDriver = `
      import { writeRestartRequest } from "/oracle/src/services/restart-news/start-reason.ts";
      import { runEnsureSupervisor } from "/oracle/src/services/supervisor-watchdog/ensure-supervisor.ts";
      const dir = ${JSON.stringify(tsDir)};
      const port = ${TS_PORT};
      const decision = await runEnsureSupervisor({
        ppmDir: dir,
        start: async (d, _st, dec) => {
          writeRestartRequest(d, dec.why === "boot"
            ? { kind: "boot", requestedBy: "PPM's watchdog task (Task Scheduler), at logon" }
            : { kind: "manual", detail: "PPM's watchdog task found PPM not running", requestedBy: "PPM's watchdog task (Task Scheduler)" });
          const child = Bun.spawn({
            cmd: ["/tools/bun", "/oracle/src/services/supervisor.ts", "__supervise__", String(port), "127.0.0.1"],
            env: { ...process.env, PPM_HOME: d },
            stdin: "ignore",
            stdout: "ignore",
            stderr: "ignore",
          });
          child.unref();
        },
        notifyGaveUp: async () => {},
      });
      console.log(JSON.stringify(decision));
    `;
    const tsRun1 = runCmd(
      [BUN, "-e", tsDriver],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_HOME: tsDir },
      15_000,
    );
    const rsRun1 = runCmd(
      [RS_BIN, "__ensure_supervisor__"],
      {
        HOME: "/scratch/home",
        PATH: "/tools:/usr/bin",
        PPM_RS_HOME: rsDir,
        PPM_RS_PORT: "0",
      },
      15_000,
    );

    const tsUp = await waitFor(() => probeHealth(TS_PORT), 15_000);
    const rsUp = await waitFor(() => probeHealth(RS_PORT), 15_000);

    const tsSt1 = existsSync(join(tsDir, "status.json"))
      ? JSON.parse(readFileSync(join(tsDir, "status.json"), "utf-8"))
      : null;
    const rsSt1 = existsSync(join(rsDir, "status.json"))
      ? JSON.parse(readFileSync(join(rsDir, "status.json"), "utf-8"))
      : null;
    const tsWd1 = JSON.parse(readFileSync(join(tsDir, "watchdog-state.json"), "utf-8"));
    const rsWd1 = JSON.parse(readFileSync(join(rsDir, "watchdog-state.json"), "utf-8"));
    const tsLog1 = existsSync(join(tsDir, "ppm.log")) ? readFileSync(join(tsDir, "ppm.log"), "utf-8") : "";
    const rsLog1 = existsSync(join(rsDir, "ppm.log")) ? readFileSync(join(rsDir, "ppm.log"), "utf-8") : "";

    assert(
      tsRun1.exitCode === 0 &&
        tsUp &&
        tsSt1?.supervisorPid > 0 &&
        tsSt1.supervisorPid !== decoyPid &&
        tsWd1.starts.length === 1 &&
        tsLog1.includes("its last run did not stop") &&
        isAlive(decoyPid),
      "live __ensure_supervisor__ recovery (non-PPM decoy PID): TS brings up PPM and spares decoy",
      `exit=${tsRun1.exitCode} up=${tsUp} st=${JSON.stringify(tsSt1)} wd=${JSON.stringify(tsWd1)} decoyAlive=${isAlive(decoyPid)}`,
    );

    assert(
      rsRun1.exitCode === 0 &&
        rsUp &&
        rsSt1?.supervisorPid > 0 &&
        rsSt1.supervisorPid !== decoyPid &&
        rsWd1.starts.length === 1 &&
        rsLog1.includes("its last run did not stop") &&
        isAlive(decoyPid),
      "live __ensure_supervisor__ recovery (non-PPM decoy PID): Rust brings up PPM and spares decoy",
      `exit=${rsRun1.exitCode} up=${rsUp} st=${JSON.stringify(rsSt1)} wd=${JSON.stringify(rsWd1)} err=${rsRun1.stderr.trim()} decoyAlive=${isAlive(decoyPid)}`,
    );

    // 3b. Running again while supervisor is alive: idempotent no-op!
    const tsSupBefore = tsSt1?.supervisorPid;
    const rsSupBefore = rsSt1?.supervisorPid;
    const tsRun2 = runCmd(
      [BUN, "-e", tsDriver],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_HOME: tsDir },
      10_000,
    );
    const rsRun2 = runCmd(
      [RS_BIN, "__ensure_supervisor__"],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_RS_HOME: rsDir, PPM_RS_PORT: "0" },
      10_000,
    );
    const tsWd2 = JSON.parse(readFileSync(join(tsDir, "watchdog-state.json"), "utf-8"));
    const rsWd2 = JSON.parse(readFileSync(join(rsDir, "watchdog-state.json"), "utf-8"));
    const tsSt2 = JSON.parse(readFileSync(join(tsDir, "status.json"), "utf-8"));
    const rsSt2 = JSON.parse(readFileSync(join(rsDir, "status.json"), "utf-8"));

    assert(
      tsRun2.exitCode === 0 &&
        tsWd2.starts.length === 1 &&
        tsSt2.supervisorPid === tsSupBefore,
      "live __ensure_supervisor__ while running: TS is idempotent no-op",
      `wd=${JSON.stringify(tsWd2)} st=${JSON.stringify(tsSt2)}`,
    );
    assert(
      rsRun2.exitCode === 0 &&
        rsWd2.starts.length === 1 &&
        rsSt2.supervisorPid === rsSupBefore &&
        rsSt2.supervisorPid > 0 &&
        rsSt2.supervisorPid !== decoyPid,
      "live __ensure_supervisor__ while running: Rust is idempotent no-op",
      `exit=${rsRun2.exitCode} wd=${JSON.stringify(rsWd2)} st=${JSON.stringify(rsSt2)}`,
    );

    // 3b-bis. Exercise the exact command embedded in the Windows task launcher (`run-ppm.js`, JScript, UTF-16 with a
    // BOM) generated by `autostart enable --platform win32` while a live supervisor already runs: must exit 0 cleanly as
    // a no-op without spawning a duplicate.
    const vbsHome = join(SCRATCH, "wd-vbs-home");
    const vbsBin = join(SCRATCH, "wd-vbs-bin");
    mkdirSync(vbsHome, { recursive: true });
    mkdirSync(vbsBin, { recursive: true });
    writeFileSync(join(vbsBin, "schtasks"), "#!/bin/sh\nexit 0\n");
    writeFileSync(join(vbsBin, "reg"), "#!/bin/sh\nexit 0\n");
    const { chmodSync } = await import("node:fs");
    chmodSync(join(vbsBin, "schtasks"), 0o755);
    chmodSync(join(vbsBin, "reg"), 0o755);
    const vbsGen = runCmd(
      [RS_BIN, "autostart", "enable", "--port", String(RS_PORT), "--host", "127.0.0.1", "--platform", "win32"],
      { HOME: vbsHome, PATH: `${vbsBin}:/tools:/usr/bin`, USERNAME: "alice", USERDOMAIN: "MYPC", PPM_RS_PORT: "0" },
      10_000,
    );
    // The data folder is `~/.ppm` (this build shares TS's) or `~/.ppm-rs` (a ppm-rs-only home); look in both.
    const launcherPath =
      [join(vbsHome, ".ppm", "run-ppm.js"), join(vbsHome, ".ppm-rs", "run-ppm.js")].find((p) => existsSync(p)) ??
      join(vbsHome, ".ppm", "run-ppm.js");
    const launcherRaw = existsSync(launcherPath) ? readFileSync(launcherPath) : Buffer.alloc(0);
    const vbsContent =
      launcherRaw[0] === 0xff && launcherRaw[1] === 0xfe
        ? launcherRaw.subarray(2).toString("utf16le")
        : launcherRaw.toString("utf-8");
    const m = /\.Run\("\\"([^"\\]+)\\" ([^"]+)", 0, false\)/.exec(vbsContent);
    let vbsExecOk = false;
    let vbsExecDetail = `genExit=${vbsGen.exitCode} launcher=${JSON.stringify(vbsContent)}`;
    if (m) {
      const exe = m[1].replace(/\\\\/g, "\\");
      const vbsArgs = m[2].trim().split(/\s+/);
      const r = runCmd(
        [exe, ...vbsArgs],
        { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_RS_HOME: rsDir, PPM_RS_PORT: "0" },
        10_000,
      );
      const stAfter = JSON.parse(readFileSync(join(rsDir, "status.json"), "utf-8"));
      const wdAfter = JSON.parse(readFileSync(join(rsDir, "watchdog-state.json"), "utf-8"));
      vbsExecOk =
        r.exitCode === 0 &&
        stAfter.supervisorPid === rsSupBefore &&
        wdAfter.starts.length === 1;
      vbsExecDetail = `cmd=${JSON.stringify([exe, ...vbsArgs])} exit=${r.exitCode} sup=${stAfter.supervisorPid} starts=${wdAfter.starts.length}`;
    }
    assert(
      vbsExecOk,
      "generated Windows task launcher command (__ensure_supervisor__) is idempotent no-op when supervisor runs",
      vbsExecDetail,
    );

    // 3c. Cleanly take down both supervisors and delete status.json -> watchdog must leave them down!
    cleanupStatusTree(tsDir);
    cleanupStatusTree(rsDir);
    await waitFor(async () => !(await probeHealth(TS_PORT)) && !(await probeHealth(RS_PORT)), 8_000);
    rmSync(join(tsDir, "status.json"), { force: true });
    rmSync(join(rsDir, "status.json"), { force: true });

    const tsRun3 = runCmd(
      [BUN, "-e", tsDriver],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_HOME: tsDir },
      10_000,
    );
    const rsRun3 = runCmd(
      [RS_BIN, "__ensure_supervisor__"],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_RS_HOME: rsDir, PPM_RS_PORT: "0" },
      10_000,
    );
    await Bun.sleep(400);
    const tsWd3 = JSON.parse(readFileSync(join(tsDir, "watchdog-state.json"), "utf-8"));
    const rsWd3 = JSON.parse(readFileSync(join(rsDir, "watchdog-state.json"), "utf-8"));
    const tsStillDown = !(await probeHealth(TS_PORT));
    const rsStillDown = !(await probeHealth(RS_PORT));

    assert(
      tsRun3.exitCode === 0 && tsWd3.starts.length === 1 && tsStillDown,
      "live __ensure_supervisor__ after clean takedown (no status.json): TS leaves PPM down",
      `wd=${JSON.stringify(tsWd3)} down=${tsStillDown}`,
    );
    assert(
      rsRun3.exitCode === 0 &&
        rsWd3.starts.length === 1 &&
        rsStillDown &&
        rsWd2.starts.length === 1 &&
        rsSt1?.supervisorPid !== decoyPid,
      "live __ensure_supervisor__ after clean takedown (no status.json): Rust leaves PPM down",
      `exit=${rsRun3.exitCode} wd=${JSON.stringify(rsWd3)} down=${rsStillDown}`,
    );

    // 3d. Give-up notification fires ONCE on first give-up, then is suppressed on next run.
    const guNow = Date.now();
    const guStarts = Array.from({ length: 5 }, (_, i) => guNow - 60_000 * (5 - i));
    const guState = { starts: guStarts, bootHandledAt: guNow - 1000 };
    const guStatus = { state: "running", supervisorPid: 999999, port: TS_PORT, host: "127.0.0.1" };
    writeFileSync(join(tsDir, "watchdog-state.json"), JSON.stringify(guState));
    writeFileSync(join(tsDir, "status.json"), JSON.stringify(guStatus));
    writeFileSync(join(rsDir, "watchdog-state.json"), JSON.stringify(guState));
    writeFileSync(
      join(rsDir, "status.json"),
      JSON.stringify({ ...guStatus, port: RS_PORT }),
    );
    // Ensure notifications.events.memory is enabled and telegram/ntfy are off so offline bwrap runs cleanly.
    const rsGuDb = new Database(join(rsDir, "ppm-rs.db"));
    rsGuDb
      .query("INSERT OR REPLACE INTO settings(key, value) VALUES('notifications', ?)")
      .run(JSON.stringify({ events: { memory: true }, delay_seconds: 0, telegram: false, ntfy: false }));
    rsGuDb.close();

    const tsGuDriver = `
      import { runEnsureSupervisor } from "/oracle/src/services/supervisor-watchdog/ensure-supervisor.ts";
      const dir = ${JSON.stringify(tsDir)};
      const notified = [];
      const first = await runEnsureSupervisor({
        ppmDir: dir,
        start: async () => { throw new Error("unexpected start"); },
        notifyGaveUp: async (starts) => { notified.push(starts); },
      });
      const second = await runEnsureSupervisor({
        ppmDir: dir,
        start: async () => { throw new Error("unexpected start"); },
        notifyGaveUp: async (starts) => { notified.push(starts); },
      });
      console.log(JSON.stringify({ first, second, notified }));
    `;
    const tsGu = runCmd(
      [BUN, "-e", tsGuDriver],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_HOME: tsDir },
      10_000,
    );
    const rsGu1 = runCmd(
      [RS_BIN, "__ensure_supervisor__"],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_RS_HOME: rsDir, PPM_RS_PORT: "0" },
      10_000,
    );
    const rsGu2 = runCmd(
      [RS_BIN, "__ensure_supervisor__"],
      { HOME: "/scratch/home", PATH: "/tools:/usr/bin", PPM_RS_HOME: rsDir, PPM_RS_PORT: "0" },
      10_000,
    );
    let tsGuJson = null;
    try {
      tsGuJson = JSON.parse(tsGu.stdout.trim().split("\n").pop());
    } catch {}
    const rsGuDbRead = new Database(join(rsDir, "ppm-rs.db"), { readonly: true });
    const rsFeedRows = rsGuDbRead
      .query("SELECT kind, title, body FROM notification_feed WHERE title = 'PPM is down'")
      .all();
    rsGuDbRead.close();
    const rsGuState = JSON.parse(readFileSync(join(rsDir, "watchdog-state.json"), "utf-8"));
    const rsGuLog = readFileSync(join(rsDir, "ppm.log"), "utf-8");

    assert(
      tsGu.exitCode === 0 &&
        tsGuJson?.first?.action === "give-up" &&
        tsGuJson?.second?.action === "none" &&
        tsGuJson?.second?.reason === "gave-up" &&
        deepEq(tsGuJson?.notified, [5]),
      "live give-up notification: TS notifies once on first give-up and suppresses follow-up",
      `exit=${tsGu.exitCode} out=${tsGu.stdout.trim()} err=${tsGu.stderr.trim()}`,
    );
    assert(
      rsGu1.exitCode === 0 &&
        rsGu2.exitCode === 0 &&
        typeof rsGuState.gaveUpAt === "number" &&
        rsGuLog.includes("PPM was started 5 times in 30 minutes") &&
        rsFeedRows.length === 1 &&
        rsFeedRows[0].title === "PPM is down" &&
        rsFeedRows[0].body.includes("5 times in 30 minutes"),
      "live give-up notification: Rust delivers 'PPM is down' once and suppresses follow-up",
      `exits=${rsGu1.exitCode}/${rsGu2.exitCode} rows=${JSON.stringify(rsFeedRows)} state=${JSON.stringify(rsGuState)} err=${rsGu1.stderr.trim()} ${rsGu2.stderr.trim()}`,
    );
  } finally {
    try {
      decoy.kill("SIGKILL");
    } catch {}
    cleanupStatusTree(tsDir);
    cleanupStatusTree(rsDir);
  }
}

await testDecideEnsure();
await testLeftoverAndRecordedPidAndCommit();
await testLiveEnsureSupervisor();

console.log(`p15-watchdog: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
