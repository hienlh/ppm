// Paired TS==Rust contract for Family (1): Supervisor core.
// Covers: __supervise__ / __serve__ / __edge__, status.json, ppm.pid, .server-port,
// NOTIFY_SOCKET isolation, retunnel/reshare no-restart cmd dispatch, SIGUSR2 reload +
// .restart-reason + ordered stop note, SIGKILL crash backoff restart, health-check kill
// (SIGSTOP -> 3 misses -> ordered stop note + watchdog reason), max_restarts -> paused
// -> resume, SIGUSR1 self-replace (edge adoption + upgrade start reason), SIGTERM clean
// teardown, and soft_stop + stopped page (503 /api/health, 200 exact HTML) + resume.
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8415),
  rs: Number(process.env.PPM_RS_PORT || 8413),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};

const FAST_ENV = {
  PPM_SUPERVISOR_HEALTH_INTERVAL_MS: "700",
  PPM_SUPERVISOR_HEALTH_TIMEOUT_MS: "400",
  PPM_SUPERVISOR_BACKOFF_BASE_MS: "100",
  PPM_SUPERVISOR_MAX_RESTARTS: "3",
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
  // Inside bwrap PID 1 is bun (which does not reap adopted grandchildren), so a killed
  // detached process sits in state Z until namespace exit. A zombie is already dead.
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    const rp = stat.lastIndexOf(")");
    const st = rp >= 0 ? stat.slice(rp + 1).trim().split(/\s+/)[0] : "";
    if (st === "Z" || st === "X") return false;
  } catch {}
  return true;
}

async function waitFor(fn, timeoutMs = 15_000, stepMs = 100) {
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

function readProcEnv(pid) {
  try {
    const raw = readFileSync(`/proc/${pid}/environ`, "utf8");
    const out = {};
    for (const part of raw.split("\0")) {
      const idx = part.indexOf("=");
      if (idx > 0) out[part.slice(0, idx)] = part.slice(idx + 1);
    }
    return out;
  } catch {
    return null;
  }
}

function readDbJson(side, key) {
  const dbPath = side === "ts" ? join(HOMES.ts, "ppm.db") : join(HOMES.rs, "ppm-rs.db");
  const table = side === "ts" ? "config" : "settings";
  if (!existsSync(dbPath)) return null;
  const db = new Database(dbPath, { readonly: true });
  try {
    const row = db.query(`SELECT value FROM ${table} WHERE key = ?1`).get(key);
    return row ? JSON.parse(row.value) : null;
  } catch {
    return null;
  } finally {
    db.close();
  }
}

function seedTunnelOff(side) {
  mkdirSync(HOMES[side], { recursive: true });
  if (side === "ts") {
    const db = new Database(join(HOMES.ts, "ppm.db"));
    try {
      db.run("CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT DEFAULT (datetime('now')))");
      db.run("INSERT OR REPLACE INTO config (key, value) VALUES ('tunnel', '{\"enabled\":false}')");
    } finally {
      db.close();
    }
  } else {
    const db = new Database(join(HOMES.rs, "ppm-rs.db"));
    try {
      db.run("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
      db.run("INSERT OR REPLACE INTO settings (key, value) VALUES ('tunnel', '{\"enabled\":false}')");
    } finally {
      db.close();
    }
  }
}

async function fetchHealth(port) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}/api/health`, {
      signal: AbortSignal.timeout(1500),
    });
    const text = await res.text();
    let body = null;
    try { body = JSON.parse(text); } catch { body = text; }
    return { status: res.status, contentType: res.headers.get("content-type") || "", body };
  } catch (e) {
    return { status: 0, error: String(e) };
  }
}

async function fetchPath(port, path) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, {
      signal: AbortSignal.timeout(1500),
    });
    return {
      status: res.status,
      contentType: res.headers.get("content-type") || "",
      body: await res.text(),
    };
  } catch (e) {
    return { status: 0, error: String(e) };
  }
}

function spawnSupervisor(side, extraEnv = {}) {
  seedTunnelOff(side);
  const port = PORTS[side];
  const notifySocket = `/scratch/${side}-notify.sock`;
  const env = {
    ...process.env,
    ...FAST_ENV,
    ...extraEnv,
    NOTIFY_SOCKET: notifySocket,
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
  };
  delete env.INVOCATION_ID;
  const cmd = side === "ts"
    ? ["/tools/bun", "/oracle/src/index.ts", "__supervise__", String(port), "127.0.0.1"]
    : ["/tools/ppm-server", "__supervise__", String(port), "127.0.0.1"];
  const proc = Bun.spawn(cmd, {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
    env,
  });
  return { proc, pid: proc.pid, notifySocket };
}

function killIfAlive(pid) {
  if (isAlive(pid)) {
    try { process.kill(pid, "SIGKILL"); } catch {}
  }
}

async function exerciseSide(side) {
  const port = PORTS[side];
  const home = HOMES[side];
  const out = {};
  const trackedPids = new Set();
  const trackCurrent = () => {
    const st = readStatus(side);
    if (st) {
      for (const k of ["supervisorPid", "pid", "edgePid"]) {
        if (typeof st[k] === "number" && st[k] > 0) trackedPids.add(st[k]);
      }
    }
  };

  let sup = spawnSupervisor(side);
  trackedPids.add(sup.pid);
  let supPid = sup.pid;

  try {
    // 1. Initial boot, status.json, ppm.pid, .server-port, edge, NOTIFY_SOCKET isolation
    const ready = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== supPid || typeof st.pid !== "number" || typeof st.serverPort !== "number") return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 150);
    trackCurrent();
    const st1 = readStatus(side);
    const h1 = await fetchHealth(port);
    const directH1 = st1?.serverPort ? await fetchHealth(st1.serverPort) : { status: 0 };
    const pidFile = existsSync(join(home, "ppm.pid")) ? Number(readFileSync(join(home, "ppm.pid"), "utf8").trim()) : null;
    const serverPortFile = existsSync(join(home, ".server-port")) ? Number(readFileSync(join(home, ".server-port"), "utf8").trim()) : null;
    const supEnv = readProcEnv(supPid);
    const srvEnv = st1?.pid ? readProcEnv(st1.pid) : null;
    const edgeEnv = st1?.edgePid ? readProcEnv(st1.edgePid) : null;
    const runLog1 = readDbJson(side, "server_run_log");

    out.boot = {
      ready: Boolean(ready),
      healthOk: h1.status === 200 && h1.body?.ok === true,
      directHealthOk: directH1.status === 200 && directH1.body?.ok === true,
      statusShape: st1 ? {
        supervisorPidMatches: st1.supervisorPid === supPid,
        serverPidDistinct: typeof st1.pid === "number" && st1.pid > 0 && st1.pid !== supPid,
        edgePidDistinct: typeof st1.edgePid === "number" && st1.edgePid > 0 && st1.edgePid !== supPid && st1.edgePid !== st1.pid,
        portMatches: st1.port === port,
        host: st1.host,
        state: st1.state,
        profile: st1.profile,
        minimalMode: st1.minimalMode,
        pausedAt: st1.pausedAt,
        pauseReason: st1.pauseReason,
        lastCrashError: st1.lastCrashError,
        serverPortMatchesFile: typeof st1.serverPort === "number" && st1.serverPort > 0 && st1.serverPort === serverPortFile && st1.serverPort !== port,
        hasRetunnelCap: Array.isArray(st1.capabilities) && st1.capabilities.includes("retunnel"),
        hasReshareCap: Array.isArray(st1.capabilities) && st1.capabilities.includes("reshare"),
        hasServerVersion: typeof st1.serverVersion === "string" && st1.serverVersion.length > 0,
      } : null,
      pidFileMatches: pidFile === supPid,
      notifyIsolation: {
        supHasSocket: supEnv?.NOTIFY_SOCKET === sup.notifySocket,
        srvStripped: srvEnv !== null && srvEnv.NOTIFY_SOCKET === undefined,
        edgeStripped: edgeEnv !== null && edgeEnv.NOTIFY_SOCKET === undefined,
      },
      initialRunKind: runLog1?.runs?.[0]?.startReason ?? null,
    };

    if (!ready) {
      const logPath = join(home, "ppm.log");
      if (existsSync(logPath)) {
        console.error(`--- ${side} ppm.log tail ---\n${readFileSync(logPath, "utf8").slice(-2000)}`);
      }
      return out;
    }

    // 2. retunnel and reshare commands via .supervisor-cmd + SIGUSR2 do NOT restart server
    const pidBeforeReloadCmd = st1.pid;
    writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action: "retunnel" }));
    process.kill(supPid, "SIGUSR2");
    const retunnelClaimed = await waitFor(() => !existsSync(join(home, ".supervisor-cmd")), 5_000, 50);
    await Bun.sleep(400);
    const pidAfterRetunnel = readStatus(side)?.pid;

    writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action: "reshare" }));
    process.kill(supPid, "SIGUSR2");
    const reshareClaimed = await waitFor(() => !existsSync(join(home, ".supervisor-cmd")), 5_000, 50);
    await Bun.sleep(400);
    const pidAfterReshare = readStatus(side)?.pid;

    out.reloadCmds = {
      retunnelClaimed: Boolean(retunnelClaimed),
      retunnelKeptServer: pidAfterRetunnel === pidBeforeReloadCmd && isAlive(pidBeforeReloadCmd),
      reshareClaimed: Boolean(reshareClaimed),
      reshareKeptServer: pidAfterReshare === pidBeforeReloadCmd && isAlive(pidBeforeReloadCmd),
    };

    // 3. SIGUSR2 graceful restart with .restart-reason file
    const prevPid3 = readStatus(side).pid;
    const prevEdge3 = readStatus(side).edgePid;
    writeFileSync(join(home, ".restart-reason"), JSON.stringify({
      kind: "manual",
      detail: "contract reload test",
      requestedBy: "contract-runner",
      at: Date.now(),
    }));
    process.kill(supPid, "SIGUSR2");
    const restarted3 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || !st.pid || st.pid === prevPid3) return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 150);
    trackCurrent();
    const st3 = readStatus(side);
    const news3 = readDbJson(side, "assistant_restart_news");
    const last3 = news3?.restarts?.at(-1) ?? null;
    out.gracefulRestart = {
      restarted: Boolean(restarted3),
      supUnchanged: st3?.supervisorPid === supPid,
      edgeUnchanged: st3?.edgePid === prevEdge3,
      reasonFileConsumed: !existsSync(join(home, ".restart-reason")),
      newsKind: last3?.kind ?? null,
      newsDetail: last3?.detail ?? null,
      newsRequestedBy: last3?.requestedBy ?? null,
      newsCleanStop: last3?.cleanStop ?? null,
    };

    // 4. Crash (SIGKILL server) -> backoff respawn, crash start reason, cleanStop=false
    const crashedPid = readStatus(side).pid;
    process.kill(crashedPid, "SIGKILL");
    const restarted4 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || !st.pid || st.pid === crashedPid) return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 150);
    trackCurrent();
    const st4 = readStatus(side);
    const news4 = readDbJson(side, "assistant_restart_news");
    const last4 = news4?.restarts?.at(-1) ?? null;
    out.crashRestart = {
      restarted: Boolean(restarted4),
      state: st4?.state ?? null,
      newsKind: last4?.kind ?? null,
      newsDetailMatches: typeof last4?.detail === "string" && /^exit (null|\d+), signal (SIGKILL|none), after \d+s$/.test(last4.detail),
      newsDetailSignal: typeof last4?.detail === "string" ? last4.detail.replace(/after \d+s$/, "after Ns") : null,
      newsCleanStop: last4?.cleanStop ?? null,
      noStopOrderedBy: last4?.stopOrderedBy === undefined,
    };

    // 5. Health-check failure (SIGSTOP hung server -> 3 probes -> kill + ordered stop note + watchdog reason)
    const hungPid = readStatus(side).pid;
    process.kill(hungPid, "SIGSTOP");
    const restarted5 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || !st.pid || st.pid === hungPid) return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 18_000, 150);
    trackCurrent();
    const hungDead = await waitFor(() => !isAlive(hungPid), 5_000, 100);
    const news5 = readDbJson(side, "assistant_restart_news");
    const last5 = news5?.restarts?.at(-1) ?? null;
    out.healthCheckKill = {
      restarted: Boolean(restarted5),
      hungDead: Boolean(hungDead),
      newsKind: last5?.kind ?? null,
      newsDetailPrefix: typeof last5?.detail === "string" && last5.detail.startsWith("the server stopped answering health checks"),
      newsCleanStop: last5?.cleanStop ?? null,
      newsStopOrderedBy: last5?.stopOrderedBy ?? null,
      noteConsumed: !existsSync(join(home, `.server-stop.${hungPid}.json`)),
    };

    // 6. Rapid crashes past MAX_RESTARTS=3 -> paused -> resume
    let paused6 = false;
    for (let attempt = 0; attempt < 6; attempt++) {
      const st = readStatus(side);
      if (st?.state === "paused") {
        paused6 = true;
        break;
      }
      const targetPid = st?.pid;
      if (typeof targetPid === "number" && targetPid > 0 && isAlive(targetPid)) {
        process.kill(targetPid, "SIGKILL");
        await waitFor(() => {
          const cur = readStatus(side);
          return cur?.state === "paused" || (typeof cur?.pid === "number" && cur.pid !== targetPid && isAlive(cur.pid));
        }, 10_000, 100);
      } else {
        await Bun.sleep(150);
      }
      if (readStatus(side)?.state === "paused") {
        paused6 = true;
        break;
      }
    }
    const st6Paused = readStatus(side);

    writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action: "resume" }));
    process.kill(supPid, "SIGUSR2");
    const resumed6 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.state !== "running" || typeof st.pid !== "number") return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 150);
    trackCurrent();
    const st6Resumed = readStatus(side);
    const news6 = readDbJson(side, "assistant_restart_news");
    const last6 = news6?.restarts?.at(-1) ?? null;
    out.maxRestartsPause = {
      paused: Boolean(paused6),
      pausedState: st6Paused?.state ?? null,
      pausedPidIsNull: st6Paused?.pid === null,
      pauseReason: st6Paused?.pauseReason ?? null,
      pausedAtIsIso: typeof st6Paused?.pausedAt === "string" && !Number.isNaN(Date.parse(st6Paused.pausedAt)),
      hasLastCrashError: typeof st6Paused?.lastCrashError === "string" && st6Paused.lastCrashError.startsWith("exit "),
      resumed: Boolean(resumed6),
      pausedAtCleared: st6Resumed?.pausedAt === null,
      pauseReasonCleared: st6Resumed?.pauseReason === null,
      resumeKind: last6?.kind ?? null,
      resumeDetailPrefix: typeof last6?.detail === "string" && last6.detail.startsWith("resumed after repeated crashes (last: "),
    };

    // 7. Self-replace via SIGUSR1 -> new supervisor takes over, keeps edge + NOTIFY_SOCKET, server gets kind=upgrade
    const oldSupPid = supPid;
    const oldEdgePid = readStatus(side).edgePid;
    process.kill(oldSupPid, "SIGUSR1");
    const replaced7 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || typeof st.supervisorPid !== "number" || st.supervisorPid === oldSupPid) return false;
      if (isAlive(oldSupPid)) return false;
      if (typeof st.pid !== "number") return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 20_000, 150);
    trackCurrent();
    const st7 = readStatus(side);
    if (typeof st7?.supervisorPid === "number") supPid = st7.supervisorPid;
    const newSupEnv = readProcEnv(supPid);
    const newSrvEnv = st7?.pid ? readProcEnv(st7.pid) : null;
    const news7 = readDbJson(side, "assistant_restart_news");
    const last7 = news7?.restarts?.at(-1) ?? null;
    const pidFile7 = existsSync(join(home, "ppm.pid")) ? Number(readFileSync(join(home, "ppm.pid"), "utf8").trim()) : null;
    out.selfReplace = {
      replaced: Boolean(replaced7),
      oldSupExited: !isAlive(oldSupPid),
      newSupAlive: isAlive(supPid) && supPid !== oldSupPid,
      edgeAdopted: st7?.edgePid === oldEdgePid && isAlive(oldEdgePid),
      pidFileUpdated: pidFile7 === supPid,
      newSupKeptNotifySocket: newSupEnv?.NOTIFY_SOCKET === sup.notifySocket,
      newSrvStrippedNotifySocket: newSrvEnv !== null && newSrvEnv.NOTIFY_SOCKET === undefined,
      newsKind: last7?.kind ?? null,
      newsCleanStop: last7?.cleanStop ?? null,
    };

    // 8. soft_stop behavior (with tunnel.enabled = false):
    // In TS b22b8718, supervisor.ts:3002 waits only when state==="upgrading", so when no tunnel
    // loop runs (tunnel.enabled=false or adopted tunnel), soft_stop resolves Promise.all([spawnServer])
    // and TS exits 1 ("Supervisor exiting unexpectedly ... state=stopped") — a real TS bug documented
    // in docs/deviations.md. Rust keeps the supervisor alive in stopped state, serves the stopped page
    // through the edge, and resumes cleanly on resume.
    const beforeStopPid = readStatus(side).pid;
    const edgeBeforeStop = readStatus(side).edgePid;
    writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action: "soft_stop", requestedBy: "contract-test" }));
    process.kill(supPid, "SIGUSR2");
    if (side === "ts") {
      const exited = await waitFor(() => !isAlive(supPid), 10_000, 100);
      const logTail = existsSync(join(home, "ppm.log")) ? readFileSync(join(home, "ppm.log"), "utf8") : "";
      out.softStopDeviation = {
        tsExitedOnStoppedWithoutTunnel: Boolean(exited),
        tsLoggedUnexpectedExit: logTail.includes("Supervisor exiting unexpectedly (exit 1, state=stopped"),
      };
      // Clean up orphaned edge left by TS's unexpected exit 1
      killIfAlive(edgeBeforeStop);
      // Also capture TS's exact stopped-page HTTP contract via TS's own supervisor-stopped-page.ts
      const { startStoppedPage, stopStoppedPage } = await import("/oracle/src/services/supervisor-stopped-page.ts");
      startStoppedPage(0, "127.0.0.1");
      const spPort = Number(readFileSync(join(home, ".server-port"), "utf8").trim());
      const spHealth = await fetchHealth(spPort);
      const spRoot = await fetchPath(spPort, "/");
      const spNested = await fetchPath(spPort, "/project/demo");
      stopStoppedPage();
      out.stoppedPage = {
        portPublished: Number.isInteger(spPort) && spPort > 0,
        healthStatus: spHealth.status,
        healthContentType: spHealth.contentType.split(";")[0].trim(),
        healthBody: spHealth.body,
        rootStatus: spRoot.status,
        rootContentType: spRoot.contentType.split(";")[0].trim(),
        rootBody: spRoot.body,
        nestedStatus: spNested.status,
        nestedBodySameAsRoot: spNested.body === spRoot.body,
      };
    } else {
      const stopped8 = await waitFor(async () => {
        const st = readStatus(side);
        if (!st || st.state !== "stopped" || st.pid !== null) return false;
        const h = await fetchHealth(port);
        return h.status === 503;
      }, 15_000, 150);
      const st8Stopped = readStatus(side);
      const spPort = existsSync(join(home, ".server-port")) ? Number(readFileSync(join(home, ".server-port"), "utf8").trim()) : 0;
      const spHealth = await fetchHealth(port);
      const spRoot = await fetchPath(port, "/");
      const spNested = await fetchPath(port, "/project/demo");
      out.stoppedPage = {
        portPublished: Number.isInteger(spPort) && spPort > 0,
        healthStatus: spHealth.status,
        healthContentType: spHealth.contentType.split(";")[0].trim(),
        healthBody: spHealth.body,
        rootStatus: spRoot.status,
        rootContentType: spRoot.contentType.split(";")[0].trim(),
        rootBody: spRoot.body,
        nestedStatus: spNested.status,
        nestedBodySameAsRoot: spNested.body === spRoot.body,
      };

      // Resume from soft_stop on Rust
      writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action: "resume", requestedBy: "contract-test" }));
      process.kill(supPid, "SIGUSR2");
      const resumed8 = await waitFor(async () => {
        const st = readStatus(side);
        if (!st || st.state !== "running" || typeof st.pid !== "number" || st.pid === beforeStopPid) return false;
        const h = await fetchHealth(port);
        return h.status === 200 && h.body?.ok === true;
      }, 15_000, 150);
      trackCurrent();
      const st8Resumed = readStatus(side);
      const news8 = readDbJson(side, "assistant_restart_news");
      const last8 = news8?.restarts?.at(-1) ?? null;
      out.softStopLiveRs = {
        stopped: Boolean(stopped8),
        supStayedAlive: isAlive(supPid),
        prevServerDead: !isAlive(beforeStopPid),
        edgeKept: st8Stopped?.edgePid === edgeBeforeStop,
        stoppedAtIsIso: typeof st8Stopped?.stoppedAt === "string" && !Number.isNaN(Date.parse(st8Stopped.stoppedAt)),
        resumed: Boolean(resumed8),
        stoppedAtCleared: st8Resumed?.stoppedAt === null,
        resumeKind: last8?.kind ?? null,
        resumeDetail: last8?.detail ?? null,
        resumeCleanStop: last8?.cleanStop ?? null,
      };

      // 9. SIGTERM clean teardown on Rust
      const finalSupPid = st8Resumed.supervisorPid;
      const finalSrvPid = st8Resumed.pid;
      const finalEdgePid = st8Resumed.edgePid;
      process.kill(finalSupPid, "SIGTERM");
      const allDead = await waitFor(() => !isAlive(finalSupPid) && !isAlive(finalSrvPid) && !isAlive(finalEdgePid), 10_000, 100);
      const portClosed = (await fetchHealth(port)).status === 0;
      out.sigtermTeardown = {
        allDead: Boolean(allDead),
        supDead: !isAlive(finalSupPid),
        srvDead: !isAlive(finalSrvPid),
        edgeDead: !isAlive(finalEdgePid),
        portClosed,
      };
    }

    // For TS, run a fresh short-lived supervisor to verify SIGTERM clean teardown identically.
    if (side === "ts") {
      const sup2 = spawnSupervisor("ts");
      trackedPids.add(sup2.pid);
      const ready2 = await waitFor(async () => {
        const st = readStatus("ts");
        if (!st || st.supervisorPid !== sup2.pid || typeof st.pid !== "number") return false;
        const h = await fetchHealth(port);
        return h.status === 200 && h.body?.ok === true;
      }, 15_000, 150);
      trackCurrent();
      const st9 = readStatus("ts");
      const finalSupPid = st9?.supervisorPid ?? sup2.pid;
      const finalSrvPid = st9?.pid ?? 0;
      const finalEdgePid = st9?.edgePid ?? 0;
      process.kill(finalSupPid, "SIGTERM");
      const allDead = ready2 && await waitFor(() => !isAlive(finalSupPid) && !isAlive(finalSrvPid) && !isAlive(finalEdgePid), 10_000, 100);
      const portClosed = (await fetchHealth(port)).status === 0;
      out.sigtermTeardown = {
        allDead: Boolean(allDead),
        supDead: !isAlive(finalSupPid),
        srvDead: !isAlive(finalSrvPid),
        edgeDead: !isAlive(finalEdgePid),
        portClosed,
      };
    }
  } finally {
    trackCurrent();
    for (const p of trackedPids) killIfAlive(p);
    try { rmSync(join(home, ".supervisor-cmd"), { force: true }); } catch {}
  }

  return out;
}

const tsRes = await exerciseSide("ts");
const rsRes = await exerciseSide("rs");

const expectedBoot = {
  ready: true,
  healthOk: true,
  directHealthOk: true,
  statusShape: {
    supervisorPidMatches: true,
    serverPidDistinct: true,
    edgePidDistinct: true,
    portMatches: true,
    host: "127.0.0.1",
    state: "running",
    profile: null,
    minimalMode: false,
    pausedAt: null,
    pauseReason: null,
    lastCrashError: null,
    serverPortMatchesFile: true,
    hasRetunnelCap: true,
    hasReshareCap: true,
    hasServerVersion: true,
  },
  pidFileMatches: true,
  notifyIsolation: {
    supHasSocket: true,
    srvStripped: true,
    edgeStripped: true,
  },
};

check("boot: TS matches expected contract", JSON.stringify({ ...tsRes.boot, initialRunKind: undefined }) === JSON.stringify({ ...expectedBoot, initialRunKind: undefined }), tsRes.boot);
check("boot: TS == Rust parity (incl. initialRunKind)", JSON.stringify(tsRes.boot) === JSON.stringify(rsRes.boot), { ts: tsRes.boot, rs: rsRes.boot });

const pairedScenarios = [
  ["reloadCmds", { retunnelClaimed: true, retunnelKeptServer: true, reshareClaimed: true, reshareKeptServer: true }],
  ["gracefulRestart", {
    restarted: true, supUnchanged: true, edgeUnchanged: true, reasonFileConsumed: true,
    newsKind: "manual", newsDetail: "contract reload test", newsRequestedBy: "contract-runner", newsCleanStop: true,
  }],
  ["crashRestart", {
    restarted: true, state: "running", newsKind: "crash", newsDetailMatches: true,
    newsCleanStop: false, noStopOrderedBy: true,
  }],
  ["healthCheckKill", {
    restarted: true, hungDead: true, newsKind: "watchdog", newsDetailPrefix: true,
    newsCleanStop: true, newsStopOrderedBy: "the health check found it not answering", noteConsumed: true,
  }],
  ["maxRestartsPause", {
    paused: true, pausedState: "paused", pausedPidIsNull: true, pauseReason: "max_restarts",
    pausedAtIsIso: true, hasLastCrashError: true,
    resumed: true, pausedAtCleared: true, pauseReasonCleared: true,
    resumeKind: "manual", resumeDetailPrefix: true,
  }],
  ["selfReplace", {
    replaced: true, oldSupExited: true, newSupAlive: true, edgeAdopted: true,
    pidFileUpdated: true, newSupKeptNotifySocket: true, newSrvStrippedNotifySocket: true,
    newsKind: "upgrade", newsCleanStop: true,
  }],
  ["sigtermTeardown", {
    allDead: true, supDead: true, srvDead: true, edgeDead: true, portClosed: true,
  }],
];

for (const [name, expected] of pairedScenarios) {
  const tv = tsRes[name];
  const rv = rsRes[name];
  const tsOk = tv !== undefined && Object.entries(expected).every(([k, v]) => JSON.stringify(tv[k]) === JSON.stringify(v));
  check(`${name}: TS matches expected contract`, tsOk, { expected, ts: tv });
  check(`${name}: TS == Rust parity`, tv !== undefined && rv !== undefined && JSON.stringify(tv) === JSON.stringify(rv), { ts: tv, rs: rv });
}

// Stopped-page exact HTTP & HTML parity (TS stopped page vs Rust live soft_stop through edge)
check(
  "stoppedPage: TS matches expected HTTP/HTML contract",
  tsRes.stoppedPage?.portPublished === true
    && tsRes.stoppedPage?.healthStatus === 503
    && tsRes.stoppedPage?.healthContentType === "application/json"
    && JSON.stringify(tsRes.stoppedPage?.healthBody) === JSON.stringify({ status: "stopped" })
    && tsRes.stoppedPage?.rootStatus === 200
    && tsRes.stoppedPage?.rootContentType === "text/html"
    && tsRes.stoppedPage?.rootBody?.includes("PPM Server Stopped")
    && tsRes.stoppedPage?.nestedStatus === 200
    && tsRes.stoppedPage?.nestedBodySameAsRoot === true,
  tsRes.stoppedPage,
);
check(
  "stoppedPage: TS == Rust byte-for-byte parity",
  tsRes.stoppedPage !== undefined && rsRes.stoppedPage !== undefined
    && JSON.stringify(tsRes.stoppedPage) === JSON.stringify(rsRes.stoppedPage),
  { ts: tsRes.stoppedPage, rs: rsRes.stoppedPage },
);

// Documented deviation: TS exits 1 on soft_stop when no tunnel loop runs; Rust stays alive and resumes cleanly
check(
  "softStop (deviation): TS b22b8718 exhibits documented exit-1 without tunnel loop",
  tsRes.softStopDeviation?.tsExitedOnStoppedWithoutTunnel === true
    && tsRes.softStopDeviation?.tsLoggedUnexpectedExit === true,
  tsRes.softStopDeviation,
);
check(
  "softStop (deviation): Rust stays alive in stopped state, serves stopped page via edge, and resumes cleanly",
  JSON.stringify(rsRes.softStopLiveRs) === JSON.stringify({
    stopped: true,
    supStayedAlive: true,
    prevServerDead: true,
    edgeKept: true,
    stoppedAtIsIso: true,
    resumed: true,
    stoppedAtCleared: true,
    resumeKind: "manual",
    resumeDetail: "resumed after ppm stop",
    resumeCleanStop: true,
  }),
  rsRes.softStopLiveRs,
);

console.log(`p15-supervisor-core: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
