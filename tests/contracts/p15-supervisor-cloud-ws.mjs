// Paired TS==Rust contract for Chunk 3: Supervisor Cloud WebSocket client & remote command dispatch
// (`b22b8718:src/services/cloud-ws.service.ts` + `src/services/supervisor.ts:2142-2355`).
// Uses ONLY a local loopback Bun WebSocket mock server inside bwrap (`--unshare-all`, zero internet).
//
// Covers:
// 1. Initial link detection (`cloud-device.json`), WS connect `/ws/device` (no secret in URL),
//    first-message `auth`, settle delay, `heartbeat` with fresh profile DB `device_name` sync.
// 2. Remote commands (`status`, unknown action rejection, `start` when running, `stop` -> `state_change`
//    running->stopped, `stop` when stopped, `start` -> `state_change` stopped->running, `restart` rotates
//    server PID) with `command_ack` preceding `command_result`.
// 3. Close `4003` reloads rotated `secret_key` from `cloud-device.json` and reconnects cleanly.
// 4. Link monitor detects unlink (closes WS with `1000`) and subsequent re-link (reconnects + auth + heartbeat).
// 5. Close `4010` suppresses backoff reconnect (no reconnect during backoff window).
// 6. Remote `shutdown` command acks, succeeds, sends close `1000`, and cleanly exits supervisor + server.
import { Database } from "bun:sqlite";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8455),
  rs: Number(process.env.PPM_RS_PORT || 8453),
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

function installFakeCloudflared(home) {
  const binDir = join(home, "bin");
  mkdirSync(binDir, { recursive: true });
  const binPath = join(binDir, "cloudflared");
  const script = `#!/bin/sh
trap 'if [ -n "$CHILD_PID" ]; then kill "$CHILD_PID" 2>/dev/null; fi; exit 0' TERM INT
echo '2026-12-03T10:00:01Z INF |  https://cloud-quick-1.trycloudflare.com  |' >&2
sleep 120 &
CHILD_PID=$!
wait "$CHILD_PID"
exit 0
`;
  writeFileSync(binPath, script, { mode: 0o755 });
  chmodSync(binPath, 0o755);
}

function writeCloudDevice(home, { cloudUrl, deviceId, secretKey, name }) {
  writeFileSync(
    join(home, "cloud-device.json"),
    JSON.stringify(
      {
        device_id: deviceId,
        secret_key: secretKey,
        name,
        machine_id: "machine-test-001",
        cloud_url: cloudUrl,
        linked_at: "2026-12-03T10:00:00.000Z",
      },
      null,
      2,
    ),
    { mode: 0o600 },
  );
}

function startMockCloudWsServer() {
  let seq = 0;
  let expectedKey = "secret-key-v1";
  let active = null;
  const connections = [];

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(req, srv) {
      const url = new URL(req.url);
      if (url.pathname === "/ws/device") {
        const id = ++seq;
        const rec = {
          id,
          url: req.url,
          pathname: url.pathname,
          search: url.search,
          messages: [],
          authenticated: false,
          closeCode: null,
          closeReason: "",
          ws: null,
        };
        connections.push(rec);
        if (srv.upgrade(req, { data: rec })) {
          return undefined;
        }
        return new Response("upgrade failed", { status: 400 });
      }
      return new Response("not found", { status: 404 });
    },
    websocket: {
      open(ws) {
        ws.data.ws = ws;
        active = ws.data;
      },
      message(ws, raw) {
        const text = typeof raw === "string" ? raw : Buffer.from(raw).toString("utf8");
        let msg;
        try {
          msg = JSON.parse(text);
        } catch {
          return;
        }
        ws.data.messages.push(msg);
        if (msg.type === "auth") {
          if (msg.secretKey !== expectedKey) {
            ws.close(4003, "invalid key");
          } else {
            ws.data.authenticated = true;
          }
        }
      },
      close(ws, code, reason) {
        ws.data.closeCode = code;
        ws.data.closeReason = reason || "";
        if (active === ws.data) {
          active = null;
        }
      },
    },
  });

  return {
    port: server.port,
    connections,
    getActive() {
      return active;
    },
    setExpectedKey(k) {
      expectedKey = k;
    },
    sendCommand(id, action) {
      if (!active?.ws) throw new Error("no active ws");
      active.ws.send(
        JSON.stringify({
          type: "command",
          id,
          action,
          timestamp: new Date().toISOString(),
        }),
      );
    },
    closeActive(code, reason) {
      if (active?.ws) {
        active.ws.close(code, reason);
      }
    },
    stop() {
      server.stop(true);
    },
  };
}

function spawnSupervisor(side) {
  const port = PORTS[side];
  const env = {
    ...process.env,
    PPM_SUPERVISOR_BACKOFF_BASE_MS: "100",
    PPM_CLOUD_WS_AUTH_DELAY_MS: "120",
    PPM_CLOUD_WS_HEARTBEAT_INTERVAL_MS: "600",
    PPM_CLOUD_WS_BACKOFF_MS: "80,120,200",
    PPM_CLOUD_MONITOR_INTERVAL_MS: "2200",
    NOTIFY_SOCKET: `/scratch/${side}-cws-notify.sock`,
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
  };
  delete env.INVOCATION_ID;
  const cmd = side === "ts"
    ? ["/tools/bun", "/oracle/src/index.ts", "__supervise__", String(port), "127.0.0.1"]
    : ["/tools/ppm-server", "__supervise__", String(port), "127.0.0.1"];
  const proc = Bun.spawn(cmd, { stdin: "ignore", stdout: "ignore", stderr: "ignore", env });
  return { proc, pid: proc.pid };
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

async function exerciseSide(side) {
  const port = PORTS[side];
  const home = HOMES[side];
  rmSync(home, { recursive: true, force: true });
  mkdirSync(home, { recursive: true });

  const mock = startMockCloudWsServer();
  const cloudUrl = `http://127.0.0.1:${mock.port}`;
  installFakeCloudflared(home);
  writeSetting(side, "tunnel", { enabled: true, mode: "quick" });
  writeSetting(side, "share_host", { enabled: false });
  writeSetting(side, "device_name", "Renamed DB Box");
  writeCloudDevice(home, {
    cloudUrl,
    deviceId: "dev-cloud-1",
    secretKey: "secret-key-v1",
    name: "Old Name",
  });

  const trackedPids = new Set();
  const trackCurrent = () => {
    const st = readStatus(side);
    if (st) {
      for (const k of ["supervisorPid", "pid", "edgePid", "tunnelPid"]) {
        if (typeof st[k] === "number" && st[k] > 0) trackedPids.add(st[k]);
      }
    }
  };
  const out = {};
  const sup = spawnSupervisor(side);
  trackedPids.add(sup.pid);
  const supPid = sup.pid;

  try {
    // 1. Initial connect, auth, settle, heartbeat + profile DB device_name sync
    const expectedTunnelUrl = "https://cloud-quick-1.trycloudflare.com";
    const ready1 = await waitFor(async () => {
      const st = readStatus(side);
      const conn = mock.getActive();
      if (!st || st.supervisorPid !== supPid || typeof st.pid !== "number") return false;
      if (st.shareUrl !== expectedTunnelUrl) return false;
      if (!conn || !conn.authenticated) return false;
      const hb = conn.messages.find(
        (m) => m.type === "heartbeat" && m.serverPid === st.pid && m.tunnelUrl === expectedTunnelUrl,
      );
      if (!hb) return false;
      return await healthOk(port);
    }, 15_000, 60);
    trackCurrent();
    const st1 = readStatus(side);
    const conn1 = mock.connections[0];
    const firstMsg = conn1?.messages[0];
    const hb1 = conn1?.messages.find(
      (m) => m.type === "heartbeat" && m.serverPid === st1?.pid && m.tunnelUrl === expectedTunnelUrl,
    );
    const diskDevice = existsSync(join(home, "cloud-device.json"))
      ? JSON.parse(readFileSync(join(home, "cloud-device.json"), "utf8"))
      : null;

    out.initialAuthAndHeartbeat = {
      ready: Boolean(ready1),
      noSecretInUrl: Boolean(conn1 && conn1.pathname === "/ws/device" && conn1.search === ""),
      authFirstFrameValid: Boolean(
        firstMsg &&
          firstMsg.type === "auth" &&
          firstMsg.deviceId === "dev-cloud-1" &&
          firstMsg.secretKey === "secret-key-v1" &&
          firstMsg.version === 1,
      ),
      heartbeatShapeValid: Boolean(
        hb1 &&
          hb1.state === "running" &&
          hb1.serverPid === st1?.pid &&
          hb1.tunnelUrl === expectedTunnelUrl &&
          typeof hb1.appVersion === "string" &&
          hb1.appVersion.length > 0 &&
          typeof hb1.uptime === "number" &&
          hb1.uptime >= 0 &&
          hb1.deviceName === "Renamed DB Box",
      ),
      deviceFileSyncedFromDb: diskDevice?.name === "Renamed DB Box",
    };
    if (!ready1) {
      const logPath = join(home, "ppm.log");
      if (existsSync(logPath)) console.error(`--- ${side} ppm.log ---\n${readFileSync(logPath, "utf8").slice(-2500)}`);
      return out;
    }

    const waitCmd = async (conn, id) => {
      const ok = await waitFor(
        () =>
          conn.messages.some((m) => m.type === "command_ack" && m.id === id) &&
          conn.messages.some((m) => m.type === "command_result" && m.id === id),
        6_000,
        30,
      );
      if (!ok) return { ackIdx: -1, resIdx: -1, res: null };
      const ackIdx = conn.messages.findIndex((m) => m.type === "command_ack" && m.id === id);
      const resIdx = conn.messages.findIndex((m) => m.type === "command_result" && m.id === id);
      return { ackIdx, resIdx, res: conn.messages[resIdx] };
    };

    // 2. Remote commands: status, unknown, start-while-running, stop, stop-while-stopped, start, restart
    mock.sendCommand("cmd-status", "status");
    const rStatus = await waitCmd(conn1, "cmd-status");

    mock.sendCommand("cmd-bad", "bogus_action");
    const rBad = await waitCmd(conn1, "cmd-bad");

    mock.sendCommand("cmd-start-running", "start");
    const rStartRunning = await waitCmd(conn1, "cmd-start-running");

    const pidBeforeStop = st1.pid;
    mock.sendCommand("cmd-stop", "stop");
    const rStop = await waitCmd(conn1, "cmd-stop");
    const stoppedOk = await waitFor(() => {
      const st = readStatus(side);
      const sc = conn1.messages.find(
        (m) => m.type === "state_change" && m.from === "running" && m.to === "stopped" && m.reason === "user_stop",
      );
      return st && st.state === "stopped" && !isAlive(pidBeforeStop) && Boolean(sc);
    }, 10_000, 60);

    mock.sendCommand("cmd-stop-again", "stop");
    const rStopAgain = await waitCmd(conn1, "cmd-stop-again");

    mock.sendCommand("cmd-start", "start");
    const rStart = await waitCmd(conn1, "cmd-start");
    const startedOk = await waitFor(async () => {
      const st = readStatus(side);
      const sc = conn1.messages.find(
        (m) => m.type === "state_change" && m.from === "stopped" && m.to === "running" && m.reason === "user_start",
      );
      if (!st || st.state !== "running" || typeof st.pid !== "number" || st.pid === pidBeforeStop || !sc) {
        return false;
      }
      return await healthOk(port);
    }, 12_000, 60);
    trackCurrent();
    const pidAfterStart = readStatus(side)?.pid;

    mock.sendCommand("cmd-restart", "restart");
    const rRestart = await waitCmd(conn1, "cmd-restart");
    const restartedOk = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.state !== "running" || typeof st.pid !== "number" || st.pid === pidAfterStart) {
        return false;
      }
      return await healthOk(port);
    }, 12_000, 60);
    trackCurrent();

    out.remoteCommands = {
      statusAckBeforeResult: rStatus.ackIdx >= 0 && rStatus.ackIdx < rStatus.resIdx,
      statusOk: Boolean(
        rStatus.res?.success === true &&
          rStatus.res?.data?.state === "running" &&
          rStatus.res?.data?.serverPid === st1.pid &&
          rStatus.res?.data?.tunnelUrl === expectedTunnelUrl &&
          rStatus.res?.data?.stoppedAt === null,
      ),
      unknownRejected:
        rBad.res?.success === false && rBad.res?.error === "Unknown action: bogus_action",
      startWhileRunningRejected:
        rStartRunning.res?.success === false &&
        rStartRunning.res?.error === "Server already in running state",
      stopSucceededAndNotifiedStateChange: rStop.res?.success === true && Boolean(stoppedOk),
      stopWhileStoppedRejected:
        rStopAgain.res?.success === false && rStopAgain.res?.error === "Already stopped",
      startFromStoppedResumedAndNotified:
        rStart.res?.success === true && rStart.res?.data?.state === "running" && Boolean(startedOk),
      restartRotatedServerPid: rRestart.res?.success === true && Boolean(restartedOk),
    };

    // 3. Close 4003 reloads rotated secret_key from cloud-device.json and reconnects cleanly
    mock.setExpectedKey("secret-key-v2");
    writeCloudDevice(home, {
      cloudUrl,
      deviceId: "dev-cloud-1",
      secretKey: "secret-key-v2",
      name: "Renamed DB Box",
    });
    const connsBefore4003 = mock.connections.length;
    mock.closeActive(4003, "key rotated");
    const reconnected4003 = await waitFor(() => {
      const c = mock.getActive();
      return (
        c &&
        mock.connections.length > connsBefore4003 &&
        c.authenticated &&
        c.messages.some((m) => m.type === "auth" && m.secretKey === "secret-key-v2") &&
        c.messages.some((m) => m.type === "heartbeat")
      );
    }, 6_000, 40);

    out.auth4003KeyRotation = {
      reloadedAndReconnected: Boolean(reconnected4003),
    };

    // 4. Link monitor detects unlink (disconnects cleanly) and re-link (reconnects)
    const activeBeforeUnlink = mock.getActive();
    rmSync(join(home, "cloud-device.json"), { force: true });
    const unlinkedOk = await waitFor(
      () => activeBeforeUnlink && activeBeforeUnlink.closeCode === 1000 && mock.getActive() === null,
      6_000,
      50,
    );
    const connsBeforeRelink = mock.connections.length;
    writeCloudDevice(home, {
      cloudUrl,
      deviceId: "dev-cloud-1",
      secretKey: "secret-key-v2",
      name: "Renamed DB Box",
    });
    const relinkedOk = await waitFor(() => {
      const c = mock.getActive();
      return (
        c &&
        mock.connections.length > connsBeforeRelink &&
        c.authenticated &&
        c.messages.some((m) => m.type === "heartbeat")
      );
    }, 6_000, 50);

    out.monitorUnlinkAndRelink = {
      unlinkClosedCleanly1000: Boolean(unlinkedOk),
      relinkReconnected: Boolean(relinkedOk),
    };

    // 5. Close 4010 suppresses backoff reconnect (wait 900ms > 80ms backoff, < 2200ms monitor)
    const connsBefore4010 = mock.connections.length;
    mock.closeActive(4010, "replaced");
    await waitFor(() => mock.getActive() === null, 2_000, 25);
    await Bun.sleep(900);
    const noBackoffReconnectOn4010 = mock.connections.length === connsBefore4010;

    out.close4010Suppression = {
      noBackoffReconnectWithin900ms: noBackoffReconnectOn4010,
    };

    // 6. Wait for monitor to reconnect, then test remote `shutdown` command
    const reconnectedForShutdown = await waitFor(() => {
      const c = mock.getActive();
      return c && c.authenticated && c.messages.some((m) => m.type === "heartbeat");
    }, 6_000, 50);
    const connFinal = mock.getActive();
    let rShutdown = { res: null };
    let cleanExit = false;
    if (reconnectedForShutdown && connFinal) {
      const stBeforeShutdown = readStatus(side);
      mock.sendCommand("cmd-shutdown", "shutdown");
      rShutdown = await waitCmd(connFinal, "cmd-shutdown");
      cleanExit = await waitFor(
        () =>
          !isAlive(supPid) &&
          !isAlive(stBeforeShutdown?.pid) &&
          !isAlive(stBeforeShutdown?.edgePid) &&
          !isAlive(stBeforeShutdown?.tunnelPid),
        8_000,
        50,
      );
    }

    out.remoteShutdown = {
      reconnectedForShutdown: Boolean(reconnectedForShutdown),
      shutdownResultOk: rShutdown.res?.success === true,
      cleanExitOfSupervisorAndChildren: Boolean(cleanExit),
      wsDisconnected: connFinal !== null && connFinal.closeCode !== null && mock.getActive() === null,
    };

    return out;
  } catch (err) {
    console.error(`[${side}] caught error:`, err);
    console.error(
      `[${side}] connections:`,
      JSON.stringify(
        mock.connections.map((c) => ({
          id: c.id,
          auth: c.authenticated,
          closeCode: c.closeCode,
          closeReason: c.closeReason,
          msgTypes: c.messages.map((m) => m.type),
        })),
      ),
    );
    const logPath = join(home, "ppm.log");
    if (existsSync(logPath)) {
      console.error(`--- ${side} ppm.log ---\n${readFileSync(logPath, "utf8").slice(-3000)}`);
    }
    throw err;
  } finally {
    mock.stop();
    trackCurrent();
    for (const pid of trackedPids) killIfAlive(pid);
  }
}

console.log("=== Running TS reference supervisor cloud-ws ===");
const tsOut = await exerciseSide("ts");
console.log("TS result:", JSON.stringify(tsOut, null, 2));

console.log("=== Running Rust supervisor cloud-ws ===");
const rsOut = await exerciseSide("rs");
console.log("RS result:", JSON.stringify(rsOut, null, 2));

for (const section of [
  "initialAuthAndHeartbeat",
  "remoteCommands",
  "auth4003KeyRotation",
  "monitorUnlinkAndRelink",
  "close4010Suppression",
  "remoteShutdown",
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

console.log(`p15-supervisor-cloud-ws: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
