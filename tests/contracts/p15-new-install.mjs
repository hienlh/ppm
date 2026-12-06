#!/usr/bin/env bun
// Paired contract test: what a new install starts with (P2, TS 19a4587b0; reference 62e0cb35c, ppm/29).
//   - Claude's default mode is Smart (`acceptEdits`);
//   - Smart approvals and remembered approvals are on, so neither feature question is open;
//   - a default provider with no entry (`default_provider: "codex"`) is given one in Smart when the server
//     loads its config (`sanitizeConfig`), never the Bypass entry Codex's own registration writes;
//   - the new install keeps both switches across a restart (TS before 62e0cb35c forgot them there:
//     `createDefault()` set them in memory only; docs/deviations.md, resolved);
//   - an install that already answered keeps its answer across a restart.
// Both servers start on empty homes; between restarts the scratch databases are edited directly.

import { Database } from "bun:sqlite";
import { spawn } from "node:child_process";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8531);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8533);
const TS_HOME = process.env.PPM_HOME || "/scratch/reference";
const RS_HOME = process.env.PPM_RS_HOME || "/scratch/rust";

let passed = 0;
let failed = 0;
function check(name, ok, detail = "") {
  if (ok) {
    passed++;
    console.log(`PASS ${name}`);
  } else {
    failed++;
    console.error(`FAIL ${name}${detail ? `: ${detail}` : ""}`);
  }
}
function canon(v) {
  if (v === null || typeof v !== "object") return v;
  if (Array.isArray(v)) return v.map(canon);
  return Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]));
}
const deepEq = (a, b) => JSON.stringify(canon(a)) === JSON.stringify(canon(b));

async function waitHealth(port, label) {
  for (let i = 0; i < 150; i++) {
    try {
      if ((await fetch(`http://127.0.0.1:${port}/api/health`)).ok) return;
    } catch {}
    await Bun.sleep(100);
  }
  throw new Error(`${label} failed to become healthy on port ${port}`);
}

const dbPath = (side) => (side === "ts" ? `${TS_HOME}/ppm.db` : `${RS_HOME}/ppm-rs.db`);
const table = (side) => (side === "ts" ? "config" : "settings");

function readToken(side) {
  const db = new Database(dbPath(side), { readonly: true });
  try {
    if (side === "rs") return db.query("SELECT token FROM auth LIMIT 1").get()?.token;
    const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
    return row ? JSON.parse(row.value).token : "";
  } finally {
    db.close();
  }
}

/** Reads one stored key of a stopped server's database, edits it, and writes it back (null deletes it). */
function editStored(side, key, edit) {
  const db = new Database(dbPath(side));
  try {
    const row = db.query(`SELECT value FROM ${table(side)} WHERE key = ?`).get(key);
    const next = edit(row ? JSON.parse(row.value) : null);
    if (next === null) db.run(`DELETE FROM ${table(side)} WHERE key = ?`, [key]);
    else db.run(`INSERT INTO ${table(side)}(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value`, [key, JSON.stringify(next)]);
  } finally {
    db.close();
  }
}

async function api(port, token, path) {
  const r = await fetch(`http://127.0.0.1:${port}${path}`, { headers: { Authorization: `Bearer ${token}` } });
  let json = null;
  try { json = await r.json(); } catch {}
  return { status: r.status, json };
}

function startServer(side) {
  const cmd = side === "ts" ? ["/tools/bun", "src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"] : ["/tools/ppm-server"];
  const env = { ...process.env, ...(side === "ts" ? { PPM_HOME: TS_HOME } : { PPM_RS_HOME: RS_HOME, PPM_RS_PORT: String(RS_PORT) }) };
  const proc = spawn(cmd[0], cmd.slice(1), { cwd: "/oracle", env, stdio: ["ignore", "pipe", "pipe"] });
  let logs = "";
  proc.stdout.on("data", (d) => (logs += d.toString()));
  proc.stderr.on("data", (d) => (logs += d.toString()));
  return { proc, getLogs: () => logs };
}

async function stopServer(s) {
  if (!s) return;
  try { s.proc.kill("SIGTERM"); } catch {}
  for (let i = 0; i < 60; i++) {
    if (s.proc.exitCode !== null || s.proc.signalCode !== null) return;
    await Bun.sleep(50);
  }
  try { s.proc.kill("SIGKILL"); } catch {}
  await Bun.sleep(200);
}

const port = (side) => (side === "ts" ? TS_PORT : RS_PORT);
const INTROS = ["smart-approvals-2026-11", "remembered-approvals-2026-11"];

/** What both servers are compared on: the AI providers' modes, the two switches and the two questions. */
async function observe(side) {
  const token = readToken(side);
  const ai = (await api(port(side), token, "/api/settings/ai")).json?.data ?? null;
  const rules = (await api(port(side), token, "/api/approval-rules")).json?.data ?? null;
  const intros = (await api(port(side), token, "/api/feature-intros")).json?.data ?? null;
  const pending = (intros?.pending ?? []).map((intro) => intro?.id).filter((id) => INTROS.includes(id)).sort();
  return {
    defaultProvider: ai?.default_provider ?? null,
    modes: Object.fromEntries(Object.entries(ai?.providers ?? {}).map(([id, p]) => [id, p?.permission_mode ?? null])),
    codex: ai?.providers?.codex ?? null,
    remembered: rules?.enabled ?? null,
    smart: storedEnabled(side, "smart_approvals"),
    pending,
  };
}

/**
 * A switch's stored `enabled`, read from the running server's database (read-only). No route of either server
 * answers `smart_approvals`; the stored row is what a restart reads back (TS from 62e0cb35c loads every key of
 * `PpmConfig`), and a TS before it never wrote the new install's row at all.
 */
function storedEnabled(side, key) {
  const db = new Database(dbPath(side), { readonly: true });
  try {
    const row = db.query(`SELECT value FROM ${table(side)} WHERE key = ?`).get(key);
    return row ? (JSON.parse(row.value)?.enabled ?? null) : null;
  } finally {
    db.close();
  }
}

const running = {};
async function startBoth() {
  running.ts = startServer("ts");
  running.rs = startServer("rs");
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);
}
async function stopBoth() {
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
  running.ts = running.rs = null;
}
async function compare(label, keys, expect) {
  const seen = { ts: await observe("ts"), rs: await observe("rs") };
  for (const key of keys) {
    check(`${label}: ${key} TS == RS`, deepEq(seen.ts[key], seen.rs[key]), `ts=${JSON.stringify(seen.ts[key])} rs=${JSON.stringify(seen.rs[key])}`);
  }
  for (const [name, ok] of Object.entries(expect(seen.ts))) check(`${label}: TS ${name}`, ok, JSON.stringify(seen.ts));
  console.log(`${label}: ts=${JSON.stringify(seen.ts)} rs=${JSON.stringify(seen.rs)}`);
  return seen;
}

try {
  // 1. A new install.
  await startBoth();
  await compare("new install", ["defaultProvider", "modes", "remembered", "pending"], (ts) => ({
    "Claude starts in Smart": ts.modes.claude === "acceptEdits",
    "remembered approvals are on": ts.remembered === true,
    "neither question is open": ts.pending.length === 0,
  }));
  await stopBoth();

  // 2. The default provider is set to Codex with no entry of its own; the next load gives it one, in Smart.
  for (const side of ["ts", "rs"]) {
    editStored(side, "ai", (ai) => {
      const next = { ...(ai ?? {}), default_provider: "codex" };
      if (next.providers) delete next.providers.codex;
      return next;
    });
  }
  await startBoth();
  // Both store the new install's switches with it (TS from 62e0cb35c), so they survive the restart.
  await compare("default provider codex", ["defaultProvider", "modes", "codex", "remembered", "smart", "pending"], (ts) => ({
    "Codex's entry is Smart": ts.codex?.permission_mode === "acceptEdits",
    "Claude's stays Smart": ts.modes.claude === "acceptEdits",
    "remembered approvals stay on across the restart": ts.remembered === true,
    "Smart approvals stay on across the restart": ts.smart === true,
    "neither question is open": ts.pending.length === 0,
  }));
  await stopBoth();

  // 3. An install that already answered keeps its answers.
  for (const side of ["ts", "rs"]) {
    editStored(side, "smart_approvals", () => ({ enabled: false }));
    editStored(side, "remembered_approvals", () => ({ enabled: false }));
  }
  await startBoth();
  await compare("existing install", ["remembered", "codex", "pending"], (ts) => ({
    "remembered approvals stay off": ts.remembered === false,
  }));
} catch (err) {
  failed++;
  console.error("UNCAUGHT:", err);
  if (running.ts) console.error("TS LOGS:\n", running.ts.getLogs().slice(-3000));
  if (running.rs) console.error("RS LOGS:\n", running.rs.getLogs().slice(-3000));
} finally {
  await stopBoth();
}

console.log(`SUMMARY passed=${passed} failed=${failed}`);
process.exit(failed === 0 ? 0 : 1);
