/**
 * Rust PPM's Console Host side against the real Console Host binary in its developer mode (no
 * service, no SYSTEM, input printed instead of injected), on Windows. Run with Bun:
 *
 *   PPM_RS_EXE=<ppm.exe built with --features console-host-test-pipes> \
 *   PPM_CONSOLE_HOST_DEV_BIN=<a copy of ppm-console-host.exe> bun tests/e2e/console-host-relay-rust-e2e.mjs
 *
 * Nothing here touches the installed PPMConsoleHost service or the live PPM: the scratch server has its
 * own PPM_RS_HOME/HOME and port, the relay goes to the developer-mode binary's own pipe, the control
 * pipe is a stand-in this script serves. Optional `PPM_CH_REAL_STATUS=1` adds one read-only look at the
 * installed service (`GET /api/console-host/status` and `ppm console-host status`: hello + status,
 * never off, never a relay session). Every process started here is stopped by its own PID.
 *
 * Checks:
 *   1. status and off reach the control pipe (a stand-in on a real Windows named pipe) and come back reduced;
 *   2. the relay: no token, no relay; a relay `hello` gets the service's `challenge` through PPM unchanged;
 *      a `hello` claiming the direct door is refused by the service; a second viewer takes the relay over (4000);
 *   3. PUT /files lands in Downloads under its own name (the file is removed afterwards), copied-files answers,
 *      restart-machine refuses an AI chat, a script with no Origin, and a missing confirmation (never confirmed);
 *   4. with the server-process check forced on, a pipe not served by the PPMConsoleHost service is refused:
 *      status says so and the relay closes 1008;
 *   5. (PPM_CH_REAL_STATUS=1) the installed service passes the server-process check and reports `on`.
 */
import { spawn, spawnSync } from "node:child_process";
import { connect, createServer } from "node:net";
import { mkdtempSync, mkdirSync, copyFileSync, readFileSync, unlinkSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const exe = process.env.PPM_RS_EXE;
const devBin = process.env.PPM_CONSOLE_HOST_DEV_BIN;
if (process.platform !== "win32" || !exe || !devBin) throw new Error("Windows only; set PPM_RS_EXE and PPM_CONSOLE_HOST_DEV_BIN");

const results = [];
const pass = (name) => { results.push(name); console.log(`PASS ${name}`); };
function check(cond, what) { if (!cond) throw new Error(`check failed: ${what}`); }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const freePort = () => new Promise((done) => {
  const s = createServer();
  s.listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => done(p)); });
});

const sandbox = mkdtempSync(join(tmpdir(), "ppm-ch-rs-"));
const home = join(sandbox, "home"), data = join(home, ".ppm-rs"), state = join(sandbox, "state"), bin = join(sandbox, "bin");
for (const d of [home, data, state, bin]) mkdirSync(d, { recursive: true });
// A copy, so nothing holds the installed binary open while the test runs.
const devCopy = join(bin, "ppm-console-host.exe");
copyFileSync(devBin, devCopy);
const pipePrefix = String.raw`\\.\pipe\ppm-e2e-ch-rs-` + process.pid;
const devPort = await freePort(), apiPort = await freePort();
const started = [];

// ---- the stand-in control pipe ----------------------------------------------------------------
const asked = [];
const answers = {
  hello: { ok: true, coreVersion: "9.9.9", uiVersion: "9.9.8", protocolVersion: 1, minProtocol: 1, relay: true },
  status: {
    ok: true, mode: "real", expiresAt: null, runEndsAt: null,
    direct: { listening: true, url: "https://e2e-pc.tail0.ts.net:8444" },
    relay: { enabled: true, pipe: `${pipePrefix}-relay` }, session: null,
    tunnel: null, lockout: { direct: false, relay: false, tunnel: false },
  },
  off: { ok: true },
};
const control = createServer((c) => {
  let buf = "";
  c.on("data", (d) => {
    buf += d.toString();
    const nl = buf.indexOf("\n");
    if (nl < 0) return;
    const cmd = JSON.parse(buf.slice(0, nl)).cmd;
    asked.push(cmd);
    c.end(`${JSON.stringify(answers[cmd] ?? { ok: false, error: "unknown" })}\n`);
  });
  c.on("error", () => {});
});
await new Promise((r) => control.listen(`${pipePrefix}-control`, r));

// ---- the service, developer mode --------------------------------------------------------------
const service = spawn(devCopy, ["dev", "--state", state, "--port", String(devPort), "--pipe", `${pipePrefix}-relay`], { windowsHide: true });
started.push(service);
const serviceEvents = [];
const ready = new Promise((resolve) => {
  let buf = "";
  service.stdout.on("data", (chunk) => {
    buf += chunk.toString();
    let nl;
    while ((nl = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (!line) continue;
      try { const e = JSON.parse(line); serviceEvents.push(e); if (e.event === "ready") resolve(e); } catch { /* not JSON */ }
    }
  });
});
service.stderr.on("data", () => {});

// ---- the Rust scratch server ------------------------------------------------------------------
function scratchEnv(extra) {
  const env = { ...process.env };
  for (const k of Object.keys(env)) {
    if (/^(PPM_|ANTHROPIC|CLAUDE|CODEX_)/.test(k)) delete env[k];
  }
  return { ...env, PPM_RS_HOME: data, PPM_HOME: data, HOME: home, ...extra };
}
let token = null;
let serverOut = "";
async function startServer(extra) {
  const p = spawn(exe, ["__serve__", String(apiPort), "127.0.0.1"], { env: scratchEnv(extra), windowsHide: true });
  started.push(p);
  const grab = (d) => {
    serverOut += d.toString();
    const m = /Access password: (\w+)/.exec(serverOut);
    if (m && !token) token = m[1];
  };
  p.stdout.on("data", grab);
  p.stderr.on("data", grab);
  for (let i = 0; i < 240; i++) {
    try {
      if ((await fetch(`http://127.0.0.1:${apiPort}/api/health`)).ok) {
        // `__serve__` prints no password: read the token the scratch database was given (read-only,
        // the scratch folder only).
        if (!token) {
          const { Database } = await import("bun:sqlite");
          const db = new Database(join(data, "ppm-rs.db"), { readonly: true });
          token = db.query("SELECT token FROM auth").get()?.token ?? null;
          db.close();
        }
        return p;
      }
    } catch { /* not yet */ }
    await sleep(250);
  }
  throw new Error("the scratch server did not answer /api/health");
}
/** Child processes of `pid` right now (the server's own helpers), to stop by exact PID with it. */
function childPids(pid) {
  const r = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command",
    `Get-CimInstance Win32_Process -Filter 'ParentProcessId=${pid}' | ForEach-Object { $_.ProcessId }`], { encoding: "utf8", windowsHide: true });
  return (r.stdout ?? "").split(/\s+/).map(Number).filter((n) => n > 0);
}
const portOpen = (port) => new Promise((resolve) => {
  const s = connect({ host: "127.0.0.1", port });
  s.once("connect", () => { s.destroy(); resolve(true); });
  s.once("error", () => resolve(false));
});
async function stopServer(p) {
  if (p.exitCode !== null) return;
  const children = childPids(p.pid);
  p.kill();
  await Promise.race([new Promise((r) => p.once("exit", r)), sleep(5_000)]);
  for (const c of children) {
    try { process.kill(c); console.log(`stopped the server's child pid ${c}`); } catch { /* already gone */ }
  }
  for (let i = 0; i < 75 && (await portOpen(apiPort)); i++) await sleep(200);
}
const api = (path, init = {}) => fetch(`http://127.0.0.1:${apiPort}${path}`, {
  ...init, headers: { Authorization: `Bearer ${token}`, ...(init.headers ?? {}) },
});
const sameOrigin = { Origin: `http://127.0.0.1:${apiPort}` };

function relay(q) {
  return new Promise((resolve) => {
    const ws = new WebSocket(`ws://127.0.0.1:${apiPort}/ws/console-host-relay${q}`);
    ws.binaryType = "arraybuffer";
    const frames = [];
    let closedResolve;
    const closed = new Promise((r) => { closedResolve = r; });
    ws.onmessage = (e) => {
      const b = new Uint8Array(e.data);
      let json = null;
      if (b[0] === 0x01) { try { json = JSON.parse(new TextDecoder().decode(b.subarray(1))); } catch { /* not JSON */ } }
      frames.push({ kind: b[0], json, bytes: b.length });
    };
    ws.onclose = (e) => closedResolve({ code: e.code, reason: e.reason });
    ws.onopen = () => resolve({ ws, frames, opened: true, closed });
    ws.onerror = () => resolve({ ws, frames, opened: false, closed });
  });
}
const b64url = (b) => Buffer.from(b).toString("base64url");
async function hello(path) {
  const kp = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", kp.publicKey));
  const body = new TextEncoder().encode(JSON.stringify({ t: "hello", v: 1, path, clientEph: b64url(raw) }));
  const frame = new Uint8Array(1 + body.length);
  frame[0] = 0x01;
  frame.set(body, 1);
  return frame;
}
const until = async (cond, ms) => {
  for (const t = Date.now(); !cond(); await sleep(20)) if (Date.now() - t > ms) return false;
  return true;
};

let failed = false;
let server = null;
try {
  const r = await Promise.race([ready, sleep(15_000).then(() => null)]);
  check(r, "the developer-mode service printed its ready line");
  check(r.pipe === `${pipePrefix}-relay`, `service relay pipe ${String(r.pipe)}`);
  pass("the Console Host binary is up in developer mode on its own pipe");

  server = await startServer({ PPM_CONSOLE_HOST_TEST_PIPES: pipePrefix });
  check(token, "the scratch database has a token");
  pass(`scratch Rust PPM up on 127.0.0.1:${apiPort} (pid ${server.pid})`);

  // 1. status and off through the control pipe.
  const st = await (await api("/api/console-host/status")).json();
  check(st.ok && st.data.supported === true && st.data.service === "on", `status ${JSON.stringify(st.data)}`);
  check(st.data.coreVersion === "9.9.9" && st.data.relayEnabled === true && st.data.directOrigin === "https://e2e-pc.tail0.ts.net:8444", "reduced fields");
  check(st.data.lockout?.tunnel === false && st.data.paths?.counts, "lockout and opening counters");
  pass("GET /api/console-host/status reads hello + status from a real Windows named pipe");
  const offCross = await api("/api/console-host/off", { method: "POST", headers: { Origin: "https://evil.example" } });
  check(offCross.status === 403, `cross-origin off ${offCross.status}`);
  const off = await api("/api/console-host/off", { method: "POST", headers: sameOrigin });
  check(off.status === 200 && (await off.json()).data.off === true, `off ${off.status}`);
  check(asked.join(",") === "hello,status,off", `the stand-in was asked ${asked.join(",")}`);
  pass("POST /api/console-host/off reaches the control pipe; a foreign Origin is refused");

  // 2. the relay.
  const noToken = await relay("");
  check(!noToken.opened, "no token, no relay");
  pass("without PPM's token the relay does not open");
  const a = await relay(`?token=${token}`);
  check(a.opened, "relay opened with the token");
  a.ws.send(await hello("relay"));
  check(await until(() => a.frames.length > 0, 5_000), "an answer through the relay");
  const ch = a.frames[0];
  check(ch.kind === 0x01 && ch.json?.t === "challenge", `first answer ${JSON.stringify(ch.json)}`);
  check(Buffer.from(String(ch.json.nonce), "base64url").length === 32, "32-byte nonce");
  check(ch.json.rpId === null && ch.json.origin === null, "no rpId/origin on the relay");
  pass(`relay hello → the service's challenge, unchanged through Rust PPM (${ch.bytes} bytes)`);
  const b = await relay(`?token=${token}`);
  check(b.opened, "second viewer opened");
  const firstClose = await Promise.race([a.closed, sleep(5_000).then(() => null)]);
  check(firstClose?.code === 4000, `first viewer closed ${JSON.stringify(firstClose)}`);
  pass("a second viewer takes the relay over; the first is closed 4000 (replaced)");
  b.ws.send(await hello("direct"));
  const bClose = await Promise.race([b.closed, sleep(8_000).then(() => null)]);
  check(bClose, "the service ended a hello claiming the other door");
  check(!b.frames.some((f) => f.json?.t === "challenge"), "no challenge for the wrong door");
  const bye = b.frames.find((f) => f.json?.t === "bye");
  pass(`a hello claiming the direct door is refused by the service through PPM (${bye ? `bye ${bye.json.reason}` : "closed"}, close ${bClose.code})`);

  // 3. files and restart.
  const name = `ppm-e2e-${process.pid}-${Date.now()}.txt`;
  const put = await api(`/api/console-host/files?name=${encodeURIComponent(name)}`, { method: "PUT", headers: sameOrigin, body: "sent through the relay e2e" });
  const putBody = await put.json();
  check(put.status === 201 && putBody.data?.size === 26, `PUT /files ${put.status} ${JSON.stringify(putBody)}`);
  const saved = putBody.data.path;
  check(saved.endsWith(`\\${name}`) && readFileSync(saved, "utf8") === "sent through the relay e2e", "the file is in Downloads under its own name");
  unlinkSync(saved);
  check(!existsSync(saved), "test file removed");
  pass("PUT /api/console-host/files streams into Downloads (test file removed)");
  const copied = await (await api("/api/console-host/copied-files")).json();
  check(copied.ok && copied.data.supported === true && Array.isArray(copied.data.files), `copied-files ${copied.data?.error ?? ""}`);
  pass(`GET /api/console-host/copied-files reads the clipboard's file list (${copied.data.files.length} file(s), names not printed)`);
  const restartAi = await api("/api/console-host/restart-machine", { method: "POST", headers: { ...sameOrigin, "X-PPM-AI-Chat": "1", "Content-Type": "application/json" }, body: "{\"confirm\":true}" });
  const restartScript = await api("/api/console-host/restart-machine", { method: "POST", headers: { "Content-Type": "application/json" }, body: "{\"confirm\":true}" });
  const restartUnconfirmed = await api("/api/console-host/restart-machine", { method: "POST", headers: { ...sameOrigin, "Content-Type": "application/json" }, body: "{\"confirm\":false}" });
  check(restartAi.status === 403 && restartScript.status === 403 && restartUnconfirmed.status === 400, `restart refusals ${restartAi.status} ${restartScript.status} ${restartUnconfirmed.status}`);
  pass("restart-machine refuses an AI chat, a script with no Origin, and a missing confirmation (never confirmed here)");

  // 4. the server-process check, forced on for the stand-in pipes.
  await stopServer(server);
  server = await startServer({ PPM_CONSOLE_HOST_TEST_PIPES: pipePrefix, PPM_CONSOLE_HOST_TEST_CHECK_SERVER: "1" });
  const refused = await (await api("/api/console-host/status")).json();
  check(refused.data.service === "error" && /refused to use the pipe: the pipe is served by process \d+, which is not the PPMConsoleHost service/.test(refused.data.error ?? ""), `status ${JSON.stringify(refused.data)}`);
  const c = await relay(`?token=${token}`);
  check(c.opened, "relay socket opened");
  const cClose = await Promise.race([c.closed, sleep(8_000).then(() => null)]);
  check(cClose?.code === 1008, `relay to an impostor closed ${JSON.stringify(cClose)}`);
  check(asked.length === 3, `the impostor control pipe was never asked anything (${asked.join(",")})`);
  pass(`a pipe not served by the PPMConsoleHost service is refused: status error, relay closed 1008 ("${cClose.reason}")`);
  await stopServer(server);
  server = null;

  // 5. the installed service, read-only.
  if (process.env.PPM_CH_REAL_STATUS === "1") {
    server = await startServer({});
    const real = await (await api("/api/console-host/status")).json();
    const s = real.data;
    console.log(`installed service: service=${s.service} core=${s.coreVersion ?? "?"} ui=${s.uiVersion ?? "?"} relay=${s.relayEnabled} directListening=${s.directListening} session=${s.session ? s.session.path : "none"}${s.error ? ` error=${s.error}` : ""}`);
    check(s.supported === true && s.service === "on", "the installed service answers and passes the server-process check");
    pass("GET /api/console-host/status against the installed PPMConsoleHost service: on (hello + status only)");
    // The scratch database's configured port is 8080, which another program may hold; a CLI then refuses
    // to write past a listener it cannot verify. Point it at this test's port (through the running
    // scratch server), so once that server stops the CLI finds nothing and asks the service itself.
    const runCli = (args) => new Promise((resolve) => {
      const p = spawn(exe, args, { env: scratchEnv({}), windowsHide: true });
      started.push(p);
      let out = "", err = "";
      p.stdout.on("data", (d) => { out += d; });
      p.stderr.on("data", (d) => { err += d; });
      p.on("exit", (code) => resolve({ code, out, err }));
    });
    const setPort = await runCli(["config", "set", "port", String(apiPort)]);
    check(setPort.code === 0, `config set port: ${setPort.err.trim()}`);
    await stopServer(server);
    server = null;
    const cli = await new Promise((resolve) => {
      const p = spawn(exe, ["console-host", "status", "--json"], { env: scratchEnv({}), windowsHide: true });
      started.push(p);
      let out = "", err = "";
      p.stdout.on("data", (d) => { out += d; });
      p.stderr.on("data", (d) => { err += d; });
      p.on("exit", (code) => resolve({ code, out, err }));
    });
    let parsed;
    if (!cli.out.trim()) {
      const who = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command",
        `Get-NetTCPConnection -LocalPort ${apiPort} -ErrorAction SilentlyContinue | ForEach-Object { $p = Get-CimInstance Win32_Process -Filter "ProcessId=$($_.OwningProcess)"; '{0} {1} pid={2} {3} parent={4}' -f $_.State, $_.LocalAddress, $_.OwningProcess, $p.Name, $p.ParentProcessId }`], { encoding: "utf8", windowsHide: true });
      console.log(`port ${apiPort} now:\n${who.stdout}`);
    }
    try { parsed = JSON.parse(cli.out); } catch { throw new Error(`CLI printed no JSON (exit ${cli.code}): ${cli.err.trim()}`); }
    check(cli.code === 0 && parsed.service === "on" && /asked the service directly/.test(cli.err), `CLI ${cli.code} ${parsed.service} ${cli.err.trim()}`);
    pass("`ppm console-host status` with no PPM running asks the installed service directly: on");
  }

  const errors = serviceEvents.filter((e) => e.event === "error");
  console.log(`developer-mode service events: ${serviceEvents.length} (${errors.length} error)`);
} catch (e) {
  failed = true;
  console.error("FAIL", e);
  console.log(`server log tail:\n${serverOut.replace(/(Access password: )\w+/g, "$1[redacted]").slice(-3000)}`);
} finally {
  control.close();
  try { service.stdin.write("quit\n"); service.stdin.end(); } catch { /* gone */ }
  await sleep(1_000);
  for (const p of started) {
    if (p.exitCode === null && p.signalCode === null) {
      p.kill();
      console.log(`stopped pid ${p.pid}`);
    }
  }
  console.log(`${results.length} checks passed${failed ? ", FAILED" : ""}`);
  console.log(`sandbox: ${sandbox}`);
  process.exit(failed ? 1 : 0);
}
