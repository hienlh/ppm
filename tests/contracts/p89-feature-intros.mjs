#!/usr/bin/env bun
// Paired contract test: "PPM has new features" (ppm/89 Batch 1a; TS 62d8b6e2b, main 677f457df group A).
//   - a new install (no chat ever) is asked nothing: the first GET /api/feature-intros gives every feature its recommended
//     answer, `via: "install"`, and lists them as NEW in Settings with their answers;
//   - an install with a chat is asked everything, and nothing is written by the read;
//   - POST /api/feature-intros/answers (the one screen's Save) and /skip (its "Later"): validation, registry order,
//     what changed, what each feature's setting holds afterwards, a late repeat changing nothing;
//   - `tunnelRunning` in the named-tunnel status;
//   - GET /api/speech/tts/status answers as TS's on a fresh home (ppm/89 H1).
// TS also asks "voice-replies-2026-12" (Batch 3 ports it); it is left out of every comparison, as are the next-step box's
// two questions, which only ppm-rs asks (ppm/155, docs/deviations.md), and its `next_step` tool switch.
// Each scenario uses homes of its own; between runs the scratch databases are edited directly.

import { Database } from "bun:sqlite";
import { spawn } from "node:child_process";
import { mkdirSync } from "node:fs";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8531);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8533);
const TS_HOME = process.env.PPM_HOME || "/scratch/reference";
const RS_HOME = process.env.PPM_RS_HOME || "/scratch/rust";
// Ids one side has and the other does not: voice replies are not ported; the next-step box, Learning (ppm/154,
// phases B and D) and find_references (ppm/245) are ppm-rs only. An id this build does not have yet filters nothing.
const NOT_PORTED = new Set(["voice-replies-2026-12", "next-step-box-2026-12", "next-step-fallback-2026-12", "learning-2026-12",
  "learning-daily-card-2026-12", "learning-auto-save-2026-12", "learning-unused-archive-2026-12",
  "find-references-2026-12"]);
const RUST_ONLY_TOOLS = ["next_step"];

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
function canon(v) {
  if (v === null || typeof v !== "object") return v;
  if (Array.isArray(v)) return v.map(canon);
  return Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]));
}
const deepEq = (a, b) => JSON.stringify(canon(a)) === JSON.stringify(canon(b));
/** Timestamps differ between two servers; everything else must not. */
const noTimes = (v) => {
  if (Array.isArray(v)) return v.map(noTimes);
  if (v && typeof v === "object") {
    return Object.fromEntries(
      Object.entries(v)
        .filter(([k]) => !NOT_PORTED.has(k))
        .map(([k, x]) => [k, k === "answeredAt" || k === "lastSkipAt" ? "<time>" : noTimes(x)]),
    );
  }
  return v;
};
const withoutNotPorted = (list) => list.filter((x) => !NOT_PORTED.has(typeof x === "string" ? x : x?.id));

async function waitHealth(port, label) {
  for (let i = 0; i < 150; i++) {
    try {
      if ((await fetch("http://127.0.0.1:" + port + "/api/health")).ok) return;
    } catch {}
    await Bun.sleep(100);
  }
  throw new Error(label + " failed to become healthy on port " + port);
}

let scenario = "";
const home = (side) => (side === "ts" ? TS_HOME : RS_HOME) + "/" + scenario;
const dbPath = (side) => home(side) + (side === "ts" ? "/ppm.db" : "/ppm-rs.db");
const table = (side) => (side === "ts" ? "config" : "settings");
const port = (side) => (side === "ts" ? TS_PORT : RS_PORT);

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
function stored(side, key) {
  const db = new Database(dbPath(side), { readonly: true });
  try {
    const row = db.query("SELECT value FROM " + table(side) + " WHERE key = ?").get(key);
    return row ? JSON.parse(row.value) : null;
  } finally {
    db.close();
  }
}
function seedChat(side) {
  const db = new Database(dbPath(side));
  try {
    if (side === "ts") db.run("INSERT INTO session_metadata(session_id, project_name, project_path) VALUES('c1', 'p', '/x')");
    else db.run("INSERT INTO chat_sessions(id, project, title, created) VALUES('c1', NULL, 't', '2026-12-09')");
  } finally {
    db.close();
  }
}

async function call(side, method, path, body) {
  const headers = { Authorization: "Bearer " + readToken(side) };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const r = await fetch("http://127.0.0.1:" + port(side) + path, {
    method,
    headers,
    body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
  });
  let json = null;
  try {
    json = await r.json();
  } catch {}
  return { status: r.status, json };
}

function startServer(side) {
  mkdirSync(home(side), { recursive: true });
  const cmd = side === "ts" ? ["/tools/bun", "src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"] : ["/tools/ppm-server"];
  const env = { ...process.env, ...(side === "ts" ? { PPM_HOME: home("ts") } : { PPM_RS_HOME: home("rs"), PPM_RS_PORT: String(RS_PORT) }) };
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
const running = {};
async function startBoth(name) {
  scenario = name;
  running.ts = startServer("ts");
  running.rs = startServer("rs");
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);
}
async function stopBoth() {
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
  running.ts = running.rs = null;
}

/** One request on both servers; the status and the body (minus times and the unported voice-replies entry) must match. */
async function same(label, method, path, body, shape = (d) => d) {
  const ts = await call("ts", method, path, body);
  const rs = await call("rs", method, path, body);
  check(label + ": status TS == RS", ts.status === rs.status, "ts=" + ts.status + " rs=" + rs.status);
  const a = noTimes(shape(ts.json));
  const b = noTimes(shape(rs.json));
  check(label + ": body TS == RS", deepEq(a, b), "ts=" + JSON.stringify(a) + " rs=" + JSON.stringify(b));
  return { ts, rs };
}

const viewShape = (j) =>
  j && {
    ...j,
    data: j.data && {
      pending: withoutNotPorted(j.data.pending ?? []),
      isExistingUser: j.data.isExistingUser,
      newInSettings: withoutNotPorted(j.data.newInSettings ?? []),
      newInSettingsAnswers: j.data.newInSettingsAnswers,
    },
  };
/** What each feature's switch holds, read from the running server's database (read-only). */
const FIELDS = [
  ["voice_message", "enabled"],
  ["voice_message", "self_learning"],
  ["web_browser", "enabled"],
  ["clawbot", "card_desk"],
  ["agent_org", "enabled"],
  ["assistant", "settings_tools"],
  ["assistant", "permission_mode"],
  ["smart_approvals", "enabled"],
  ["remembered_approvals", "enabled"],
  ["ui_prefs", "gutterChanges"],
];
function compareStored(label) {
  for (const [key, field] of FIELDS) {
    const a = stored("ts", key)?.[field] ?? null;
    const b = stored("rs", key)?.[field] ?? null;
    check(label + ": " + key + "." + field + " TS == RS", a === b, "ts=" + JSON.stringify(a) + " rs=" + JSON.stringify(b));
  }
  const ta = stored("ts", "ai")?.ppm_tools ?? null;
  const rsTools = stored("rs", "ai")?.ppm_tools ?? null;
  const tb = rsTools && Object.fromEntries(Object.entries(rsTools).filter(([t]) => !RUST_ONLY_TOOLS.includes(t)));
  check(label + ": ai.ppm_tools TS == RS", deepEq(ta, tb), "ts=" + JSON.stringify(ta) + " rs=" + JSON.stringify(tb));
}

try {
  // 1. A new install.
  await startBoth("new");
  const first = await same("new install: first read", "GET", "/api/feature-intros", undefined, viewShape);
  check("new install: nothing is asked", withoutNotPorted(first.ts.json.data.pending).length === 0, JSON.stringify(first.ts.json.data.pending));
  check("new install: every feature is NEW in Settings", first.ts.json.data.newInSettings.length >= 15);
  await same("new install: second read", "GET", "/api/feature-intros", undefined, viewShape);
  compareStored("new install");
  const tunnel = await same("named tunnel status", "GET", "/api/tunnel/named/status", undefined, (j) => ({ tunnelRunning: j?.data?.tunnelRunning }));
  check("named tunnel status: tunnelRunning is false", tunnel.rs.json?.data?.tunnelRunning === false);
  const tts = await call("rs", "GET", "/api/speech/tts/status");
  const ttsTs = await call("ts", "GET", "/api/speech/tts/status");
  // `settings.enabled` is left out: TS settles the voice-replies question on a new install, which ppm/89 H3 ports.
  // `settings.engine` is ppm-rs only (ppm/156: which voice reads, the browser's by default); checked on its own below.
  const ttsSame = (d) => d && { supported: d.supported, installed: d.installed, modelId: d.modelId, downloadBytes: d.downloadBytes, license: d.license, licenseAccepted: d.licenseAccepted, job: d.job, voices: d.voices, restrictions: d.restrictions, settings: { ...d.settings, enabled: undefined, engine: undefined } };
  check("tts status: RS reads with the browser's voice on a fresh home (ppm/156)", tts.json?.data?.settings?.engine === "browser", JSON.stringify(tts.json?.data?.settings));
  check(
    "tts status: RS answers as TS on a fresh home",
    tts.status === ttsTs.status && deepEq(ttsSame(tts.json?.data), ttsSame(ttsTs.json?.data)),
    "ts=" + JSON.stringify(ttsSame(ttsTs.json?.data)) + " rs=" + JSON.stringify(ttsSame(tts.json?.data)),
  );
  check(
    "tts status: RS has every key TS has",
    Object.keys(ttsTs.json?.data ?? {}).every((k) => k in (tts.json?.data ?? {})),
    "ts=" + Object.keys(ttsTs.json?.data ?? {}) + " rs=" + Object.keys(tts.json?.data ?? {}),
  );
  await stopBoth();

  // 2. An install with a chat: asked everything; Save and Later.
  await startBoth("used");
  await stopBoth();
  for (const side of ["ts", "rs"]) seedChat(side);
  await startBoth("used");
  const asked = await same("in use: first read", "GET", "/api/feature-intros", undefined, viewShape);
  check("in use: the screen has questions", withoutNotPorted(asked.ts.json.data.pending).length >= 10);
  check("in use: isExistingUser", asked.ts.json.data.isExistingUser === true);
  check("in use: no NEW marks", asked.ts.json.data.newInSettings.length === 0);

  await same("answers: no body", "POST", "/api/feature-intros/answers", "");
  await same("answers: empty object", "POST", "/api/feature-intros/answers", { answers: {} });
  await same("answers: not an object", "POST", "/api/feature-intros/answers", { answers: ["on"] });
  await same("answers: a bad value", "POST", "/api/feature-intros/answers", { answers: { "session-tools-2026-11": "maybe" } });
  await same("answers: unknown id writes nothing", "POST", "/api/feature-intros/answers", {
    answers: { "session-tools-2026-11": "on", "nope-2026-11": "on" },
  });
  await same("read after refused answers", "GET", "/api/feature-intros", undefined, viewShape);

  const save = {
    answers: {
      "voice-self-learning-2026-11": "on",
      "session-tools-2026-11": "on",
      "voice-messages-2026-11": "on",
      "web-browser-2026-11": "off",
      "agent-org-2026-11": "on",
      "ppm-memory-2026-11": "off",
      "editor-gutter-changes-2026-11": "on",
      "assistant-settings-tools-2026-11": "on",
    },
  };
  const saved = await same("answers: Save choices", "POST", "/api/feature-intros/answers", save, (j) => j && { ...j, data: j.data && { changed: j.data.changed, states: j.data.states } });
  check(
    "answers: Save changed every id, in registry order",
    saved.ts.json.data.changed.length === Object.keys(save.answers).length && saved.ts.json.data.changed[0] === "session-tools-2026-11",
  );
  compareStored("after Save");
  await same("answers: the same Save again changes nothing", "POST", "/api/feature-intros/answers", save, (j) => j && { ...j, data: j.data && { changed: j.data.changed } });

  const later = ["session-schedules-2026-11", "script-schedule-proposals-2026-11", "chat-mode-tool-2026-11"];
  await same("skip: no body", "POST", "/api/feature-intros/skip", "");
  await same("skip: empty list", "POST", "/api/feature-intros/skip", { ids: [] });
  await same("skip: not strings", "POST", "/api/feature-intros/skip", { ids: [1] });
  await same("skip: unknown id", "POST", "/api/feature-intros/skip", { ids: [later[0], "nope-2026-11"] });
  const skipped = await same("skip: Later", "POST", "/api/feature-intros/skip", { ids: later }, (j) =>
    j && { ...j, data: j.data && { changed: j.data.changed, states: Object.fromEntries(Object.entries(j.data.states).filter(([id]) => later.includes(id))) } },
  );
  check("skip: every feature skipped once", skipped.ts.json.data.changed.length === later.length);
  await same("skip: a second Later inside the window counts nothing", "POST", "/api/feature-intros/skip", { ids: later }, (j) => j && { ...j, data: j.data && { changed: j.data.changed } });
  await same("read after Save and Later", "GET", "/api/feature-intros", undefined, viewShape);
  compareStored("after Later");
} catch (err) {
  failed++;
  console.error("UNCAUGHT:", err);
  if (running.ts) console.error("TS LOGS:\n", running.ts.getLogs().slice(-3000));
  if (running.rs) console.error("RS LOGS:\n", running.rs.getLogs().slice(-3000));
} finally {
  await stopBoth();
}

console.log("SUMMARY passed=" + passed + " failed=" + failed);
process.exit(failed === 0 ? 0 : 1);
