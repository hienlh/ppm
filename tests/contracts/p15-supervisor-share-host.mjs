// Paired TS==Rust contract for Chunk 2: Share-host worker, gateway, connector, and shared-mode
// ingress coordination with PPM's named tunnel.
// Uses ONLY fake `<home>/bin/cloudflared` and loopback servers inside bwrap (`--unshare-all`,
// zero external network access).
//
// Covers:
// 1. Quick share-host boot + gateway security surface:
//    `/` & `/api/health` & `/s/../api/health` -> 404 HTML w/ security headers;
//    `/s/<slug>` forwarded to PPM; `POST /assets/share-x.js` -> 404;
//    `POST /s/x` > 64 KiB -> 413 Too large.
// 2. `reshare` live switch to `named` mode (0600 `share-host-tunnel.token`, token never in argv,
//    `cloudflared-share.yml`, server PID unchanged).
// 3. `shared` mode handover (`shared-ppm` <-> `shared-own`):
//    - PPM link ON + `shared`: single PPM connector (`shareHostTunnelPid === tunnelPid`) running
//      `cloudflared-named-ingress.yml` with both hostnames + `http_status:404`, no `--url`.
//    - PPM link OFF (`retunnel`): PPM connector stops, share host runs `shared-own` connector
//      with `cloudflared-share-ingress.yml` (ONLY share hostname + `http_status:404`).
//    - PPM link back ON (`retunnel`): `shared-own` stops, PPM connector resumes carrying both.
//    - Share host switched OFF (`reshare`, keeping `hostname` -> `domainSetUp=true`): worker stops,
//      PPM named connector STILL uses `cloudflared-named-ingress.yml` (NEVER `--url`, 404 for review host!).
// 4. `shared` mode unavailable when PPM switches to quick (`SHARED_NEEDS_NAMED_PPM` warning).
// 5. Worker crash auto-restart (keeps port) + clean `SIGTERM` kills worker & connector +
//    `--minimal` mode leaves share host off even when enabled in DB.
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
  ts: Number(process.env.PPM_TS_PORT || 8445),
  rs: Number(process.env.PPM_RS_PORT || 8443),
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

function readProcCmdline(pid) {
  try {
    return readFileSync(`/proc/${pid}/cmdline`, "utf8").split("\0").filter(Boolean);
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
HOME_DIR="${home}"
SEQ_FILE="$HOME_DIR/fake-cf-seq"
trap 'if [ -n "$CHILD_PID" ]; then kill "$CHILD_PID" 2>/dev/null; fi; exit 0' TERM INT

ARGS="$*"
case " $ARGS " in
  *" tunnel run "*)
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
    echo "2026-12-03T10:00:01Z INF |  https://share-quick-\${SEQ}.trycloudflare.com  |" >&2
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
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/cf-probe") {
        return new Response("ok", { status: 200 });
      }
      if (url.pathname === "/api/health") {
        try {
          const upstream = await fetch(`http://127.0.0.1:${targetPort}/api/health`, {
            signal: AbortSignal.timeout(1500),
          });
          return new Response(await upstream.text(), {
            status: upstream.status,
            headers: { "content-type": "application/json" },
          });
        } catch {
          return new Response("down", { status: 502 });
        }
      }
      return new Response("not found", { status: 404 });
    },
  });
  return { port: server.port, stop() { server.stop(true); } };
}

function spawnSupervisor(side, mockPort, extraArgs = []) {
  const port = PORTS[side];
  const env = {
    ...process.env,
    PPM_SUPERVISOR_BACKOFF_BASE_MS: "100",
    PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS: "4000",
    PPM_SUPERVISOR_TUNNEL_PROBE_INTERVAL_MS: "300",
    PPM_SUPERVISOR_NETWORK_WAIT_MS: "500",
    PPM_SUPERVISOR_CF_PROBE_URL: `http://127.0.0.1:${mockPort}/cf-probe`,
    PPM_SUPERVISOR_TUNNEL_PROBE_BASE_URL: `http://127.0.0.1:${mockPort}`,
    NOTIFY_SOCKET: `/scratch/${side}-sh-notify.sock`,
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
  };
  delete env.INVOCATION_ID;
  const cmd = side === "ts"
    ? ["/tools/bun", "/oracle/src/index.ts", "__supervise__", String(port), "127.0.0.1", ...extraArgs]
    : ["/tools/ppm-server", "__supervise__", String(port), "127.0.0.1", ...extraArgs];
  const proc = Bun.spawn(cmd, { stdin: "ignore", stdout: "ignore", stderr: "ignore", env });
  return { proc, pid: proc.pid };
}

async function sendCmd(side, supPid, action) {
  const home = HOMES[side];
  writeFileSync(join(home, ".supervisor-cmd"), JSON.stringify({ action }));
  process.kill(supPid, "SIGUSR2");
  return await waitFor(() => !existsSync(join(home, ".supervisor-cmd")), 5_000, 40);
}

async function fetchRaw(port, path, init = {}) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, {
      redirect: "manual",
      signal: AbortSignal.timeout(3000),
      ...init,
    });
    return {
      status: res.status,
      robots: res.headers.get("x-robots-tag") || "",
      csp: res.headers.get("content-security-policy") || "",
      body: await res.text(),
    };
  } catch (e) {
    return { status: 0, error: String(e), body: "" };
  }
}

async function exerciseSide(side) {
  const port = PORTS[side];
  const home = HOMES[side];
  rmSync(home, { recursive: true, force: true });
  mkdirSync(home, { recursive: true });
  installFakeCloudflared(home);
  const mock = startMockHttpServer(port);
  const trackedPids = new Set();
  const trackCurrent = () => {
    const st = readStatus(side);
    if (st) {
      for (const k of ["supervisorPid", "pid", "edgePid", "tunnelPid", "shareHostPid", "shareHostTunnelPid"]) {
        if (typeof st[k] === "number" && st[k] > 0) trackedPids.add(st[k]);
      }
    }
  };
  const out = {};

  // Seed: PPM public link OFF, share host ON in quick mode
  writeSetting(side, "tunnel", { enabled: false });
  writeSetting(side, "share_host", { enabled: true, mode: "quick" });

  let sup = spawnSupervisor(side, mock.port);
  trackedPids.add(sup.pid);
  let supPid = sup.pid;

  try {
    // 1. Quick share host boot + gateway security surface
    const ready1 = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== supPid || typeof st.pid !== "number") return false;
      if (typeof st.shareHostPid !== "number" || typeof st.shareHostPort !== "number") return false;
      if (typeof st.shareHostTunnelPid !== "number" || typeof st.shareHostUrl !== "string") return false;
      const h = await fetchRaw(port, "/api/health");
      return h.status === 200;
    }, 15_000, 100);
    trackCurrent();
    const st1 = readStatus(side);
    const shPort = st1?.shareHostPort;
    const portFileVal = existsSync(join(home, ".share-host-port"))
      ? Number(readFileSync(join(home, ".share-host-port"), "utf8").trim())
      : null;

    const rRoot = shPort ? await fetchRaw(shPort, "/") : { status: 0, body: "" };
    const rApi = shPort ? await fetchRaw(shPort, "/api/health") : { status: 0, body: "" };
    // Raw TCP check for `/s/../api/health` so fetch client doesn't normalize it before the gateway sees it.
    let dotTraversalStatus = 0;
    if (shPort) {
      const sock = await Bun.connect({
        hostname: "127.0.0.1",
        port: shPort,
        socket: {
          data(s, data) {
            const first = Buffer.from(data).toString("utf8").split("\r\n")[0] || "";
            const m = first.match(/^HTTP\/\d\.\d\s+(\d+)/);
            if (m) dotTraversalStatus = Number(m[1]);
            s.end();
          },
          open(s) {
            s.write("GET /s/../api/health HTTP/1.1\r\nHost: review.test\r\nConnection: close\r\n\r\n");
          },
        },
      });
      await waitFor(() => dotTraversalStatus !== 0, 3_000, 30);
      try { sock.end(); } catch {}
    }
    const rShareFwd = shPort ? await fetchRaw(shPort, "/s/nonexistent-slug") : { status: 0, body: "" };
    const rAssetPost = shPort ? await fetchRaw(shPort, "/assets/share-main.js", { method: "POST", body: "x" }) : { status: 0, body: "" };
    const rTooLarge = shPort
      ? await fetchRaw(shPort, "/s/nonexistent-slug", { method: "POST", body: "a".repeat(65 * 1024) })
      : { status: 0, body: "" };

    out.quickAndGateway = {
      ready: Boolean(ready1),
      ppmTunnelOff: st1?.tunnelPid === null && st1?.shareUrl === null,
      shareHostMode: st1?.shareHostMode ?? null,
      portMatchesFile: typeof shPort === "number" && shPort > 0 && shPort === portFileVal,
      shareUrlIsQuick: typeof st1?.shareHostUrl === "string" && /^https:\/\/share-quick-\d+\.trycloudflare\.com$/.test(st1.shareHostUrl),
      workerAndConnectorAlive: isAlive(st1?.shareHostPid) && isAlive(st1?.shareHostTunnelPid),
      rootBlocked404: rRoot.status === 404 && rRoot.body.includes("There is nothing at this address.") && rRoot.robots === "noindex, nofollow",
      apiHealthBlocked404: rApi.status === 404 && rApi.body.includes("There is nothing at this address."),
      dotTraversalBlocked404: dotTraversalStatus === 404,
      sharePathForwardedToPpm: rShareFwd.status > 0 && !rShareFwd.body.includes("There is nothing at this address."),
      assetPostBlocked404: rAssetPost.status === 404,
      oversizedPost413: rTooLarge.status === 413 && rTooLarge.body.includes("Too large"),
    };
    if (!ready1) {
      const logPath = join(home, "ppm.log");
      if (existsSync(logPath)) console.error(`--- ${side} ppm.log ---\n${readFileSync(logPath, "utf8").slice(-2500)}`);
      return out;
    }

    const srvPidBefore = st1.pid;

    // 2. `reshare` live switch to `named` mode
    const shareNamedToken = "share-own-secret-token-99";
    writeSetting(side, "share_host", {
      enabled: true,
      mode: "named",
      hostname: "share.example.test",
      token: shareNamedToken,
      zoneID: "a".repeat(32),
      accountID: "b".repeat(32),
    });
    const reshareNamedClaimed = await sendCmd(side, supPid, "reshare");
    const namedOk = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.shareHostMode === "named" &&
        st.shareHostUrl === "https://share.example.test" &&
        isAlive(st.shareHostTunnelPid) &&
        st.shareHostWarning === null
      );
    }, 10_000, 60);
    trackCurrent();
    const st2 = readStatus(side);
    const shTokenPath = join(home, "share-host-tunnel.token");
    const shCmd2 = st2?.shareHostTunnelPid ? readProcCmdline(st2.shareHostTunnelPid) : null;
    out.reshareNamed = {
      claimed: Boolean(reshareNamedClaimed),
      ready: Boolean(namedOk),
      tokenMode0600: existsSync(shTokenPath) && (statSync(shTokenPath).mode & 0o777) === 0o600,
      tokenContentMatches: existsSync(shTokenPath) && readFileSync(shTokenPath, "utf8") === shareNamedToken,
      tokenOffArgv: Array.isArray(shCmd2) && !shCmd2.some((a) => a.includes(shareNamedToken)),
      serverKeptSamePid: st2?.pid === srvPidBefore && isAlive(srvPidBefore),
    };

    // 3. `shared` mode handover: PPM named + share `shared` -> `shared-ppm` -> `retunnel` OFF -> `shared-own`
    //    -> `retunnel` ON -> `shared-ppm` -> `reshare` OFF (domainSetUp keeps PPM ingress 404!)
    const ppmNamedToken = "ppm-shared-secret-tok-77";
    writeSetting(side, "tunnel", {
      enabled: true,
      mode: "named",
      namedTunnelToken: ppmNamedToken,
      namedTunnelHostname: "ppm.example.test",
      zoneID: "a".repeat(32),
      accountID: "b".repeat(32),
    });
    await sendCmd(side, supPid, "retunnel");
    await waitFor(() => {
      const st = readStatus(side);
      return st && st.tunnelMode === "named" && st.shareUrl === "https://ppm.example.test" && isAlive(st.tunnelPid);
    }, 10_000, 60);
    trackCurrent();

    writeSetting(side, "share_host", {
      enabled: true,
      mode: "shared",
      hostname: "review.example.test",
    });
    await sendCmd(side, supPid, "reshare");
    const sharedPpmOk = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.shareHostMode === "shared" &&
        st.shareHostUrl === "https://review.example.test" &&
        typeof st.tunnelPid === "number" &&
        st.shareHostTunnelPid === st.tunnelPid &&
        isAlive(st.tunnelPid) &&
        st.shareHostWarning === null
      );
    }, 12_000, 60);
    trackCurrent();
    const st3a = readStatus(side);
    const ppmIngressPath = join(home, "cloudflared-named-ingress.yml");
    const ppmIngressYaml = existsSync(ppmIngressPath) ? readFileSync(ppmIngressPath, "utf8") : "";
    const ppmCmd3a = st3a?.tunnelPid ? readProcCmdline(st3a.tunnelPid) : null;

    // 3b. Toggle PPM public link OFF -> handover to `shared-own`
    writeSetting(side, "tunnel", {
      enabled: false,
      mode: "named",
      namedTunnelToken: ppmNamedToken,
      namedTunnelHostname: "ppm.example.test",
      zoneID: "a".repeat(32),
      accountID: "b".repeat(32),
    });
    const ppmPidBeforeOff = st3a?.tunnelPid;
    await sendCmd(side, supPid, "retunnel");
    const sharedOwnOk = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.tunnelPid === null &&
        st.shareUrl === null &&
        !isAlive(ppmPidBeforeOff) &&
        st.shareHostUrl === "https://review.example.test" &&
        typeof st.shareHostTunnelPid === "number" &&
        st.shareHostTunnelPid !== ppmPidBeforeOff &&
        isAlive(st.shareHostTunnelPid) &&
        st.shareHostWarning === null
      );
    }, 12_000, 60);
    trackCurrent();
    const st3b = readStatus(side);
    const shareIngressPath = join(home, "cloudflared-share-ingress.yml");
    const shareIngressYaml = existsSync(shareIngressPath) ? readFileSync(shareIngressPath, "utf8") : "";

    // 3c. Toggle PPM public link back ON -> handover back to `shared-ppm`
    const sharedOwnPid = st3b?.shareHostTunnelPid;
    writeSetting(side, "tunnel", {
      enabled: true,
      mode: "named",
      namedTunnelToken: ppmNamedToken,
      namedTunnelHostname: "ppm.example.test",
      zoneID: "a".repeat(32),
      accountID: "b".repeat(32),
    });
    await sendCmd(side, supPid, "retunnel");
    const sharedBackToPpm = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        !isAlive(sharedOwnPid) &&
        typeof st.tunnelPid === "number" &&
        st.shareHostTunnelPid === st.tunnelPid &&
        isAlive(st.tunnelPid) &&
        st.shareHostUrl === "https://review.example.test" &&
        st.shareUrl === "https://ppm.example.test"
      );
    }, 12_000, 60);
    trackCurrent();
    const st3c = readStatus(side);

    // 3d. Switch share_host OFF (keeping hostname -> domainSetUp=true):
    //     worker stops, PPM connector STILL uses ingress YAML with only ppm.example.test + 404 (NEVER --url!).
    const ppmPidBeforeShareOff = st3c?.tunnelPid;
    const workerPidBeforeOff = st3c?.shareHostPid;
    writeSetting(side, "share_host", {
      enabled: false,
      mode: "shared",
      hostname: "review.example.test",
    });
    await sendCmd(side, supPid, "reshare");
    const shareOffKeptIngress = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.shareHostMode === null &&
        st.shareHostPid === null &&
        st.shareHostUrl === null &&
        !isAlive(workerPidBeforeOff) &&
        typeof st.tunnelPid === "number" &&
        st.tunnelPid !== ppmPidBeforeShareOff &&
        isAlive(st.tunnelPid)
      );
    }, 12_000, 60);
    trackCurrent();
    const st3d = readStatus(side);
    const ppmIngressAfterOff = existsSync(ppmIngressPath) ? readFileSync(ppmIngressPath, "utf8") : "";
    const ppmCmd3d = st3d?.tunnelPid ? readProcCmdline(st3d.tunnelPid) : null;

    out.sharedModeHandover = {
      sharedPpmReady: Boolean(sharedPpmOk),
      ppmIngressHasBothAnd404:
        ppmIngressYaml.includes("hostname: review.example.test") &&
        ppmIngressYaml.includes(`service: http://127.0.0.1:${st3a?.shareHostPort}`) &&
        ppmIngressYaml.includes("hostname: ppm.example.test") &&
        ppmIngressYaml.includes(`service: http://127.0.0.1:${port}`) &&
        ppmIngressYaml.includes("service: http_status:404"),
      ppmCmdUsesIngressNotUrl:
        Array.isArray(ppmCmd3a) && ppmCmd3a.includes(ppmIngressPath) && !ppmCmd3a.includes("--url"),
      sharedOwnHandoverReady: Boolean(sharedOwnOk),
      shareIngressExcludesPpmHost:
        shareIngressYaml.includes("hostname: review.example.test") &&
        !shareIngressYaml.includes("ppm.example.test") &&
        shareIngressYaml.includes("service: http_status:404"),
      handoverBackToSharedPpm: Boolean(sharedBackToPpm),
      shareOffStopsWorkerAndKeepsPpmIngress404:
        Boolean(shareOffKeptIngress) &&
        Array.isArray(ppmCmd3d) &&
        ppmCmd3d.includes(ppmIngressPath) &&
        !ppmCmd3d.includes("--url") &&
        ppmIngressAfterOff.includes("hostname: ppm.example.test") &&
        !ppmIngressAfterOff.includes("review.example.test") &&
        ppmIngressAfterOff.includes("service: http_status:404"),
    };

    // 4. `shared` mode unavailable when PPM switches to quick
    writeSetting(side, "tunnel", { enabled: true, mode: "quick" });
    await sendCmd(side, supPid, "retunnel");
    await waitFor(() => readStatus(side)?.tunnelMode === "quick", 10_000, 60);
    writeSetting(side, "share_host", { enabled: true, mode: "shared", hostname: "review.example.test" });
    await sendCmd(side, supPid, "reshare");
    const unavailableOk = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        st.shareHostMode === "shared" &&
        st.shareHostPid === null &&
        st.shareHostUrl === null &&
        st.shareHostWarning ===
          "PPM's public link no longer uses your domain, so the review address on its tunnel is down. Set the review address up again."
      );
    }, 10_000, 60);
    out.sharedUnavailableOnQuickPpm = {
      reportedUnavailable: Boolean(unavailableOk),
    };

    // 5. Worker crash auto-restart (keeps port) + clean SIGTERM teardown + --minimal disables share host
    writeSetting(side, "share_host", { enabled: true, mode: "quick" });
    await sendCmd(side, supPid, "reshare");
    const backToQuickSh = await waitFor(() => {
      const st = readStatus(side);
      return st && st.shareHostMode === "quick" && isAlive(st.shareHostPid) && isAlive(st.shareHostTunnelPid);
    }, 10_000, 60);
    trackCurrent();
    const st5a = readStatus(side);
    const workerPidBeforeCrash = st5a?.shareHostPid;
    const workerPortBeforeCrash = st5a?.shareHostPort;
    if (workerPidBeforeCrash) {
      try { process.kill(workerPidBeforeCrash, "SIGKILL"); } catch {}
    }
    const workerRestarted = await waitFor(() => {
      const st = readStatus(side);
      return (
        st &&
        typeof st.shareHostPid === "number" &&
        st.shareHostPid !== workerPidBeforeCrash &&
        isAlive(st.shareHostPid)
      );
    }, 10_000, 60);
    trackCurrent();
    const st5b = readStatus(side);
    const workerKeptPort = st5b?.shareHostPort === workerPortBeforeCrash;

    // Clean SIGTERM stops worker, share connector, PPM tunnel, edge, server
    process.kill(supPid, "SIGTERM");
    const cleanTeardown = await waitFor(
      () =>
        !isAlive(supPid) &&
        !isAlive(st5b?.shareHostPid) &&
        !isAlive(st5b?.shareHostTunnelPid) &&
        !isAlive(st5b?.tunnelPid) &&
        !isAlive(st5b?.pid),
      10_000,
      80,
    );

    // --minimal mode never spawns share host even when DB has share_host.enabled=true
    const supMin = spawnSupervisor(side, mock.port, ["--minimal"]);
    trackedPids.add(supMin.pid);
    const minUp = await waitFor(async () => {
      const st = readStatus(side);
      if (!st || st.supervisorPid !== supMin.pid || typeof st.pid !== "number") return false;
      const h = await fetchRaw(port, "/api/health");
      return h.status === 200;
    }, 15_000, 100);
    await Bun.sleep(500);
    trackCurrent();
    const stMin = readStatus(side);
    process.kill(supMin.pid, "SIGTERM");
    await waitFor(() => !isAlive(supMin.pid) && !isAlive(stMin?.pid), 8_000, 80);

    out.workerRecoveryAndMinimal = {
      backToQuick: Boolean(backToQuickSh),
      workerAutoRestarted: Boolean(workerRestarted),
      workerKeptPort,
      cleanShutdownKilledShareHost: Boolean(cleanTeardown),
      minimalDisablesShareHost:
        Boolean(minUp) && stMin?.minimalMode === true && stMin?.shareHostPid === null && stMin?.shareHostTunnelPid === null,
    };

    // 6. Streaming response regression: slow 2-chunk upstream writes chunk 1 then blocks on a
    //    barrier; verify downstream receives HTTP 200 + chunk 1 BEFORE releasing chunk 2, plus
    //    raw Content-Encoding: br passthrough and HEAD empty-body handling.
    out.streamingResponse = await exerciseStreamingWorker(side, home, trackedPids);

    return out;
  } finally {
    mock.stop();
    trackCurrent();
    for (const pid of trackedPids) killIfAlive(pid);
  }
}

async function exerciseStreamingWorker(side, baseHome, trackedPids) {
  const streamHome = join(baseHome, "stream-worker");
  rmSync(streamHome, { recursive: true, force: true });
  mkdirSync(streamHome, { recursive: true });

  let releaseChunk2 = null;
  const chunk2Barrier = new Promise((resolve) => {
    releaseChunk2 = resolve;
  });
  let releaseHead = null;
  const headBarrier = new Promise((resolve) => {
    releaseHead = resolve;
  });

  const upstream = Bun.listen({
    hostname: "127.0.0.1",
    port: 0,
    socket: {
      open(socket) {
        socket.data = { buf: "", handled: false };
      },
      data(socket, chunk) {
        if (socket.data.handled) return;
        socket.data.buf += Buffer.from(chunk).toString("utf8");
        if (!socket.data.buf.includes("\r\n\r\n")) return;
        socket.data.handled = true;
        const reqLine = socket.data.buf.split("\r\n")[0] || "";
        const [method, path] = reqLine.split(" ");
        if (method === "GET" && path === "/s/stream-chunked") {
          socket.write(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\nb\r\nfirst-chunk\r\n",
          );
          socket.flush();
          chunk2Barrier.then(() => {
            try {
              socket.write("c\r\nsecond-chunk\r\n0\r\n\r\n");
              socket.flush();
              socket.end();
            } catch {}
          });
        } else if (method === "GET" && path === "/assets/share-br.js") {
          socket.write(
            Buffer.concat([
              Buffer.from("HTTP/1.1 200 OK\r\nContent-Encoding: br\r\nContent-Length: 4\r\n\r\n"),
              Buffer.from([0xde, 0xad, 0xbe, 0xef]),
            ]),
          );
          socket.flush();
          socket.end();
        } else if (method === "HEAD" && path === "/s/head") {
          socket.write("HTTP/1.1 200 OK\r\nContent-Length: 999\r\nContent-Encoding: br\r\n\r\n");
          socket.flush();
          headBarrier.then(() => {
            try { socket.end(); } catch {}
          });
        } else {
          socket.write("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
          socket.end();
        }
      },
    },
  });

  writeFileSync(join(streamHome, ".server-port"), String(upstream.port));
  const env = { ...process.env, PPM_HOME: streamHome, PPM_RS_HOME: streamHome };
  const cmd = side === "ts"
    ? ["/tools/bun", "/oracle/src/index.ts", "__share_host__", "0"]
    : ["/tools/ppm-server", "__share_host__", "0"];
  const worker = Bun.spawn(cmd, { stdin: "ignore", stdout: "ignore", stderr: "ignore", env });
  trackedPids.add(worker.pid);

  try {
    const portFile = join(streamHome, ".share-host-port");
    const ready = await waitFor(() => existsSync(portFile) && Number(readFileSync(portFile, "utf8").trim()) > 0, 8_000, 40);
    if (!ready) {
      return {
        workerReady: false,
        chunk1ArrivedBeforeRelease: false,
        chunk2ArrivedAfterRelease: false,
        compressedBytesPreserved: false,
        headCompletesWithEmptyBody: false,
      };
    }
    const gwPort = Number(readFileSync(portFile, "utf8").trim());

    // 1. Slow 2-chunk streaming test
    let chunk1ArrivedBeforeRelease = false;
    let chunk2ArrivedAfterRelease = false;
    try {
      const res = await fetch(`http://127.0.0.1:${gwPort}/s/stream-chunked`, {
        signal: AbortSignal.timeout(5_000),
      });
      const reader = res.body.getReader();
      const dec = new TextDecoder();
      let got = "";
      const readChunk1 = async () => {
        while (!got.includes("first-chunk")) {
          const { done, value } = await reader.read();
          if (done) break;
          got += dec.decode(value, { stream: true });
        }
      };
      await Promise.race([
        readChunk1(),
        Bun.sleep(2_500).then(() => { throw new Error("chunk1 timed out before barrier release"); }),
      ]);
      chunk1ArrivedBeforeRelease = res.status === 200 && got.includes("first-chunk") && !got.includes("second-chunk");

      releaseChunk2();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        got += dec.decode(value, { stream: true });
      }
      got += dec.decode();
      chunk2ArrivedAfterRelease = got === "first-chunksecond-chunk";
    } catch {
      releaseChunk2();
    }

    // 2. Raw compressed passthrough
    let compressedBytesPreserved = false;
    try {
      const resBr = await fetch(`http://127.0.0.1:${gwPort}/assets/share-br.js`, {
        decompress: false,
        signal: AbortSignal.timeout(3_000),
      });
      const raw = new Uint8Array(await resBr.arrayBuffer());
      compressedBytesPreserved =
        resBr.status === 200 &&
        resBr.headers.get("content-encoding") === "br" &&
        raw.length === 4 &&
        raw[0] === 0xde && raw[1] === 0xad && raw[2] === 0xbe && raw[3] === 0xef;
    } catch {}

    // 3. HEAD returns immediately with empty body even while upstream stays open
    let headCompletesWithEmptyBody = false;
    try {
      const resHead = await fetch(`http://127.0.0.1:${gwPort}/s/head`, {
        method: "HEAD",
        signal: AbortSignal.timeout(2_500),
      });
      const headBody = new Uint8Array(await resHead.arrayBuffer());
      headCompletesWithEmptyBody =
        resHead.status === 200 &&
        resHead.headers.get("content-length") === "999" &&
        resHead.headers.get("content-encoding") === "br" &&
        headBody.length === 0;
    } catch {}

    return {
      workerReady: true,
      chunk1ArrivedBeforeRelease,
      chunk2ArrivedAfterRelease,
      compressedBytesPreserved,
      headCompletesWithEmptyBody,
    };
  } finally {
    releaseChunk2?.();
    releaseHead?.();
    try { process.kill(worker.pid, "SIGTERM"); } catch {}
    await waitFor(() => !isAlive(worker.pid), 4_000, 40);
    killIfAlive(worker.pid);
    upstream.stop(true);
  }
}

console.log("=== Running TS reference supervisor share-host ===");
const tsOut = await exerciseSide("ts");
console.log("TS result:", JSON.stringify(tsOut, null, 2));

console.log("=== Running Rust supervisor share-host ===");
const rsOut = await exerciseSide("rs");
console.log("RS result:", JSON.stringify(rsOut, null, 2));

for (const section of [
  "quickAndGateway",
  "reshareNamed",
  "sharedModeHandover",
  "sharedUnavailableOnQuickPpm",
  "workerRecoveryAndMinimal",
  "streamingResponse",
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

console.log(`p15-supervisor-share-host: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
