// Paired TS==Rust contract for #11: Supervisor/Server/Edge memory recycle & server activity reporter
// (`b22b8718:src/services/{process-recycle-policy,edge-recycle-policy,server-activity-file}.ts`,
// `src/server/server-activity-reporter.ts`, `src/services/edge-forwarder.ts`, `src/services/supervisor.ts`).
// Uses ONLY loopback servers inside bwrap (`--unshare-all`).
//
// Covers:
// 1. Default Linux behavior: recycling is OFF on Linux (`recycleLimitMB` returns null), so neither
//    supervisor nor edge recycles and `__serve__` does NOT write `server-activity.<pid>.json`.
// 2. Activity reporter + server recycle (`PPM_RECYCLE_FORCE_PLATFORM=win32`):
//    - `__serve__` prunes stale `server-activity.<old>.json` and writes `server-activity.<pid>.json`
//      with `{ pid, at, busy: false, quietSince }`.
//    - While server is busy or quiet < quietWindow, supervisor defers recycle (`Waiting`).
//    - Once quiet >= quietWindow and 3 readings >= `PPM_SERVER_RECYCLE_MB=1`, supervisor recycles
//      the server (new alive `pid`, `Memory recycle: restarting the server` logged, `server_run_log`
//      records `kind === "recycle"`).
// 3. Edge self-recycle (`PPM_EDGE_RECYCLE_MB=1`, exit code 75):
//    - Edge observes 2 readings >= 1 MB while open connections <= 2, releases public port, exits 75.
//    - Supervisor catches exit 75 and replaces the edge on the same public port without counting it
//      as a crash (`Edge forwarder replaced:`, new alive `edgePid`, `/api/health` keeps answering 200).
// 4. Supervisor self-replace recycle (`PPM_SUPERVISOR_RECYCLE_MB=1`):
//    - After 3 over-limit readings + quiet server, supervisor replaces itself (`supervisorPid` rotates
//      to a new alive PID while keeping `edgePid` alive).
import { Database } from "bun:sqlite";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8465),
  rs: Number(process.env.PPM_RS_PORT || 8463),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail));
  }
}

function isAlive(pid) {
  if (typeof pid !== "number" || pid <= 0) return false;
  try {
    process.kill(pid, 0);
  } catch {
    return false;
  }
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    const rp = stat.lastIndexOf(")");
    const st = rp >= 0 ? stat.slice(rp + 1).trim().split(/\s+/)[0] : "";
    if (st === "Z" || st === "X") return false;
  } catch {}
  return true;
}

function killIfAlive(pid) {
  if (isAlive(pid)) {
    try { process.kill(pid, "SIGKILL"); } catch {}
  }
}

async function waitFor(fn, timeoutMs = 15_000, stepMs = 50) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const val = await fn();
      if (val) return val;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return false;
}

function readStatus(side) {
  const p = join(HOMES[side], "status.json");
  if (!existsSync(p)) return null;
  try {
    return JSON.parse(readFileSync(p, "utf8"));
  } catch {
    return null;
  }
}

function readLog(side) {
  const p = join(HOMES[side], "ppm.log");
  return existsSync(p) ? readFileSync(p, "utf8") : "";
}

function writeSetting(side, key, value) {
  mkdirSync(HOMES[side], { recursive: true });
  const jsonStr = JSON.stringify(value);
  if (side === "ts") {
    const db = new Database(join(HOMES.ts, "ppm.db"));
    try {
      db.run(
        "CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT DEFAULT (datetime('now')))",
      );
      db.run("INSERT OR REPLACE INTO config (key, value) VALUES (?1, ?2)", [key, jsonStr]);
    } finally {
      db.close();
    }
  } else {
    const db = new Database(join(HOMES.rs, "ppm-rs.db"));
    try {
      db.run("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
      db.run("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", [key, jsonStr]);
    } finally {
      db.close();
    }
  }
}

function readRunLog(side) {
  try {
    if (side === "ts") {
      const db = new Database(join(HOMES.ts, "ppm.db"), { readonly: true });
      try {
        const row = db.query("SELECT value FROM config WHERE key = 'server_run_log'").get();
        return row ? JSON.parse(row.value) : [];
      } finally {
        db.close();
      }
    } else {
      const db = new Database(join(HOMES.rs, "ppm-rs.db"), { readonly: true });
      try {
        const row = db.query("SELECT value FROM settings WHERE key = 'server_run_log'").get();
        return row ? JSON.parse(row.value) : [];
      } finally {
        db.close();
      }
    }
  } catch {
    return [];
  }
}

async function healthOk(port) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}/api/health`, {
      signal: AbortSignal.timeout(1500),
    });
    return res.status === 200;
  } catch {
    return false;
  }
}

function spawnSupervisor(side, extraEnv = {}) {
  const port = PORTS[side];
  const env = {
    ...process.env,
    PPM_SUPERVISOR_BACKOFF_BASE_MS: "100",
    NOTIFY_SOCKET: `/scratch/${side}-rec-notify.sock`,
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extraEnv,
  };
  delete env.INVOCATION_ID;
  const cmd = side === "ts"
    ? ["/tools/bun", "/oracle/src/index.ts", "__supervise__", String(port), "127.0.0.1"]
    : ["/tools/ppm-server", "__supervise__", String(port), "127.0.0.1"];
  const proc = Bun.spawn(cmd, { stdin: "ignore", stdout: "ignore", stderr: "ignore", env });
  return { proc, pid: proc.pid };
}

async function stopSupervisor(side, supPid, trackedPids) {
  const st = readStatus(side);
  if (st) {
    for (const k of ["supervisorPid", "pid", "edgePid"]) {
      if (typeof st[k] === "number" && st[k] > 0) trackedPids.add(st[k]);
    }
  }
  const activeSup = typeof st?.supervisorPid === "number" && isAlive(st.supervisorPid) ? st.supervisorPid : supPid;
  if (isAlive(activeSup)) {
    try { process.kill(activeSup, "SIGTERM"); } catch {}
  }
  await waitFor(
    () => !isAlive(activeSup) && !isAlive(st?.pid) && !isAlive(st?.edgePid),
    8_000,
    50,
  );
  for (const pid of trackedPids) killIfAlive(pid);
  trackedPids.clear();
}

function resetHome(side) {
  const home = HOMES[side];
  rmSync(home, { recursive: true, force: true });
  mkdirSync(home, { recursive: true });
  writeSetting(side, "tunnel", { enabled: false });
  writeSetting(side, "share_host", { enabled: false });
}

async function exerciseSide(side) {
  const port = PORTS[side];
  const home = HOMES[side];
  const tracked = new Set();
  const out = {};

  try {
    // 1. Linux default: recycling is off, no server-activity.<pid>.json written
    resetHome(side);
    const sup1 = spawnSupervisor(side);
    tracked.add(sup1.pid);
    const up1 = await waitFor(async () => {
      const st = readStatus(side);
      return st && st.supervisorPid === sup1.pid && typeof st.pid === "number" && (await healthOk(port));
    }, 15_000, 60);
    await Bun.sleep(400);
    const st1 = readStatus(side);
    const actPath1 = st1?.pid ? join(home, `server-activity.${st1.pid}.json`) : null;
    out.linuxDefaultOff = {
      ready: Boolean(up1),
      noActivityFileOnLinux: Boolean(actPath1 && !existsSync(actPath1)),
    };
    await stopSupervisor(side, sup1.pid, tracked);

    // 2. Server activity reporter + server recycle (PPM_SERVER_RECYCLE_MB=1)
    resetHome(side);
    const staleActPath = join(home, "server-activity.999999.json");
    writeFileSync(staleActPath, JSON.stringify({ pid: 999999, at: Date.now(), busy: false, quietSince: 1 }));
    const sup2 = spawnSupervisor(side, {
      PPM_RECYCLE_FORCE_PLATFORM: "win32",
      PPM_SUPERVISOR_RECYCLE_MB: "0",
      PPM_SERVER_RECYCLE_MB: "1",
      PPM_EDGE_RECYCLE_MB: "0",
      PPM_RECYCLE_QUIET_MS: "900",
      PPM_RECYCLE_COOLDOWN_MS: "60000",
      PPM_PROCESS_RECYCLE_INTERVAL_MS: "150",
      PPM_SERVER_ACTIVITY_INTERVAL_MS: "150",
    });
    tracked.add(sup2.pid);
    let initialServerPid = null;
    let sawActivityFile = false;
    let stalePruned = false;
    const up2 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== sup2.pid || typeof st.pid !== "number") return false;
      if (initialServerPid === null) initialServerPid = st.pid;
      const p = join(home, `server-activity.${initialServerPid}.json`);
      if (existsSync(p)) {
        try {
          const parsed = JSON.parse(readFileSync(p, "utf8"));
          if (parsed.pid === initialServerPid && parsed.busy === false && typeof parsed.quietSince === "number") {
            sawActivityFile = true;
          }
        } catch {}
      }
      stalePruned = !existsSync(staleActPath);
      return sawActivityFile && stalePruned && (await healthOk(port));
    }, 15_000, 40);

    const serverRecycled = up2
      ? await waitFor(async () => {
          const st = readStatus(side);
          if (!st || typeof st.pid !== "number" || st.pid === initialServerPid) return false;
          if (!isAlive(st.pid)) return false;
          return await healthOk(port);
        }, 12_000, 60)
      : false;
    const log2 = readLog(side);
    const runLog2 = readRunLog(side);
    const runs2 = Array.isArray(runLog2?.runs) ? runLog2.runs : [];
    const hasRecycleRunEntry = runs2.some((e) => e?.startReason === "recycle");
    out.serverActivityAndRecycle = {
      readyAndReportedActivity: Boolean(up2 && sawActivityFile),
      staleActivityPruned: Boolean(stalePruned),
      deferredWhileNotQuietEnough: log2.includes("The server is over its memory limit; recycling it once PPM is quiet"),
      serverRecycledToNewPid: Boolean(serverRecycled),
      loggedServerRecycle: log2.includes("Memory recycle: restarting the server"),
      runLogRecordedRecycleReason: Boolean(hasRecycleRunEntry),
    };
    await stopSupervisor(side, sup2.pid, tracked);

    // 3. Edge self-recycle (exit code 75) & immediate supervisor replacement on same public port
    resetHome(side);
    const sup3 = spawnSupervisor(side, {
      PPM_RECYCLE_FORCE_PLATFORM: "win32",
      PPM_SUPERVISOR_RECYCLE_MB: "0",
      PPM_SERVER_RECYCLE_MB: "0",
      PPM_EDGE_RECYCLE_MB: "1",
      PPM_EDGE_RECYCLE_CHECK_MS: "500",
    });
    tracked.add(sup3.pid);
    let initialEdgePid = null;
    const up3 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== sup3.pid || typeof st.edgePid !== "number") return false;
      if (initialEdgePid === null) initialEdgePid = st.edgePid;
      return await healthOk(port);
    }, 15_000, 40);
    const edgeReplaced = up3
      ? await waitFor(async () => {
          const st = readStatus(side);
          if (!st || typeof st.edgePid !== "number" || st.edgePid === initialEdgePid) return false;
          if (!isAlive(st.edgePid)) return false;
          return await healthOk(port);
        }, 12_000, 50)
      : false;
    const log3 = readLog(side);
    out.edgeSelfRecycle = {
      ready: Boolean(up3),
      edgeReplacedWithNewPid: Boolean(edgeReplaced),
      loggedEdgeReplaced: log3.includes("Edge forwarder replaced:"),
      noCrashDeathLog: !log3.includes("Edge forwarder (PID:") || !log3.includes("died — respawning"),
    };
    await stopSupervisor(side, sup3.pid, tracked);

    // 4. Supervisor self-replace recycle (PPM_SUPERVISOR_RECYCLE_MB=1) keeps edge alive
    resetHome(side);
    const sup4 = spawnSupervisor(side, {
      PPM_RECYCLE_FORCE_PLATFORM: "win32",
      PPM_SUPERVISOR_RECYCLE_MB: "1",
      PPM_SERVER_RECYCLE_MB: "0",
      PPM_EDGE_RECYCLE_MB: "0",
      PPM_RECYCLE_QUIET_MS: "400",
      PPM_RECYCLE_COOLDOWN_MS: "60000",
      PPM_PROCESS_RECYCLE_INTERVAL_MS: "200",
      PPM_SERVER_ACTIVITY_INTERVAL_MS: "150",
    });
    tracked.add(sup4.pid);
    let edgePidBeforeSupRecycle = null;
    const up4 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== sup4.pid || typeof st.edgePid !== "number" || typeof st.pid !== "number") {
        return false;
      }
      if (edgePidBeforeSupRecycle === null) edgePidBeforeSupRecycle = st.edgePid;
      return await healthOk(port);
    }, 15_000, 40);
    const supReplaced = up4
      ? await waitFor(async () => {
          const st = readStatus(side);
          if (!st || typeof st.supervisorPid !== "number" || st.supervisorPid === sup4.pid) return false;
          if (isAlive(sup4.pid)) return false;
          return isAlive(st.supervisorPid) && st.edgePid === edgePidBeforeSupRecycle && (await healthOk(port));
        }, 15_000, 60)
      : false;
    const st4After = readStatus(side);
    if (st4After?.supervisorPid) tracked.add(st4After.supervisorPid);
    const log4 = readLog(side);
    out.supervisorSelfReplaceRecycle = {
      ready: Boolean(up4),
      replacedSupervisorKeptEdge: Boolean(supReplaced),
      loggedSupervisorRecycle: log4.includes("Memory recycle: replacing the supervisor"),
    };
    await stopSupervisor(side, st4After?.supervisorPid || sup4.pid, tracked);

    return out;
  } finally {
    for (const pid of tracked) killIfAlive(pid);
  }
}

console.log("=== Running TS reference supervisor recycle ===");
const tsOut = await exerciseSide("ts");
console.log("TS result:", JSON.stringify(tsOut, null, 2));

console.log("=== Running Rust supervisor recycle ===");
const rsOut = await exerciseSide("rs");
console.log("RS result:", JSON.stringify(rsOut, null, 2));

for (const section of [
  "linuxDefaultOff",
  "serverActivityAndRecycle",
  "edgeSelfRecycle",
  "supervisorSelfReplaceRecycle",
]) {
  check(`TS==RS ${section}`, JSON.stringify(tsOut[section]) === JSON.stringify(rsOut[section]), {
    ts: tsOut[section],
    rs: rsOut[section],
  });
  const obj = rsOut[section] || {};
  for (const [k, v] of Object.entries(obj)) {
    if (typeof v === "boolean") {
      check(`RS ${section}.${k} === true`, v === true, { [k]: v });
    }
  }
}

console.log(`p15-supervisor-recycle: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
