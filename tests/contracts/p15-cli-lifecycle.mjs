// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b1) lifecycle commands:
//   1. `init --yes` + `open` (stubbed xdg-open, zero real browser)
//   2. `start`, profile conflict, already-running, mode mismatch, non-default profile guard,
//      `stop` (soft stop), `start` resume, `restart --reason`, paused guard, `down`, stopped `stop`/`restart`
//   3. `report` (redacted GitHub issue URL via stubbed xdg-open + fallback when opener fails)
//   4. `upgrade --check` (both TS & RS) + `upgrade` swap on scratch copy via loopback upgrade-fake-peer.mjs
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// The current version is whatever the Rust binary reports: the runner writes it into the reference's
// package.json (reference-version.sh), so both sides report it. Other versions are placed relative to it.
const VERSION = JSON.parse(readFileSync("/oracle/package.json", "utf8")).version;
const [VERSION_MAJOR, VERSION_MINOR] = VERSION.split(".").map(Number);
const ver = (minorStep, rest) => `${VERSION_MAJOR}.${VERSION_MINOR + minorStep}.${rest}`;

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
    // ppm-rs reads `@hienlh/ppm` itself since NPM_PACKAGE_OWNED is true; naming the same package here keeps the
    // suite reading the fake registry with the flag set back to false, and exercises the scoped name's escaping.
    PPM_RS_TEST_NPM_PACKAGE: "@hienlh/ppm",
    CURL_CA_BUNDLE: process.env.CURL_CA_BUNDLE || "/scratch/upgrade-peer.pem",
    NODE_EXTRA_CA_CERTS: process.env.NODE_EXTRA_CA_CERTS || "/scratch/upgrade-peer.pem",
    HTTPS_PROXY: process.env.HTTPS_PROXY || "http://127.0.0.1:18454",
    https_proxy: process.env.https_proxy || "http://127.0.0.1:18454",
    NO_PROXY: "localhost,127.0.0.1,::1",
    no_proxy: "localhost,127.0.0.1,::1",
    ...extra,
  };
}

async function runCli(side, args, extraEnv = {}, binOverride = null, stdinText = null) {
  const cmd = binOverride
    ? [binOverride, ...args]
    : side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    env: baseEnv(extraEnv),
    stdin: stdinText === null ? "ignore" : "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  if (stdinText !== null) {
    if (stdinText.length > 0) {
      proc.stdin.write(stdinText);
    }
    proc.stdin.end();
  }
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

async function getFakePeerState() {
  const res = await fetch("http://127.0.0.1:18455/state");
  if (!res.ok) throw new Error(`fake peer state GET HTTP ${res.status}`);
  return res.json();
}

async function configGet(side, key, extraEnv = {}) {
  const res = await runCli(side, ["config", "get", key], extraEnv);
  if (res.exitCode !== 0) return null;
  const prefix = `${key} = `;
  for (const line of res.stdout.split("\n")) {
    const trimmed = line.trim();
    if (trimmed.startsWith(prefix)) return trimmed.slice(prefix.length);
  }
  return null;
}

function readRawToken(side, homeDir) {
  const dbPath = join(homeDir, side === "ts" ? "ppm.db" : "ppm-rs.db");
  const db = new Database(dbPath, { readonly: true });
  try {
    if (side === "ts") {
      const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
      return row ? JSON.parse(row.value).token : null;
    }
    const row = db.query("SELECT token FROM auth LIMIT 1").get();
    return row ? row.token : null;
  } finally {
    db.close();
  }
}

// =========================================================================
// 1. `init --yes`, re-init preservation, interactive init, `init --share`, and `open`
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

  // Verify DB holds port, demo-repo, and default Claude AI config written by init
  const dbPath = join(HOMES[side], side === "ts" ? "ppm.db" : "ppm-rs.db");
  const db = new Database(dbPath, { readonly: true });
  try {
    const names = db.query("SELECT name FROM projects").all().map((r) => r.name);
    check(`${side}: init registered demo-repo in projects table`, names.includes("demo-repo"), { names });
  } finally {
    db.close();
  }
  const initAiModel = await configGet(side, "ai.providers.claude.model");
  const initAiTurns = await configGet(side, "ai.providers.claude.max_turns");
  const initAiEffort = await configGet(side, "ai.providers.claude.effort");
  const initAiKeyEnv = await configGet(side, "ai.providers.claude.api_key_env");
  check(
    `${side}: init --yes persists Claude AI config (model=claude-opus-5-6, effort=high, max_turns=100)`,
    initAiModel === "claude-opus-5-6" &&
      initAiEffort === "high" &&
      initAiTurns === "100" &&
      initAiKeyEnv === "ANTHROPIC_API_KEY",
    { initAiModel, initAiEffort, initAiTurns, initAiKeyEnv },
  );

  // Bind loopback host, set custom ai.new_chat_provider_mode, and disable quick tunnel cleanly inside bwrap
  const hostSet = await runCli(side, ["config", "set", "host", "127.0.0.1"]);
  check(`${side}: config set host 127.0.0.1`, hostSet.exitCode === 0, hostSet);
  const modeSet = await runCli(side, ["config", "set", "ai.new_chat_provider_mode", "default"]);
  check(`${side}: config set ai.new_chat_provider_mode default`, modeSet.exitCode === 0, modeSet);
  const tunnelOff = await runCli(side, ["config", "set", "tunnel.enabled", "false"]);
  check(`${side}: config set tunnel.enabled false`, tunnelOff.exitCode === 0, tunnelOff);

  // Declined re-init (no --yes, answering "n") must NOT rotate token, reset port, or alter host
  const declined = await runCli(side, ["init"], {}, null, "n\n");
  const afterDeclineHost = await configGet(side, "host");
  const afterDeclinePort = await configGet(side, "port");
  const afterDeclineTok = readRawToken(side, HOMES[side]);
  check(
    `${side}: declined re-init cancels and preserves token, port, and host`,
    declined.exitCode === 0 &&
      declined.stdout.includes("Cancelled.") &&
      afterDeclineHost === "127.0.0.1" &&
      afterDeclinePort === String(port) &&
      afterDeclineTok === "init-secret-9999",
    {
      exitCode: declined.exitCode,
      host: afterDeclineHost,
      port: afterDeclinePort,
      tokenMatch: afterDeclineTok === "init-secret-9999",
    },
  );

  // Accepted --yes re-init must preserve existing host=127.0.0.1 AND ai.new_chat_provider_mode=default
  const yesReinit = await runCli(side, [
    "init",
    "--yes",
    "--port",
    String(port),
    "--scan",
    "/scratch/repos",
    "--password",
    "init-secret-9999",
  ]);
  const afterYesHost = await configGet(side, "host");
  const afterYesMode = await configGet(side, "ai.new_chat_provider_mode");
  check(
    `${side}: init --yes re-init preserves existing host=127.0.0.1 and ai.new_chat_provider_mode=default`,
    yesReinit.exitCode === 0 && afterYesHost === "127.0.0.1" && afterYesMode === "default",
    { exitCode: yesReinit.exitCode, host: afterYesHost, mode: afterYesMode },
  );

  // `init --yes --share` against loopback fake GitHub proxy (success + failure) on fresh scratch homes
  const shareOkHome = `/scratch/share-ok-${side}`;
  const shareFailHome = `/scratch/share-fail-${side}`;
  rmSync(shareOkHome, { recursive: true, force: true });
  rmSync(shareFailHome, { recursive: true, force: true });
  mkdirSync(shareOkHome, { recursive: true });
  mkdirSync(shareFailHome, { recursive: true });
  const envKey = side === "ts" ? "PPM_HOME" : "PPM_RS_HOME";

  await setFakePeerState({ cloudflaredStatus: 200, cloudflaredHits: 0 });
  const shareOkRes = await runCli(
    side,
    ["init", "--yes", "--share", "--port", String(port), "--scan", "/scratch/repos", "--password", "share-ok-pw"],
    { [envKey]: shareOkHome },
  );
  const cfBin = join(shareOkHome, "bin", "cloudflared");
  const cfExists = existsSync(cfBin);
  const cfBody = cfExists ? readFileSync(cfBin, "utf8") : "";
  const cfExec = cfExists ? (statSync(cfBin).mode & 0o111) !== 0 : false;
  const peerAfterOk = await getFakePeerState();
  check(
    `${side}: init --yes --share installs cloudflared via ensureCloudflared`,
    shareOkRes.exitCode === 0 &&
      shareOkRes.stdout.includes("Installing cloudflared...") &&
      shareOkRes.stdout.includes("cloudflared ready") &&
      shareOkRes.stdout.includes("ppm start --share") &&
      cfExists &&
      cfExec &&
      cfBody.includes("fake-cloudflared-ok") &&
      peerAfterOk.cloudflaredHits >= 1,
    { exitCode: shareOkRes.exitCode, cfExists, cfExec, hits: peerAfterOk.cloudflaredHits, stderr: shareOkRes.stderr },
  );

  await setFakePeerState({ cloudflaredStatus: 500, cloudflaredHits: 0 });
  const shareFailRes = await runCli(
    side,
    ["init", "--yes", "--share", "--port", String(port), "--scan", "/scratch/repos", "--password", "share-fail-pw"],
    { [envKey]: shareFailHome },
  );
  const cfFailBin = join(shareFailHome, "bin", "cloudflared");
  const peerAfterFail = await getFakePeerState();
  check(
    `${side}: init --yes --share fails cleanly and cleans up when download returns 500`,
    shareFailRes.exitCode !== 0 &&
      !existsSync(cfFailBin) &&
      peerAfterFail.cloudflaredHits >= 1 &&
      (shareFailRes.stderr.includes("500") || shareFailRes.stdout.includes("500") || shareFailRes.stderr.includes("Download failed")),
    { exitCode: shareFailRes.exitCode, exists: existsSync(cfFailBin), hits: peerAfterFail.cloudflaredHits, stderr: shareFailRes.stderr },
  );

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

// Rust interactive `init` end-to-end: declined EOF, accepted re-init preserving host + new_chat_provider_mode,
// interactive auth/password, interactive share download, advanced AI selections, and auth=no.
{
  const intHome = "/scratch/rs-init-interactive";
  rmSync(intHome, { recursive: true, force: true });
  mkdirSync(intHome, { recursive: true });
  const env = { PPM_RS_HOME: intHome };

  // Seed initial DB with host=127.0.0.1, port=8591, token=orig-tok-123, new_chat_provider_mode=default
  const seed = await runCli(
    "rs",
    ["init", "--yes", "--port", "8591", "--scan", "/scratch/repos", "--password", "orig-tok-123"],
    env,
  );
  check("rs: interactive test seed init", seed.exitCode === 0, seed);
  await runCli("rs", ["config", "set", "host", "127.0.0.1"], env);
  await runCli("rs", ["config", "set", "ai.new_chat_provider_mode", "default"], env);

  // Closed EOF stdin on configured DB cancels without touching token/port/host
  const eofCancel = await runCli("rs", ["init"], env, null, "");
  check(
    "rs: plain init with closed EOF stdin cancels and preserves token/port/host",
    eofCancel.exitCode === 0 &&
      eofCancel.stdout.includes("Cancelled.") &&
      readRawToken("rs", intHome) === "orig-tok-123" &&
      (await configGet("rs", "host", env)) === "127.0.0.1" &&
      (await configGet("rs", "port", env)) === "8591",
    eofCancel,
  );

  // Interactive accepted re-init with custom auth/password, share=y (downloads via fake peer),
  // and advanced AI (model, effort, max_turns, api_key_env), preserving host + new_chat_provider_mode
  await setFakePeerState({ cloudflaredStatus: 200, cloudflaredHits: 0 });
  const interactiveAnswers = [
    "y",                  // Re-initialize?
    "interactive-box",    // Device name
    "8593",               // Port
    "/scratch/repos",     // Scan dir
    "y",                  // Enable authentication?
    "int-pass-777",       // Access password
    "y",                  // Install cloudflared (--share)?
    "y",                  // Configure advanced AI settings?
    "claude-sonnet-5-5",  // AI model
    "xhigh",              // Thinking effort
    "250",                // Max turns
    "CUSTOM_ANTHROPIC",   // API key env
  ].join("\n") + "\n";
  const intRes = await runCli("rs", ["init"], env, null, interactiveAnswers);
  const intHost = await configGet("rs", "host", env);
  const intPort = await configGet("rs", "port", env);
  const intDev = await configGet("rs", "device_name", env);
  const intAuthEn = await configGet("rs", "auth.enabled", env);
  const intMode = await configGet("rs", "ai.new_chat_provider_mode", env);
  const intModel = await configGet("rs", "ai.providers.claude.model", env);
  const intEffort = await configGet("rs", "ai.providers.claude.effort", env);
  const intTurns = await configGet("rs", "ai.providers.claude.max_turns", env);
  const intKeyEnv = await configGet("rs", "ai.providers.claude.api_key_env", env);
  const intTok = readRawToken("rs", intHome);
  const intCf = join(intHome, "bin", "cloudflared");
  check(
    "rs: interactive re-init persists auth/password/share/advanced-AI and preserves host + new_chat_provider_mode",
    intRes.exitCode === 0 &&
      intRes.stdout.includes("cloudflared ready") &&
      existsSync(intCf) &&
      intHost === "127.0.0.1" &&
      intPort === "8593" &&
      intDev === "interactive-box" &&
      intAuthEn === "true" &&
      intTok === "int-pass-777" &&
      intMode === "default" &&
      intModel === "claude-sonnet-5-5" &&
      intEffort === "xhigh" &&
      intTurns === "250" &&
      intKeyEnv === "CUSTOM_ANTHROPIC",
    {
      exitCode: intRes.exitCode,
      intHost,
      intPort,
      intDev,
      intAuthEn,
      tokOk: intTok === "int-pass-777",
      intMode,
      intModel,
      intEffort,
      intTurns,
      intKeyEnv,
      cfExists: existsSync(intCf),
      stderr: intRes.stderr,
    },
  );

  // Interactive re-init disabling auth (auth=n skips password prompt)
  const noAuthAnswers = ["y", "no-auth-box", "8595", "/scratch/repos", "n", "n", "n"].join("\n") + "\n";
  const noAuthRes = await runCli("rs", ["init"], env, null, noAuthAnswers);
  const noAuthEn = await configGet("rs", "auth.enabled", env);
  const noAuthHost = await configGet("rs", "host", env);
  check(
    "rs: interactive re-init with auth=n disables auth and preserves host",
    noAuthRes.exitCode === 0 &&
      noAuthEn === "false" &&
      noAuthHost === "127.0.0.1" &&
      !noAuthRes.stdout.includes("Access password:"),
    { exitCode: noAuthRes.exitCode, noAuthEn, noAuthHost, stderr: noAuthRes.stderr },
  );
}

// PTY hidden-password checks (real terminal): password must NOT echo before completion,
// and terminal ECHO must be restored on exit (normal completion, cancel after password,
// and Ctrl+C mid-password).
async function runPtyScript(side, args, steps, extraEnv = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const py = `
import json, os, pty, select, subprocess, sys, termios, time

spec = json.loads(sys.argv[1])
cmd = spec["cmd"]
steps = spec["steps"]

master, slave = pty.openpty()
# Start with ECHO explicitly enabled on the PTY slave.
attrs = termios.tcgetattr(slave)
attrs[3] |= termios.ECHO
termios.tcsetattr(slave, termios.TCSANOW, attrs)

def child_setup():
    os.setsid()
    import fcntl
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)

proc = subprocess.Popen(
    cmd,
    stdin=slave,
    stdout=slave,
    stderr=slave,
    close_fds=True,
    preexec_fn=child_setup,
)

buf = ""
snapshots = {}

def drain(timeout):
    global buf
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        rem = max(0.0, end - time.monotonic())
        r, _, _ = select.select([master], [], [], min(rem, 0.05))
        if r:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk.decode("utf-8", "replace")
        elif proc.poll() is not None:
            # Drain any last buffered bytes
            while True:
                r2, _, _ = select.select([master], [], [], 0.02)
                if not r2:
                    break
                try:
                    c2 = os.read(master, 4096)
                except OSError:
                    break
                if not c2:
                    break
                buf += c2.decode("utf-8", "replace")
            break

def wait_for_text(needle, timeout=8.0):
    end = time.monotonic() + timeout
    while needle not in buf and time.monotonic() < end:
        drain(0.05)
        if proc.poll() is not None:
            break
    return needle in buf

matched = []
for step in steps:
    ok = True
    if "wait" in step:
        ok = wait_for_text(step["wait"], step.get("timeout", 8.0))
        matched.append({"wait": step["wait"], "ok": ok})
    if "snapshot" in step:
        snapshots[step["snapshot"]] = buf
    if "delayMs" in step:
        drain(step["delayMs"] / 1000.0)
    if "send" in step:
        os.write(master, step["send"].encode("utf-8"))

# Wait for process exit (bounded)
deadline = time.monotonic() + 8.0
while proc.poll() is None and time.monotonic() < deadline:
    drain(0.05)
if proc.poll() is None:
    proc.kill()
    proc.wait()
drain(0.1)

final_attrs = termios.tcgetattr(slave)
echo_restored = bool(final_attrs[3] & termios.ECHO)
os.close(master)
os.close(slave)

print(json.dumps({
    "returncode": proc.returncode,
    "echoRestored": echo_restored,
    "matched": matched,
    "snapshots": snapshots,
    "output": buf,
}))
`;
  const proc = Bun.spawn(["/usr/bin/python3", "-c", py, JSON.stringify({ cmd, steps })], {
    env: baseEnv(extraEnv),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  if (exitCode !== 0) {
    return { error: `python3 exit ${exitCode}: ${stderr}`, output: "", snapshots: {}, matched: [], echoRestored: false, returncode: -1 };
  }
  const parsed = JSON.parse(stdout.trim());
  parsed.output = stripAnsi(parsed.output);
  for (const k of Object.keys(parsed.snapshots || {})) {
    parsed.snapshots[k] = stripAnsi(parsed.snapshots[k]);
  }
  return parsed;
}

for (const side of SIDES) {
  const envKey = side === "ts" ? "PPM_HOME" : "PPM_RS_HOME";

  // 1. Cancel via Ctrl+C AFTER typing password (at the --share prompt): password never shown, ECHO restored.
  const cancelHome = `/scratch/pty-cancel-${side}`;
  rmSync(cancelHome, { recursive: true, force: true });
  mkdirSync(cancelHome, { recursive: true });
  const cancelRes = await runPtyScript(
    side,
    ["init", "--port", "8597", "--scan", "/scratch/repos", "--auth"],
    [
      { wait: "Device name", send: "pty-cancel-box\r" },
      { wait: "Set access password", send: "pty-hidden-secret-1\r" },
      { wait: "Install cloudflared", snapshot: "beforeCancel", send: "\x03" },
    ],
    { [envKey]: cancelHome },
  );
  const cancelDbPath = join(cancelHome, side === "ts" ? "ppm.db" : "ppm-rs.db");
  const savedTok = existsSync(cancelDbPath) ? readRawToken(side, cancelHome) : null;
  check(
    `${side}: PTY cancel after password hides secret pre-completion and restores ECHO`,
    !cancelRes.error &&
      cancelRes.matched.every((m) => m.ok) &&
      !cancelRes.output.includes("pty-hidden-secret-1") &&
      cancelRes.echoRestored === true &&
      cancelRes.returncode !== 0 &&
      savedTok !== "pty-hidden-secret-1" &&
      (side === "ts" || !existsSync(cancelDbPath)),
    {
      error: cancelRes.error,
      matched: cancelRes.matched,
      leaked: cancelRes.output.includes("pty-hidden-secret-1"),
      echoRestored: cancelRes.echoRestored,
      returncode: cancelRes.returncode,
      savedTok: savedTok === "pty-hidden-secret-1",
      dbExists: existsSync(cancelDbPath),
    },
  );

  // 2. Cancel via Ctrl+C MID-PASSWORD (before pressing Enter): password never shown, ECHO restored.
  const midHome = `/scratch/pty-mid-${side}`;
  rmSync(midHome, { recursive: true, force: true });
  mkdirSync(midHome, { recursive: true });
  const midRes = await runPtyScript(
    side,
    ["init", "--port", "8597", "--scan", "/scratch/repos", "--auth"],
    [
      { wait: "Device name", send: "pty-mid-box\r" },
      { wait: "Set access password", send: "pty-mid-secret-2" },
      { delayMs: 80, send: "\x03" },
    ],
    { [envKey]: midHome },
  );
  check(
    `${side}: PTY Ctrl+C mid-password hides typed chars and restores ECHO`,
    !midRes.error &&
      midRes.matched.every((m) => m.ok) &&
      !midRes.output.includes("pty-mid-secret-2") &&
      midRes.echoRestored === true &&
      midRes.returncode !== 0,
    {
      error: midRes.error,
      matched: midRes.matched,
      leaked: midRes.output.includes("pty-mid-secret-2"),
      echoRestored: midRes.echoRestored,
      returncode: midRes.returncode,
    },
  );
}

// 3. Rust PTY full completion: password hidden before completion, shown in final summary & saved, ECHO restored.
{
  const ptyDoneHome = "/scratch/pty-done-rs";
  rmSync(ptyDoneHome, { recursive: true, force: true });
  mkdirSync(ptyDoneHome, { recursive: true });
  const doneRes = await runPtyScript(
    "rs",
    ["init", "--port", "8599", "--scan", "/scratch/repos", "--auth"],
    [
      { wait: "Device name", send: "pty-done-box\r" },
      { wait: "Set access password", send: "pty-complete-secret-3\r" },
      { wait: "Install cloudflared", snapshot: "preCompletion", send: "n\r" },
      { wait: "Configure advanced AI", send: "n\r" },
    ],
    { PPM_RS_HOME: ptyDoneHome },
  );
  const pre = doneRes.snapshots?.preCompletion ?? "";
  check(
    "rs: PTY full init hides password pre-completion, persists token, and restores ECHO",
    !doneRes.error &&
      doneRes.matched.every((m) => m.ok) &&
      doneRes.returncode === 0 &&
      doneRes.echoRestored === true &&
      !pre.includes("pty-complete-secret-3") &&
      doneRes.output.includes("Access password: pty-complete-secret-3") &&
      readRawToken("rs", ptyDoneHome) === "pty-complete-secret-3",
    {
      error: doneRes.error,
      matched: doneRes.matched,
      returncode: doneRes.returncode,
      echoRestored: doneRes.echoRestored,
      leakedPre: pre.includes("pty-complete-secret-3"),
      tokOk: readRawToken("rs", ptyDoneHome) === "pty-complete-secret-3",
    },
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
  await setFakePeerState({ npmStatus: 200, npmVersion: VERSION, releasePresent: false });
  for (const side of SIDES) {
    const upSame = await runCli(side, ["upgrade", "--check"]);
    check(
      `${side}: upgrade --check reports already on latest for ${VERSION}`,
      upSame.exitCode === 0 &&
        // TS b22b8718 has no update channel; Rust follows local/test (76b70b9d1), which names it.
        upSame.stdout.includes(
          side === "ts"
            ? `Already on latest version (v${VERSION})`
            : `Already on the newest stable version (v${VERSION})`,
        ),
      upSame,
    );
  }

  await setFakePeerState({ npmStatus: 200, npmVersion: ver(1, "100"), releasePresent: true, releaseVersion: ver(1, "100") });
  for (const side of SIDES) {
    const upAvail = await runCli(side, ["upgrade", "--check"]);
    check(
      `${side}: upgrade --check reports available update ${VERSION} -> ${ver(1, "100")}`,
      upAvail.exitCode === 0 &&
        upAvail.stdout.includes(
          side === "ts"
            ? `Update available: v${VERSION} → v${ver(1, "100")}`
            : `Update available on the stable channel: v${VERSION} → v${ver(1, "100")}`,
        ),
      upAvail,
    );
  }

  // Rust follows local/test (76b70b9d1): `update_channel` of the command's own database picks the
  // channel the check names. A `--profile`d command reads its own database, not the default one.
  await runCli("rs", ["config", "set", "update_channel", "beta"]);
  const upBeta = await runCli("rs", ["upgrade", "--check"]);
  const upBetaDev = await runCli("rs", ["--profile", "dev", "upgrade", "--check"]);
  await runCli("rs", ["config", "set", "update_channel", "stable"]);
  check(
    "rs: upgrade --check names the channel of the command's own database",
    upBeta.exitCode === 0 &&
      upBeta.stdout.includes(`Update available on the beta channel: v${VERSION} → v${ver(1, "100")}`) &&
      upBetaDev.exitCode === 0 &&
      upBetaDev.stdout.includes(`Update available on the stable channel: v${VERSION} → v${ver(1, "100")}`),
    { upBeta, upBetaDev },
  );

  // The main package published and this machine's platform package not yet (the window seen at 0.28.0-beta.3): Rust
  // offers nothing until it resolves and says why (ops/upgrade_offer.rs). Rust only; the TS reference has no such check.
  await setFakePeerState({ npmVersion: ver(1, "101"), platformPublished: false });
  const upWindow = await runCli("rs", ["upgrade", "--check"]);
  await setFakePeerState({ npmVersion: ver(1, "100"), platformPublished: true });
  check(
    "rs: upgrade --check offers nothing while the platform package is not on npm yet, and says why",
    upWindow.exitCode === 0 &&
      upWindow.stdout.includes(`Already on the newest stable version (v${VERSION})`) &&
      upWindow.stdout.includes(`v${ver(1, "101")} is not offered on this machine yet: `) &&
      upWindow.stdout.includes(`@${ver(1, "101")} is not on the registry yet`),
    upWindow,
  );

  // Exercise full binary+web swap ONLY on the writable scratch copy `/scratch/upgrade-stage/ppm-server`.
  const upApply = await runCli("rs", ["upgrade"], {}, "/scratch/upgrade-stage/ppm-server");
  const swappedBin = readFileSync("/scratch/upgrade-stage/ppm-server", "utf8");
  const swappedWeb = readFileSync("/scratch/upgrade-stage/web/index.html", "utf8");
  check(
    "rs: upgrade swaps scratch binary + web atomically against fake loopback release peer",
    upApply.exitCode === 0 &&
      upApply.stdout.includes(`Upgraded to v${ver(1, "100")}`) &&
      swappedBin.includes(`fake-upgraded-ppm-${ver(1, "100")}`) &&
      swappedWeb.includes(`upgraded-${ver(1, "100")}`),
    { exitCode: upApply.exitCode, stdout: upApply.stdout, stderr: upApply.stderr, swappedWeb },
  );
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
