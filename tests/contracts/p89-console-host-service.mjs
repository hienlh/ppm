#!/usr/bin/env bun
// Paired contract test: `/api/console-host` against a stand-in Console Host service (ppm/89 G2; TS 62d8b6e2b
// `console-host-pipes.ts`, `console-host-control-client.ts`, `console-host-status.ts`).
// Both servers are pointed at one stand-in control pipe (a Unix socket) through PPM_CONSOLE_HOST_TEST_PIPES, which TS
// honours only in a test run from source (NODE_ENV=test) and ppm-rs only in a contract-tests build. The stand-in
// answers each command from a table the scenario sets; what it was asked is compared too.
//   - no pipe: absent / "the service is not running";
//   - the documented hello + status, reduced field by field; wrong types and sizes dropped; the address and the
//     tunnel's name checked; an older service's two-door lockout;
//   - refusals, a silent service (timeout), an answer that is not an object, one over 64 KB, an empty one;
//   - off: done, refused, silent; copied-files and restart-machine off Windows.

import { Database } from "bun:sqlite";
import { spawn } from "node:child_process";
import { mkdirSync, rmSync } from "node:fs";
import net from "node:net";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8551);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8553);
const PPM = { ts: process.env.PPM_HOME || "/scratch/reference", rs: process.env.PPM_RS_HOME || "/scratch/rust" };
const PREFIX = "/scratch/console-host";
const CONTROL = PREFIX + "-control";
const port = (side) => (side === "ts" ? TS_PORT : RS_PORT);

let passed = 0;
let failed = 0;
function check(name, ok, detail = "") {
  if (ok) {
    passed++;
    console.log("PASS " + name);
  } else {
    failed++;
    console.error("FAIL " + name + (detail ? ": " + detail : ""));
  }
}
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// ---- the stand-in service

/** cmd → answer line (string), or null to never answer. */
let answers = {};
let asked = [];
let standIn = null;
function startStandIn() {
  rmSync(CONTROL, { force: true });
  standIn = net.createServer((c) => {
    let buf = "";
    c.on("data", (d) => {
      buf += d.toString();
      const nl = buf.indexOf("\n");
      if (nl < 0) return;
      let cmd = "";
      try {
        cmd = JSON.parse(buf.slice(0, nl)).cmd;
      } catch {}
      asked.push(cmd);
      const a = answers[cmd];
      if (a === null) return;
      c.end(`${a === undefined ? '{"error":"unknown"}' : a}\n`);
    });
    c.on("error", () => {});
  });
  return new Promise((r) => standIn.listen(CONTROL, r));
}
function stopStandIn() {
  return new Promise((r) => (standIn ? standIn.close(() => r()) : r())).then(() => {
    standIn = null;
    rmSync(CONTROL, { force: true });
  });
}

// ---- the two servers

function readToken(side) {
  const db = new Database(PPM[side] + (side === "ts" ? "/ppm.db" : "/ppm-rs.db"), { readonly: true });
  try {
    if (side === "rs") return db.query("SELECT token FROM auth LIMIT 1").get()?.token;
    const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
    return row ? JSON.parse(row.value).token : "";
  } finally {
    db.close();
  }
}
async function call(side, method, path, body) {
  const headers = { Authorization: "Bearer " + readToken(side) };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    headers.Origin = "http://127.0.0.1:" + port(side);
  }
  const r = await fetch("http://127.0.0.1:" + port(side) + path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  let json = null;
  try {
    json = await r.json();
  } catch {}
  return { status: r.status, json };
}
/** One request on each server in turn; status, body and what the stand-in was asked must match. */
async function both(label, method, path, body) {
  asked = [];
  const ts = await call("ts", method, path, body);
  const tsAsked = asked;
  asked = [];
  const rs = await call("rs", method, path, body);
  const rsAsked = asked;
  check(label + ": status TS == RS", ts.status === rs.status, "ts=" + ts.status + " rs=" + rs.status);
  check(label + ": body TS == RS", same(ts.json, rs.json), "ts=" + JSON.stringify(ts.json) + " rs=" + JSON.stringify(rs.json));
  check(label + ": service asked TS == RS", same(tsAsked, rsAsked), "ts=" + JSON.stringify(tsAsked) + " rs=" + JSON.stringify(rsAsked));
  return { ts, rs };
}

async function waitHealth(p, label) {
  for (let i = 0; i < 150; i++) {
    try {
      if ((await fetch("http://127.0.0.1:" + p + "/api/health")).ok) return;
    } catch {}
    await Bun.sleep(100);
  }
  throw new Error(label + " failed to become healthy on port " + p);
}
function startServer(side) {
  mkdirSync(PPM[side], { recursive: true });
  const cmd = side === "ts" ? ["/tools/bun", "src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"] : ["/tools/ppm-server"];
  const env = {
    ...process.env,
    PPM_CONSOLE_HOST_TEST_PIPES: PREFIX,
    ...(side === "ts" ? { PPM_HOME: PPM.ts, NODE_ENV: "test" } : { PPM_RS_HOME: PPM.rs, PPM_RS_PORT: String(RS_PORT) }),
  };
  const proc = spawn(cmd[0], cmd.slice(1), { cwd: "/oracle", env, stdio: ["ignore", "pipe", "pipe"] });
  let logs = "";
  proc.stdout.on("data", (d) => (logs += d.toString()));
  proc.stderr.on("data", (d) => (logs += d.toString()));
  return { proc, getLogs: () => logs };
}
async function stopServer(s) {
  if (!s) return;
  try {
    s.proc.kill("SIGTERM");
  } catch {}
  for (let i = 0; i < 60; i++) {
    if (s.proc.exitCode !== null || s.proc.signalCode !== null) return;
    await Bun.sleep(50);
  }
  try {
    s.proc.kill("SIGKILL");
  } catch {}
  await Bun.sleep(200);
}

const HELLO = { ok: true, coreVersion: "1.0.0", uiVersion: "1.0.2", protocolVersion: 1, minProtocol: 1, relay: true };
const STATUS = {
  ok: true, mode: "real", expiresAt: null, runEndsAt: null,
  direct: { listening: true, url: "https://hien-pc.tail1.ts.net:8444" },
  relay: { enabled: true, pipe: "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\ppm-console-host-relay" },
  session: { path: "relay", since: 1764572400000 },
  tunnel: { hostname: "PC.Example.com", rights: "full" },
  lockout: { direct: false, relay: false, tunnel: false },
  passkeys: { direct: 1, relay: 2, tunnel: 0 },
};
const j = (v) => JSON.stringify(v);

const running = {};
try {
  running.ts = startServer("ts");
  running.rs = startServer("rs");
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);

  await both("no pipe: status", "GET", "/api/console-host/status");
  await both("no pipe: off", "POST", "/api/console-host/off", {});

  await startStandIn();
  answers = { hello: j(HELLO), status: j(STATUS), off: j({ ok: true }) };
  const on = await both("the documented answers", "GET", "/api/console-host/status");
  check("the documented answers: service on", on.rs.json?.data?.service === "on", JSON.stringify(on.rs.json));

  answers = { hello: j({ ...HELLO, uiVersion: null, relay: false }), status: j({ ok: true, session: null, tunnel: null, direct: { listening: false, url: null }, lockout: { direct: true, relay: false } }) };
  await both("an older service: nulls, two-door lockout, relay from hello", "GET", "/api/console-host/status");

  answers = {
    hello: j({ ok: true, coreVersion: 7, uiVersion: "x".repeat(65), protocolVersion: 1.5, relay: "yes" }),
    status: j({ ok: true, mode: "forever", relay: { enabled: "yes" }, session: { path: "elsewhere", since: 1 }, lockout: { direct: 1, relay: true }, expiresAt: -5, tunnel: { hostname: "evil.com/x", rights: "user" } }),
  };
  await both("wrong types and sizes dropped", "GET", "/api/console-host/status");

  answers = { hello: j({ ok: true, coreVersion: "é".repeat(64), protocolVersion: 1.0 }), status: j({ ok: true, expiresAt: 9007199254740991, session: { path: "direct", since: 0 }, tunnel: { hostname: "a.b.c.example", rights: "user" } }) };
  await both("edge values kept", "GET", "/api/console-host/status");

  for (const [label, url] of [
    ["origin with a slash", "https://hien-pc.tail1.ts.net:8444/"],
    ["origin on 443", "https://HIEN-PC.example:443"],
    ["origin with a path", "https://evil.example/path"],
    ["origin over http", "http://hien-pc.tail1.ts.net:8444"],
    ["origin with credentials", "https://u:p@host:8444"],
    ["origin with a query", "https://a.example/?x=1"],
    ["origin with an empty query and hash", "https://a.example/?#"],
    ["not a URL", "javascript:alert(1)"],
  ]) {
    answers = { hello: j(HELLO), status: j({ ok: true, direct: { listening: true, url } }) };
    await both("address: " + label, "GET", "/api/console-host/status");
  }

  answers = { hello: j({ ok: false, error: "<b>anything</b>" }) };
  await both("hello refused", "GET", "/api/console-host/status");
  answers = { hello: j(HELLO), status: j({ ok: false }) };
  await both("status refused", "GET", "/api/console-host/status");
  answers = { hello: "[1,2]" };
  await both("hello not an object", "GET", "/api/console-host/status");
  answers = { hello: j(HELLO), status: "not json" };
  await both("status not JSON", "GET", "/api/console-host/status");
  answers = { hello: "" };
  await both("an empty answer line", "GET", "/api/console-host/status");
  answers = { hello: j({ ok: true, pad: "a".repeat(70_000) }) };
  await both("an answer over 64 KB", "GET", "/api/console-host/status");
  answers = { hello: null };
  await both("a silent service", "GET", "/api/console-host/status");

  answers = { off: j({ ok: true }) };
  await both("off", "POST", "/api/console-host/off", {});
  answers = { off: j({ ok: false, error: "no" }) };
  await both("off refused", "POST", "/api/console-host/off", {});
  answers = { off: null };
  await both("off, silent service", "POST", "/api/console-host/off", {});

  await both("copied files off Windows", "GET", "/api/console-host/copied-files");
  await both("restart off Windows", "POST", "/api/console-host/restart-machine", { confirm: true });

  await stopStandIn();
  await both("the service gone again", "GET", "/api/console-host/status");
} catch (err) {
  failed++;
  console.error("UNCAUGHT:", err);
  if (running.ts) console.error("TS LOGS:\n", running.ts.getLogs().slice(-3000));
  if (running.rs) console.error("RS LOGS:\n", running.rs.getLogs().slice(-3000));
} finally {
  await stopStandIn();
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
}

console.log("SUMMARY passed=" + passed + " failed=" + failed);
process.exit(failed === 0 ? 0 : 1);
