// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b1) lifecycle commands:
//   1. `init --yes` + `open` (stubbed xdg-open, zero real browser)
//   2. `start`, profile conflict, already-running, mode mismatch, non-default profile guard,
//      `stop` (soft stop), `start` resume, `restart --reason`, paused guard, `down`, stopped `stop`/`restart`
//   3. `report` (redacted GitHub issue URL via stubbed xdg-open + fallback when opener fails)
//   4. `upgrade --check` (both TS & RS) + `upgrade` swap on scratch copy via loopback upgrade-fake-peer.mjs
import { Database } from "bun:sqlite";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8489),
  rs: Number(process.env.PPM_RS_PORT || 8487),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const XDG_LOG = "/scratch/xdg-open.log";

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

function stripAnsi(s) {
  return String(s ?? "").replace(ANSI_RE, "");
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/scratch/bin:/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    PPM_START_TUNNEL_WAIT_MS: process.env.PPM_START_TUNNEL_WAIT_MS || "500",
    CURL_CA_BUNDLE: process.env.CURL_CA_BUNDLE || "/scratch/upgrade-peer.pem",
    NODE_EXTRA_CA_CERTS: process.env.NODE_EXTRA_CA_CERTS || "/scratch/upgrade-peer.pem",
    HTTPS_PROXY: process.env.HTTPS_PROXY || "http://127.0.0.1:18454",
    https_proxy: process.env.https_proxy || "http://127.0.0.1:18454",
    NO_PROXY: "localhost,127.0.0.1,::1",
    no_proxy: "localhost,127.0.0.1,::1",
    ...extra,
  };
}

async function runCli(side, args, extraEnv = {}, binOverride = null) {
  const cmd = binOverride
    ? [binOverride, ...args]
    : side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    env: baseEnv(extraEnv),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return {
    exitCode,
    stdout: stripAnsi(stdout),
    stderr: stripAnsi(stderr),
  };
}

function readXdgLog() {
  if (!existsSync(XDG_LOG)) return [];
  return readFileSync(XDG_LOG, "utf8")
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
}

function clearXdgLog() {
  rmSync(XDG_LOG, { force: true });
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

function readStatus(side) {
  const p = join(HOMES[side], "status.json");
  if (!existsSync(p)) return null;
  try {
    return JSON.parse(readFileSync(p, "utf8"));
  } catch {
    return null;
  }
}

async function setFakePeerState(patch) {
  const res = await fetch("http://127.0.0.1:18455/state", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  if (!res.ok) throw new Error(`fake peer state HTTP ${res.status}`);
}

// =========================================================================
// 1. `init --yes` and `open` (stubbed xdg-open)
// =========================================================================
for (const side of SIDES) {
  const port = PORTS[side];
  const initRes = await runCli(side, [
    "init",
    "--yes",
    "--port",
    String(port),
    "--scan",
    "/scratch/repos",
    "--password",
    "init-secret-9999",
  ]);
  check(
    `${side}: init --yes succeeds and scans demo-repo`,
    initRes.exitCode === 0 &&
      initRes.stdout.includes("Config saved to") &&
      initRes.stdout.includes("Found 1 repo(s), added 1 new project(s)."),
    { exitCode: initRes.exitCode, stdout: initRes.stdout.slice(0, 400), stderr: initRes.stderr },
  );

  // Verify DB holds port and demo-repo
  const dbPath = join(HOMES[side], side === "ts" ? "ppm.db" : "ppm-rs.db");
  const db = new Database(dbPath, { readonly: true });
  try {
    const names = db.query("SELECT name FROM projects").all().map((r) => r.name);
    check(`${side}: init registered demo-repo in projects table`, names.includes("demo-repo"), { names });
  } finally {
    db.close();
  }

  // Bind loopback host and disable quick tunnel cleanly inside bwrap
  const hostSet = await runCli(side, ["config", "set", "host", "127.0.0.1"]);
  check(`${side}: config set host 127.0.0.1`, hostSet.exitCode === 0, hostSet);
  const tunnelOff = await runCli(side, ["config", "set", "tunnel.enabled", "false"]);
  check(`${side}: config set tunnel.enabled false`, tunnelOff.exitCode === 0, tunnelOff);

  // `open` invokes stubbed xdg-open with http://localhost:<port>
  clearXdgLog();
  const openRes = await runCli(side, ["open"]);
  const logged = await waitFor(() => {
    const lines = readXdgLog();
    return lines.length > 0 ? lines : null;
  }, 3000);
  check(
    `${side}: open prints URL and calls stub xdg-open`,
    openRes.exitCode === 0 &&
      openRes.stdout.includes(`Opening http://localhost:${port} ...`) &&
      Array.isArray(logged) &&
      logged[0] === `http://localhost:${port}`,
    { exitCode: openRes.exitCode, stdout: openRes.stdout, logged },
  );
}

// =========================================================================
// 2. `start`, guards, `stop` (soft), resume, `restart`, `down`
// =========================================================================
for (const side of SIDES) {
  const port = PORTS[side];

  // Stopped error paths before start
  const noDaemonRestart = await runCli(side, ["restart"]);
  check(
    `${side}: restart when stopped exits 1 with start hint`,
    noDaemonRestart.exitCode !== 0 && noDaemonRestart.stdout.includes("No PPM daemon running"),
    noDaemonRestart,
  );
  const noDaemonDown = await runCli(side, ["down"]);
  check(
    `${side}: down when stopped prints No PPM daemon running`,
    noDaemonDown.exitCode === 0 && noDaemonDown.stdout.includes("No PPM daemon running"),
    noDaemonDown,
  );

  // Conflicting pre-command vs subcommand --profile on `start`
  const conflictStart = await runCli(side, ["--profile", "alpha", "start", "--profile", "beta"]);
  check(
    `${side}: conflicting --profile on start exits 1`,
    conflictStart.exitCode !== 0 && conflictStart.stderr.includes("Two profiles were given"),
    conflictStart,
  );

  // Start daemon
  const startRes = await runCli(side, ["start", "--port", String(port)]);
  try {
    check(
      `${side}: start spawns supervisor + server on port ${port}`,
      startRes.exitCode === 0 &&
        startRes.stdout.includes("Supervisor started") &&
        startRes.stdout.includes(`http://localhost:${port}/`),
      { exitCode: startRes.exitCode, stdout: startRes.stdout.slice(0, 400), stderr: startRes.stderr },
    );

    const st1 = readStatus(side);
    check(
      `${side}: status.json reports running supervisor + server`,
      Boolean(st1 && st1.supervisorPid > 0 && st1.pid > 0 && st1.state === "running"),
      st1,
    );

    // Health probe via public edge port
    const healthOk = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`);
      return r.ok;
    }, 10_000);
    check(`${side}: started daemon answers /api/health on port ${port}`, Boolean(healthOk));

    // CLI config write against started supervised daemon works end-to-end
    const liveCfg = await runCli(side, ["config", "set", "device_name", "started-ok"]);
    check(
      `${side}: CLI config set succeeds against started supervised daemon`,
      liveCfg.exitCode === 0 && liveCfg.stdout.includes("Updated: device_name = started-ok"),
      liveCfg,
    );

    // Starting again while running prints already running
    const dupStart = await runCli(side, ["start", "--port", String(port)]);
    check(
      `${side}: second start reports already running and exits 0`,
      dupStart.exitCode === 0 && dupStart.stdout.includes("already running"),
      dupStart,
    );

    // Mode mismatch (`start --minimal` while running full) exits 1
    const modeMismatch = await runCli(side, ["start", "--minimal", "--port", String(port)]);
    check(
      `${side}: start --minimal while running full exits 1`,
      modeMismatch.exitCode !== 0 && modeMismatch.stderr.includes("already running in full mode"),
      modeMismatch,
    );

    // Non-default profile refusal on stop / down / restart
    for (const sub of ["stop", "down", "restart"]) {
      const profRef = await runCli(side, ["--profile", "dev", sub]);
      check(
        `${side}: --profile dev ${sub} refused as not supervisor-managed`,
        profRef.exitCode !== 0 && profRef.stderr.includes("not supervisor-managed"),
        profRef,
      );
    }

    // Restart server child with --reason while keeping the same supervisorPid (paired TS == RS)
    const prevSupPid = st1.supervisorPid;
    const prevSrvPid = st1.pid;
    const restartRes = await runCli(side, ["restart", "--reason", "cli-b1-test"]);
    const afterRestart = readStatus(side);
    check(
      `${side}: restart spawns new server PID under same supervisor`,
      restartRes.exitCode === 0 &&
        restartRes.stdout.includes("Restart complete (new PID:") &&
        afterRestart?.supervisorPid === prevSupPid &&
        afterRestart?.pid > 0 &&
        afterRestart?.pid !== prevSrvPid,
      { exitCode: restartRes.exitCode, stdout: restartRes.stdout, prevSrvPid, afterRestart },
    );

    // Paused state guard: restart without --force must refuse (paired TS == RS)
    const statusPath = join(HOMES[side], "status.json");
    const savedRaw = readFileSync(statusPath, "utf8");
    try {
      const patched = { ...JSON.parse(savedRaw), state: "paused" };
      writeFileSync(statusPath, JSON.stringify(patched));
      const pausedRef = await runCli(side, ["restart"]);
      check(
        `${side}: restart without --force refused while paused`,
        pausedRef.exitCode !== 0 && pausedRef.stdout.includes("ppm restart --force"),
        pausedRef,
      );
    } finally {
      writeFileSync(statusPath, savedRaw);
    }

    // Full shutdown via `down` (paired TS == RS)
    const downRes = await runCli(side, ["down"]);
    check(
      `${side}: down shuts down supervisor and removes status.json`,
      downRes.exitCode === 0 &&
        downRes.stdout.includes("PPM stopped.") &&
        !existsSync(join(HOMES[side], "status.json")),
      downRes,
    );

    // Soft stop + resume cycle:
    // Per docs/deviations.md (tested in p15-supervisor-core.mjs), TS b22b8718 exits 1 on soft_stop
    // when no tunnel loop runs (tunnel.enabled=false); Rust keeps supervisor alive and resumes cleanly.
    const start2 = await runCli(side, ["start", "--port", String(port)]);
    check(`${side}: second start after down succeeds`, start2.exitCode === 0, { exitCode: start2.exitCode });
    const beforeSoft = readStatus(side);
    const softStop = await runCli(side, ["stop"]);
    if (side === "ts") {
      const logTail = existsSync(join(HOMES.ts, "ppm.log")) ? readFileSync(join(HOMES.ts, "ppm.log"), "utf8") : "";
      check(
        "ts: soft stop without tunnel loop exhibits documented TS exit-1 deviation",
        softStop.exitCode === 0 && logTail.includes("Supervisor exiting unexpectedly (exit 1, state=stopped"),
        { exitCode: softStop.exitCode },
      );
      if (beforeSoft?.edgePid) {
        try { process.kill(beforeSoft.edgePid, "SIGTERM"); } catch {}
      }
      await runCli("ts", ["down"]);
    } else {
      check(
        "rs: soft stop keeps supervisor alive in stopped state",
        softStop.exitCode === 0 && softStop.stdout.includes("PPM server stopped"),
        softStop,
      );
      const stStopped = await runCli("rs", ["status", "--json"]);
      const stStoppedJson = JSON.parse(stStopped.stdout.trim());
      check(
        "rs: status --json after soft stop shows state=stopped, supervisorAlive=true, running=false",
        stStoppedJson.state === "stopped" && stStoppedJson.supervisorAlive === true && stStoppedJson.running === false,
        stStoppedJson,
      );
      const dupStop = await runCli("rs", ["stop"]);
      check(
        "rs: second soft stop notes server already stopped",
        dupStop.exitCode === 0 && dupStop.stdout.includes("already stopped"),
        dupStop,
      );
      const resumeStart = await runCli("rs", ["start", "--port", String(port)]);
      check(
        "rs: start resumes stopped supervisor cleanly",
        resumeStart.exitCode === 0 && resumeStart.stdout.includes("Resuming server"),
        resumeStart,
      );
      const resumedStatus = await waitFor(() => {
        const s = readStatus("rs");
        return s && s.state === "running" && s.pid > 0 ? s : null;
      }, 10_000);
      check("rs: status.json back to running after resume", Boolean(resumedStatus), resumedStatus);
      const finalDown = await runCli("rs", ["down"]);
      check(
        "rs: down after resume shuts down cleanly",
        finalDown.exitCode === 0 && !existsSync(join(HOMES.rs, "status.json")),
        finalDown,
      );
    }
  } finally {
    // Safety cleanup in case any step failed mid-way
    if (existsSync(join(HOMES[side], "status.json"))) {
      await runCli(side, ["down"]);
    }
  }
}

// =========================================================================
// 3. `report` (redacted URL via stubbed xdg-open + fallback on opener failure)
// =========================================================================
for (const side of SIDES) {
  writeFileSync(
    join(HOMES[side], "ppm.log"),
    "[2026-12-03T10:00:00.000Z] [INFO] Bearer reportsecret777 https://secret-frog-42.trycloudflare.com/ws\n",
  );

  clearXdgLog();
  const repOk = await runCli(side, ["report"], { PPM_FAKE_XDG_OPEN_EXIT: "0" });
  const urls = readXdgLog();
  const decoded = urls[0] ? decodeURIComponent(urls[0]) : "";
  check(
    `${side}: report opens redacted GitHub issue URL via stub xdg-open`,
    repOk.exitCode === 0 &&
      urls.length === 1 &&
      urls[0].startsWith("https://github.com/hienlh/ppm/issues/new?title=bug%3A%20&body=") &&
      decoded.includes("## Environment") &&
      decoded.includes("Bearer [REDACTED]") &&
      decoded.includes("[tunnel].trycloudflare.com") &&
      !decoded.includes("reportsecret777") &&
      !decoded.includes("secret-frog-42"),
    { exitCode: repOk.exitCode, urlLen: urls[0]?.length, hasEnv: decoded.includes("## Environment") },
  );

  clearXdgLog();
  const repFallback = await runCli(side, ["report"], { PPM_FAKE_XDG_OPEN_EXIT: "1" });
  check(
    `${side}: report prints fallback URL when browser opener fails`,
    repFallback.exitCode === 0 &&
      repFallback.stdout.includes("Could not open browser. Copy this URL:") &&
      repFallback.stdout.includes("https://github.com/hienlh/ppm/issues/new?title=bug%3A%20&body=") &&
      !repFallback.stdout.includes("reportsecret777") &&
      !repFallback.stdout.includes("secret-frog-42"),
    { exitCode: repFallback.exitCode, stdout: repFallback.stdout.slice(0, 300) },
  );
}

// =========================================================================
// 4. `upgrade --check` (paired TS == RS) + scratch binary `upgrade` (Rust)
//    strictly against loopback upgrade-fake-peer.mjs + /scratch/upgrade-stage
// =========================================================================
{
  await setFakePeerState({ npmStatus: 200, npmVersion: "0.26.48", ghAssetPresent: false });
  for (const side of SIDES) {
    const upSame = await runCli(side, ["upgrade", "--check"]);
    check(
      `${side}: upgrade --check reports already on latest for 0.26.48`,
      upSame.exitCode === 0 && upSame.stdout.includes("Already on latest version (v0.26.48)"),
      upSame,
    );
  }

  await setFakePeerState({ npmStatus: 200, npmVersion: "0.26.100", ghAssetPresent: true, ghPayloadVersion: "0.26.100" });
  for (const side of SIDES) {
    const upAvail = await runCli(side, ["upgrade", "--check"]);
    check(
      `${side}: upgrade --check reports available update 0.26.48 -> 0.26.100`,
      upAvail.exitCode === 0 && upAvail.stdout.includes("Update available: v0.26.48 → v0.26.100"),
      upAvail,
    );
  }

  // Exercise full binary+web swap ONLY on the writable scratch copy `/scratch/upgrade-stage/ppm-server`.
  const upApply = await runCli("rs", ["upgrade"], {}, "/scratch/upgrade-stage/ppm-server");
  const swappedBin = readFileSync("/scratch/upgrade-stage/ppm-server", "utf8");
  const swappedWeb = readFileSync("/scratch/upgrade-stage/web/index.html", "utf8");
  check(
    "rs: upgrade swaps scratch binary + web atomically against fake loopback release peer",
    upApply.exitCode === 0 &&
      upApply.stdout.includes("Upgraded to v0.26.100") &&
      swappedBin.includes("fake-upgraded-ppm-0.26.100") &&
      swappedWeb.includes("upgraded-0.26.100"),
    { exitCode: upApply.exitCode, stdout: upApply.stdout, stderr: upApply.stderr, swappedWeb },
  );
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
