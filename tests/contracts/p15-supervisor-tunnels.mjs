// Paired TS==Rust contract for supervisor-managed Cloudflare tunnels (Chunk 1).
// Uses ONLY fake `<home>/bin/cloudflared` scripts and local loopback mock servers inside bwrap
// (`--unshare-all`, zero external network access).
//
// Covers:
// 1. Fresh DB default (`tunnel` row absent -> enabled=true -> quick tunnel spawns, NOTIFY_SOCKET stripped).
// 2. `retunnel` live toggle OFF (`tunnel.enabled = false` -> tears down tunnel, clears status, keeps server).
// 3. `retunnel` live switch to NAMED mode (`named-tunnel.token` mode 0600, token never in argv,
//    `Registered tunnel connection` readiness, pinned `https://<hostname>` URL).
// 4. Named -> quick downgrade + exact warning + automatic named retry recovery + probe clears warning.
// 5. Named health probe state machine (`publicHostnameIsOurs` wildcard mismatch -> early warn ->
//    restart-once with pinned URL -> warn-and-stop with no further restarts -> recovery clears warning).
// 6. `retunnel` switch back to quick clears named warning.
// 7. Quick zombie probe regeneration (HTTP 502 -> new tunnelPid + new shareUrl).
// 8. `SIGUSR1` self-replace tunnel adoption (preserves tunnelPid/shareUrl, reaps orphan connector,
//    spares `tunnel token` management process) + clean `SIGTERM` teardown.
// 9. Refusal to adopt a non-cloudflared decoy PID (leaves decoy alive, spawns fresh tunnel).
// 10. Contradictory DB profiles (`default` vs `dev` `ppm.dev.db`): startup, `retunnel`, and
//     crash-retry all follow the selected profile DB (zero fake cloudflared starts for disabled dev).
import { Database } from "bun:sqlite";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8415),
  rs: Number(process.env.PPM_RS_PORT || 8413),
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

async function waitFor(fn, timeoutMs = 15_000, stepMs = 80) {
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

function readProcCmdline(pid) {
  try {
    return readFileSync(`/proc/${pid}/cmdline`, "utf8").split("\0").filter(Boolean);
  } catch {
    return null;
  }
}

function writeTunnelConfig(side, value, profile = null) {
  mkdirSync(HOMES[side], { recursive: true });
  const jsonStr = JSON.stringify(value);
  if (side === "ts") {
    const dbName = profile ? `ppm.${profile}.db` : "ppm.db";
    const db = new Database(join(HOMES.ts, dbName));
    try {
      db.run(
        "CREATE TABLE IF NOT EXISTS config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT DEFAULT (datetime('now')))",
      );
      db.run("INSERT OR REPLACE INTO config (key, value) VALUES ('tunnel', ?1)", [jsonStr]);
    } finally {
      db.close();
    }
  } else {
    const dbName = profile ? `ppm.${profile}.db` : "ppm-rs.db";
    const db = new Database(join(HOMES.rs, dbName));
    try {
      db.run("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
      db.run("INSERT OR REPLACE INTO settings (key, value) VALUES ('tunnel', ?1)", [jsonStr]);
    } finally {
      db.close();
    }
  }
}

function countFakeCfInvocations(home) {
  const p = join(home, "fake-cf-invocations.log");
  if (!existsSync(p)) return 0;
  return readFileSync(p, "utf8")
    .split("\n")
    .filter((l) => l.trim().length > 0).length;
}

async function fetchHealth(port) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}/api/health`, {
      signal: AbortSignal.timeout(1500),
    });
    const text = await res.text();
    let body = null;
    try { body = JSON.parse(text); } catch { body = text; }
    return { status: res.status, body };
  } catch (e) {
    return { status: 0, error: String(e) };
  }
}

function installFakeCloudflared(home) {
  const binDir = join(home, "bin");
  mkdirSync(binDir, { recursive: true });
  const binPath = join(binDir, "cloudflared");
  // Uses `sleep 120 & wait` (never `exec sleep`) so /proc/<pid>/comm stays `cloudflared`.
  const script = `#!/bin/sh
HOME_DIR="${home}"
SEQ_FILE="$HOME_DIR/fake-cf-seq"
INV_FILE="$HOME_DIR/fake-cf-invocations.log"
FAIL_NAMED="$HOME_DIR/fake-cf-fail-named-once"

trap 'if [ -n "$CHILD_PID" ]; then kill "$CHILD_PID" 2>/dev/null; fi; exit 0' TERM INT

ARGS="$*"
printf '%s|%s\\n' "$$" "$ARGS" >> "$INV_FILE"

case " $ARGS " in
  *" tunnel token "*)
    sleep 120 &
    CHILD_PID=$!
    wait "$CHILD_PID"
    exit 0
    ;;
  *" tunnel run "*)
    if [ -f "$FAIL_NAMED" ]; then
      rm -f "$FAIL_NAMED"
      echo '2026-12-03T10:00:00Z ERR failed to dial error=edge_unavailable' >&2
      exit 1
    fi
    echo '2026-12-03T10:00:01Z INF Registered tunnel connection connIndex=0' >&2
    sleep 120 &
    CHILD_PID=$!
    wait "$CHILD_PID"
    exit 0
    ;;
  *)
    SEQ=1
    if [ -f "$SEQ_FILE" ]; then
      SEQ=$(cat "$SEQ_FILE" 2>/dev/null || echo 0)
      SEQ=$((SEQ + 1))
    fi
    echo "$SEQ" > "$SEQ_FILE"
    echo '2026-12-03T10:00:01Z INF contacting https://api.trycloudflare.com' >&2
    echo "2026-12-03T10:00:01Z INF |  https://quick-\${SEQ}.trycloudflare.com  |" >&2
    sleep 120 &
    CHILD_PID=$!
    wait "$CHILD_PID"
    exit 0
    ;;
esac
`;
  writeFileSync(binPath, script, { mode: 0o755 });
  chmodSync(binPath, 0o755);
  return binPath;
}

function startMockHttpServer(targetPort) {
  let probeMode = "proxy"; // "proxy" | "wrong-id" | "down-502"
  let cfProbeStatus = 200;

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/cf-probe") {
        return new Response("ok", { status: cfProbeStatus });
      }
      if (url.pathname === "/api/health") {
        if (probeMode === "down-502") {
          return new Response("bad gateway", { status: 502 });
        }
        if (probeMode === "wrong-id") {
          return Response.json({ ok: true, data: { status: "running", instanceId: "wrong-wildcard-host" } });
        }
        // Proxy real server /api/health so instanceId matches.
        try {
          const upstream = await fetch(`http://127.0.0.1:${targetPort}/api/health`, {
            signal: AbortSignal.timeout(1500),
          });
          const body = await upstream.text();
          return new Response(body, {
            status: upstream.status,
            headers: { "content-type": "application/json" },
          });
        } catch {
          return new Response("upstream down", { status: 502 });
        }
      }
      return new Response("not found", { status: 404 });
    },
  });

  return {
    port: server.port,
    setProbeMode(m) { probeMode = m; },
    setCfProbeStatus(s) { cfProbeStatus = s; },
    stop() { server.stop(true); },
  };
}

function spawnSupervisor(side, mockPort, extraEnv = {}, extraArgs = []) {
  const port = PORTS[side];
  const notifySocket = `/scratch/${side}-tunnels-notify.sock`;
  const env = {
    ...process.env,
    PPM_SUPERVISOR_BACKOFF_BASE_MS: "100",
    PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS: "4000",
    PPM_SUPERVISOR_TUNNEL_PROBE_INTERVAL_MS: "300",
    PPM_SUPERVISOR_TUNNEL_ZOMBIE_THRESHOLD: "4",
    PPM_SUPERVISOR_NETWORK_WAIT_MS: "500",
    PPM_SUPERVISOR_NAMED_RETRY_DELAYS_MS: "800,1600,3200",
    PPM_SUPERVISOR_CF_PROBE_URL: `http://127.0.0.1:${mockPort}/cf-probe`,
    PPM_SUPERVISOR_TUNNEL_PROBE_BASE_URL: `http://127.0.0.1:${mockPort}`,
    NOTIFY_SOCKET: notifySocket,
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extraEnv,
  };
  delete env.INVOCATION_ID;
  const cmd = side === "ts"
    ? ["/tools/bun", "/oracle/src/index.ts", "__supervise__", String(port), "127.0.0.1", ...extraArgs]
    : ["/tools/ppm-server", "__supervise__", String(port), "127.0.0.1", ...extraArgs];
  const proc = Bun.spawn(cmd, {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
    env,
  });
  return { proc, pid: proc.pid, notifySocket };
}

async function sendRetunnel(side, supPid) {
  const home = HOMES[side];
  writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action: "retunnel" }));
  process.kill(supPid, "SIGUSR2");
  return await waitFor(() => !existsSync(join(home, ".supervisor-cmd")), 5_000, 40);
}

async function exerciseSide(side) {
  const port = PORTS[side];
  const home = HOMES[side];
  rmSync(home, { recursive: true, force: true });
  mkdirSync(home, { recursive: true });
  const fakeBin = installFakeCloudflared(home);
  const mock = startMockHttpServer(port);
  const out = {};
  const trackedPids = new Set();

  const trackCurrent = () => {
    const st = readStatus(side);
    if (st) {
      for (const k of ["supervisorPid", "pid", "edgePid", "tunnelPid"]) {
        if (typeof st[k] === "number" && st[k] > 0) trackedPids.add(st[k]);
      }
    }
  };

  let sup = spawnSupervisor(side, mock.port);
  trackedPids.add(sup.pid);
  let supPid = sup.pid;

  try {
    // 1. Fresh DB default (no DB file at all): tunnel enabled by default -> quick tunnel starts
    const ready1 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== supPid || typeof st.pid !== "number") return false;
      if (typeof st.tunnelPid !== "number" || typeof st.shareUrl !== "string") return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 100);
    trackCurrent();
    const st1 = readStatus(side);
    const cfEnv1 = st1?.tunnelPid ? readProcEnv(st1.tunnelPid) : null;
    const cfCmd1 = st1?.tunnelPid ? readProcCmdline(st1.tunnelPid) : null;
    out.freshDefault = {
      ready: Boolean(ready1),
      tunnelMode: st1?.tunnelMode ?? null,
      tunnelPortMatches: st1?.tunnelPort === port,
      shareUrlIsQuick: typeof st1?.shareUrl === "string" && /^https:\/\/quick-\d+\.trycloudflare\.com$/.test(st1.shareUrl),
      tunnelPidAlive: isAlive(st1?.tunnelPid),
      tunnelWarning: st1?.tunnelWarning ?? null,
      notifySocketStripped: cfEnv1 !== null && cfEnv1.NOTIFY_SOCKET === undefined,
      quickArgsHaveConfigAndUrl: Array.isArray(cfCmd1) &&
        cfCmd1.includes("--config") &&
        cfCmd1.includes("tunnel") &&
        cfCmd1.includes("--url") &&
        cfCmd1.includes(`http://127.0.0.1:${port}`),
    };
    if (!ready1) {
      const logPath = join(home, "ppm.log");
      if (existsSync(logPath)) {
        console.error(`--- ${side} ppm.log tail ---\n${readFileSync(logPath, "utf8").slice(-2500)}`);
      }
      return out;
    }

    // 2. retunnel live toggle OFF: kills tunnel, clears status, keeps server alive
    const srvPidBefore = st1.pid;
    const oldQuickPid = st1.tunnelPid;
    writeTunnelConfig(side, { enabled: false });
    const retunnelOffClaimed = await sendRetunnel(side, supPid);
    const disabledOk = await waitFor(() => {
      const st = readStatus(side);
      return st && st.shareUrl === null && st.tunnelPid === null && st.tunnelPort === null && !isAlive(oldQuickPid);
    }, 8_000, 80);
    const st2 = readStatus(side);
    out.retunnelDisable = {
      claimed: Boolean(retunnelOffClaimed),
      clearedAndKilled: Boolean(disabledOk),
      serverKeptSamePid: st2?.pid === srvPidBefore && isAlive(srvPidBefore),
    };

    // 3. retunnel live switch to NAMED mode
    const namedToken = "secret-named-run-token-paired-42";
    const namedHost = "ppm.example.test";
    writeTunnelConfig(side, {
      enabled: true,
      mode: "named",
      namedTunnelToken: namedToken,
      namedTunnelHostname: namedHost,
      zoneID: "a".repeat(32),
      accountID: "b".repeat(32),
    });
    const retunnelNamedClaimed = await sendRetunnel(side, supPid);
    const namedReady = await waitFor(() => {
      const st = readStatus(side);
      return st && st.tunnelMode === "named" && st.shareUrl === `https://${namedHost}` && isAlive(st.tunnelPid);
    }, 10_000, 80);
    trackCurrent();
    const st3 = readStatus(side);
    const tokenFile = join(home, "named-tunnel.token");
    const tokenMode = existsSync(tokenFile) ? (statSync(tokenFile).mode & 0o777) : null;
    const tokenContent = existsSync(tokenFile) ? readFileSync(tokenFile, "utf8") : null;
    const cfCmd3 = st3?.tunnelPid ? readProcCmdline(st3.tunnelPid) : null;
    out.retunnelNamed = {
      claimed: Boolean(retunnelNamedClaimed),
      ready: Boolean(namedReady),
      shareUrl: st3?.shareUrl ?? null,
      tunnelMode: st3?.tunnelMode ?? null,
      tunnelPortMatches: st3?.tunnelPort === port,
      tokenFileMode0600: tokenMode === 0o600,
      tokenFileMatches: tokenContent === namedToken,
      tokenAbsentFromArgv: Array.isArray(cfCmd3) && !cfCmd3.some((a) => a.includes(namedToken)),
      argvUsesTokenFile: Array.isArray(cfCmd3) &&
        cfCmd3.includes("run") &&
        cfCmd3.includes("--token-file") &&
        cfCmd3.includes(tokenFile),
      serverKeptSamePid: st3?.pid === srvPidBefore && isAlive(srvPidBefore),
    };

    // 4. Named fails once -> downgrades to quick with exact warning -> automatic named retry recovers
    writeFileSync(join(home, "fake-cf-fail-named-once"), "1");
    await sendRetunnel(side, supPid);
    const sawDowngrade = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.tunnelMode === "quick" &&
        typeof st.shareUrl === "string" &&
        /^https:\/\/quick-\d+\.trycloudflare\.com$/.test(st.shareUrl) &&
        st.tunnelWarning === "Named tunnel failed to start — using a temporary quick URL"
      );
    }, 8_000, 40);
    const st4Down = readStatus(side);
    // Automatic named retry ladder fires (~800ms) -> recovers named mode -> next healthy probe clears warning
    const sawRecovered = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.tunnelMode === "named" &&
        st.shareUrl === `https://${namedHost}` &&
        isAlive(st.tunnelPid) &&
        st.tunnelWarning === null
      );
    }, 10_000, 60);
    trackCurrent();
    out.namedDowngradeAndRetry = {
      sawDowngrade: Boolean(sawDowngrade),
      downgradeWarning: st4Down?.tunnelWarning ?? null,
      recoveredToNamedAndClearedWarning: Boolean(sawRecovered),
    };

    // 5. Named health probe: wrong instanceId -> early warn -> restart-once -> warn-and-stop -> recovery
    const namedPidBeforeProbe = readStatus(side)?.tunnelPid;
    mock.setProbeMode("wrong-id");
    const sawEarlyWarn = await waitFor(() => {
      return readStatus(side)?.tunnelWarning === "checking the connection to your domain…";
    }, 8_000, 50);
    const sawRestartOnce = await waitFor(() => {
      const st = readStatus(side);
      return st && typeof st.tunnelPid === "number" && st.tunnelPid !== namedPidBeforeProbe && isAlive(st.tunnelPid);
    }, 10_000, 50);
    trackCurrent();
    const pidAfterRestartOnce = readStatus(side)?.tunnelPid;
    const urlStayedPinnedDuringRestart = readStatus(side)?.shareUrl === `https://${namedHost}`;
    const sawWarnAndStop = await waitFor(() => {
      return readStatus(side)?.tunnelWarning === "hostname unreachable — check DNS/Cloudflare";
    }, 10_000, 50);
    // Wait > 4 probe ticks (4 * 300ms = 1200ms) and ensure no second restart happens!
    await Bun.sleep(1600);
    const pidAfterStopWait = readStatus(side)?.tunnelPid;
    const urlStillPinned = readStatus(side)?.shareUrl === `https://${namedHost}`;
    // Restore healthy identity -> probe clears tunnelWarning to null
    mock.setProbeMode("proxy");
    const sawProbeCleared = await waitFor(() => {
      return readStatus(side)?.tunnelWarning === null;
    }, 8_000, 50);
    out.namedProbeStateMachine = {
      sawEarlyWarn: Boolean(sawEarlyWarn),
      sawRestartOnce: Boolean(sawRestartOnce),
      urlStayedPinnedDuringRestart,
      sawWarnAndStop: Boolean(sawWarnAndStop),
      didNotRestartSecondTime: pidAfterStopWait === pidAfterRestartOnce && isAlive(pidAfterStopWait),
      urlStillPinned,
      probeClearedWarningOnRecovery: Boolean(sawProbeCleared),
    };

    // 6. Switch back to quick via retunnel clears stale named warning
    mock.setProbeMode("wrong-id");
    await waitFor(() => readStatus(side)?.tunnelWarning !== null, 6_000, 50);
    mock.setProbeMode("proxy");
    writeTunnelConfig(side, { enabled: true, mode: "quick" });
    await sendRetunnel(side, supPid);
    const quickAgain = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.tunnelMode === "quick" &&
        st.tunnelWarning === null &&
        typeof st.shareUrl === "string" &&
        /^https:\/\/quick-\d+\.trycloudflare\.com$/.test(st.shareUrl) &&
        isAlive(st.tunnelPid)
      );
    }, 10_000, 60);
    trackCurrent();
    const st6 = readStatus(side);
    out.retunnelBackToQuick = {
      ready: Boolean(quickAgain),
      tunnelMode: st6?.tunnelMode ?? null,
      tunnelWarning: st6?.tunnelWarning ?? null,
    };

    // 7. Quick zombie regeneration on HTTP 502
    const quickPidBeforeZombie = st6.tunnelPid;
    const quickUrlBeforeZombie = st6.shareUrl;
    mock.setProbeMode("down-502");
    const zombieRegen = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        typeof st.tunnelPid === "number" &&
        st.tunnelPid !== quickPidBeforeZombie &&
        typeof st.shareUrl === "string" &&
        st.shareUrl !== quickUrlBeforeZombie &&
        isAlive(st.tunnelPid)
      );
    }, 12_000, 60);
    trackCurrent();
    mock.setProbeMode("proxy");
    out.quickZombieRegen = {
      regenerated: Boolean(zombieRegen),
    };

    // 8. SIGUSR1 self-replace adopts live tunnel, reaps orphan connector, spares `tunnel token`
    const stBeforeUpgrade = readStatus(side);
    const adoptExpectedPid = stBeforeUpgrade.tunnelPid;
    const adoptExpectedUrl = stBeforeUpgrade.shareUrl;
    const orphanProc = Bun.spawn(
      [fakeBin, "--config", join(home, "cloudflared-quick.yml"), "tunnel", "--url", "http://127.0.0.1:19999"],
      { stdin: "ignore", stdout: "ignore", stderr: "ignore" },
    );
    const mgmtProc = Bun.spawn(
      [fakeBin, "tunnel", "token", "ppm-test"],
      { stdin: "ignore", stdout: "ignore", stderr: "ignore" },
    );
    trackedPids.add(orphanProc.pid);
    trackedPids.add(mgmtProc.pid);
    await Bun.sleep(150);

    const oldSupPid = supPid;
    process.kill(oldSupPid, "SIGUSR1");
    const upgraded = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || !st.supervisorPid || st.supervisorPid === oldSupPid || st.state !== "running") return false;
      if (isAlive(oldSupPid)) return false;
      if (typeof st.pid !== "number") return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 20_000, 100);
    const stAfterUpgrade = readStatus(side);
    if (stAfterUpgrade?.supervisorPid) {
      supPid = stAfterUpgrade.supervisorPid;
      trackedPids.add(supPid);
    }
    trackCurrent();
    const orphanReaped = await waitFor(() => !isAlive(orphanProc.pid), 5_000, 60);
    const mgmtSpared = isAlive(mgmtProc.pid);
    killIfAlive(mgmtProc.pid);

    out.upgradeAdoptAndReap = {
      upgraded: Boolean(upgraded),
      adoptedSameTunnelPid: stAfterUpgrade?.tunnelPid === adoptExpectedPid && isAlive(adoptExpectedPid),
      preservedShareUrl: stAfterUpgrade?.shareUrl === adoptExpectedUrl,
      orphanConnectorReaped: Boolean(orphanReaped),
      managementCmdSpared: mgmtSpared,
    };

    // Clean SIGTERM shutdown kills adopted tunnel, edge, server, and supervisor
    const edgeBeforeTerm = stAfterUpgrade?.edgePid;
    const srvBeforeTerm = stAfterUpgrade?.pid;
    const tunBeforeTerm = stAfterUpgrade?.tunnelPid;
    process.kill(supPid, "SIGTERM");
    const allDead = await waitFor(
      () => !isAlive(supPid) && !isAlive(srvBeforeTerm) && !isAlive(edgeBeforeTerm) && !isAlive(tunBeforeTerm),
      10_000,
      80,
    );
    out.cleanShutdown = {
      allDead: Boolean(allDead),
      tunnelDead: !isAlive(tunBeforeTerm),
      edgeDead: !isAlive(edgeBeforeTerm),
      serverDead: !isAlive(srvBeforeTerm),
    };

    // 9. Cold start with a non-cloudflared decoy PID in status.json -> refuses adoption & leaves decoy alive
    const decoyProc = Bun.spawn(["/usr/bin/sleep", "120"], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
    });
    trackedPids.add(decoyProc.pid);
    writeFileSync(
      join(home, "status.json"),
      JSON.stringify({
        supervisorPid: 999999,
        state: "upgrading",
        port,
        host: "127.0.0.1",
        tunnelPid: decoyProc.pid,
        shareUrl: "https://decoy-stale.trycloudflare.com",
        tunnelPort: port,
        tunnelMode: "quick",
      }),
    );
    const sup2 = spawnSupervisor(side, mock.port);
    trackedPids.add(sup2.pid);
    const decoyReady = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== sup2.pid || typeof st.tunnelPid !== "number") return false;
      if (st.tunnelPid === decoyProc.pid) return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 100);
    trackCurrent();
    const stDecoy = readStatus(side);
    if (!decoyReady) {
      const logPath = join(home, "ppm.log");
      console.error(`--- ${side} decoyRefusal stDecoy ---`, JSON.stringify(stDecoy));
      if (existsSync(logPath)) {
        console.error(`--- ${side} decoyRefusal ppm.log tail ---\n${readFileSync(logPath, "utf8").slice(-2000)}`);
      }
    }
    const decoyStillAlive = isAlive(decoyProc.pid);
    const freshTunnelAlive = typeof stDecoy?.tunnelPid === "number" && stDecoy.tunnelPid !== decoyProc.pid && isAlive(stDecoy.tunnelPid);
    process.kill(sup2.pid, "SIGTERM");
    await waitFor(() => !isAlive(sup2.pid) && !isAlive(stDecoy?.tunnelPid), 8_000, 80);
    killIfAlive(decoyProc.pid);

    out.decoyRefusal = {
      spawnedFreshTunnel: Boolean(decoyReady) && freshTunnelAlive,
      refusedDecoyPid: stDecoy?.tunnelPid !== decoyProc.pid,
      decoyLeftAlive: decoyStillAlive,
      replacedShareUrl: typeof stDecoy?.shareUrl === "string" && stDecoy.shareUrl !== "https://decoy-stale.trycloudflare.com",
    };

    // 10. Isolated contradictory-profile check: default DB enabled=true, dev DB (ppm.dev.db) enabled=false.
    // Startup with `dev --share` must NOT spawn fake cloudflared; flipping via retunnel must follow dev DB;
    // crashing cloudflared after disabling dev DB (with default DB enabled=true) must NOT respawn.
    rmSync(home, { recursive: true, force: true });
    mkdirSync(home, { recursive: true });
    installFakeCloudflared(home);
    writeTunnelConfig(side, { enabled: true }, null);
    writeTunnelConfig(side, { enabled: false }, "dev");

    const supDev = spawnSupervisor(side, mock.port, {}, ["dev", "--share"]);
    trackedPids.add(supDev.pid);
    const devUp = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== supDev.pid || typeof st.pid !== "number") return false;
      const h = await fetchHealth(port);
      return h.status === 200 && h.body?.ok === true;
    }, 15_000, 100);
    await Bun.sleep(600);
    trackCurrent();
    const stDev1 = readStatus(side);
    const invAtStartup = countFakeCfInvocations(home);

    // Flip: default disabled, dev enabled -> retunnel MUST spawn tunnel from ppm.dev.db.
    writeTunnelConfig(side, { enabled: false }, null);
    writeTunnelConfig(side, { enabled: true }, "dev");
    const devRetunnelClaimed = await sendRetunnel(side, supDev.pid);
    const devStartedOnRetunnel = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        typeof st.tunnelPid === "number" &&
        isAlive(st.tunnelPid) &&
        typeof st.shareUrl === "string" &&
        /^https:\/\/quick-\d+\.trycloudflare\.com$/.test(st.shareUrl)
      );
    }, 10_000, 60);
    trackCurrent();
    const stDev2 = readStatus(side);
    const invAfterRetunnel = countFakeCfInvocations(home);

    // Crash-retry path: default enabled=true, dev enabled=false (no retunnel), SIGKILL cloudflared ->
    // backoff retry must read ppm.dev.db and spawn NO new cloudflared.
    writeTunnelConfig(side, { enabled: true }, null);
    writeTunnelConfig(side, { enabled: false }, "dev");
    const crashedPid = stDev2?.tunnelPid;
    if (typeof crashedPid === "number" && crashedPid > 0) {
      try { process.kill(crashedPid, "SIGKILL"); } catch {}
    }
    await waitFor(() => !isAlive(crashedPid), 5_000, 50);
    await Bun.sleep(1600);
    const invAfterCrashRetry = countFakeCfInvocations(home);

    process.kill(supDev.pid, "SIGTERM");
    await waitFor(
      () => !isAlive(supDev.pid) && !isAlive(stDev2?.pid) && !isAlive(stDev2?.edgePid),
      8_000,
      80,
    );

    out.contradictoryProfileIsolation = {
      devServerReady: Boolean(devUp),
      profileRecordedAsDev: stDev1?.profile === "dev",
      noTunnelSpawnedWhenDevDisabled: invAtStartup === 0 && stDev1?.tunnelPid === null && stDev1?.shareUrl === null,
      retunnelEnabledDevDespiteDefaultDisabled: Boolean(devRetunnelClaimed) && Boolean(devStartedOnRetunnel) && invAfterRetunnel === 1,
      retryStayedOffWhenDevDisabledDespiteDefaultEnabled: invAfterCrashRetry === invAfterRetunnel,
    };

    return out;
  } finally {
    mock.stop();
    trackCurrent();
    for (const pid of trackedPids) {
      killIfAlive(pid);
    }
  }
}

console.log("=== Running TS reference supervisor tunnels ===");
const tsOut = await exerciseSide("ts");
console.log("TS result:", JSON.stringify(tsOut, null, 2));

console.log("=== Running Rust supervisor tunnels ===");
const rsOut = await exerciseSide("rs");
console.log("RS result:", JSON.stringify(rsOut, null, 2));

for (const section of [
  "freshDefault",
  "retunnelDisable",
  "retunnelNamed",
  "namedDowngradeAndRetry",
  "namedProbeStateMachine",
  "retunnelBackToQuick",
  "quickZombieRegen",
  "upgradeAdoptAndReap",
  "cleanShutdown",
  "decoyRefusal",
  "contradictoryProfileIsolation",
]) {
  check(`TS==RS ${section}`, JSON.stringify(tsOut[section]) === JSON.stringify(rsOut[section]), {
    ts: tsOut[section],
    rs: rsOut[section],
  });
  // Also assert every boolean flag in the section is true (not both sides failing identically!).
  const obj = rsOut[section] || {};
  for (const [k, v] of Object.entries(obj)) {
    if (typeof v === "boolean") {
      check(`RS ${section}.${k} === true`, v === true, { [k]: v });
    }
  }
}

console.log(`p15-supervisor-tunnels: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
