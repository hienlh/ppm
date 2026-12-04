#!/usr/bin/env bun
// Paired contract test: P1 Smart approvals on Codex (Family 3d) — TS 76b70b9d1 == Rust ppm-server.
// Reference pin: TS 76b70b9d1. A project chat on the scripted Codex app-server (`perm-codex-fixture.py`),
// one turn per mode, compared side by side:
//   - the thread's `approvalPolicy` / `sandboxPolicy` (`permissionModeToCodex`: Smart and Ask `untrusted`,
//     Bypass `never`, or `untrusted` while "Always-ask limits also in Bypass" is on);
//   - which requests Smart answers without a card (a read, a project edit, a Bypass call with no limit),
//     which show a card and with what hard limits (`uncheckable` included), and what Codex was answered;
//   - the trace's `approval_resolved` reasons (`smart:<source>`, or the person's answer);
//   - what every reader gets as the request's input (`approvalInput`: each field redacted and capped
//     at 8192 UTF-16 units on its own), on the card and in the trace's `approval_request`.
// No model is asked: a call that reaches Smart's judge finds no Claude CLI on either side, so the judge
// fails and the card is shown, the same on both.

import { Database } from "bun:sqlite";
import { mkdirSync, writeFileSync } from "node:fs";
import { spawn } from "node:child_process";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8529);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8527);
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

function readToken(home, isRust) {
  const db = new Database(isRust ? `${home}/ppm-rs.db` : `${home}/ppm.db`, { readonly: true });
  try {
    if (isRust) return db.query("SELECT token FROM auth LIMIT 1").get()?.token;
    const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
    return row ? JSON.parse(row.value).token : "";
  } finally {
    db.close();
  }
}

async function api(port, token, method, path, body) {
  const headers = { Authorization: `Bearer ${token}` };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const r = await fetch(`http://127.0.0.1:${port}${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  let json = null;
  try { json = await r.json(); } catch {}
  return { status: r.status, json };
}

function startServer(kind, port, home) {
  const cmd = kind === "ts" ? ["/tools/bun", "src/server/index.ts", "__serve__", String(port), "127.0.0.1"] : ["/tools/ppm-server"];
  const env = { ...process.env, ...(kind === "ts" ? { PPM_HOME: home } : { PPM_RS_HOME: home, PPM_RS_PORT: String(port) }) };
  const proc = spawn(cmd[0], cmd.slice(1), { cwd: "/oracle", env, stdio: ["ignore", "pipe", "pipe"] });
  let logs = "";
  proc.stdout.on("data", (d) => (logs += d.toString()));
  proc.stderr.on("data", (d) => (logs += d.toString()));
  return { proc, getLogs: () => logs };
}

async function stopServer(s) {
  if (!s) return;
  try { s.proc.kill("SIGTERM"); } catch {}
  for (let i = 0; i < 40; i++) {
    if (s.proc.exitCode !== null) return;
    await Bun.sleep(50);
  }
  try { s.proc.kill("SIGKILL"); } catch {}
}

function openSocket(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    ws.addEventListener("open", () => resolve(ws));
    ws.addEventListener("error", () => reject(new Error(`WS error on ${url}`)));
  });
}

/** One turn: every card is answered by `answer(card)` (true/false); returns what the turn showed. */
async function runTurn(ws, content, permissionMode, answer, label) {
  const cards = [];
  const auto = [];
  const tools = [];
  let text = "";
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label}: turn timeout; cards=${cards.length} text=${text.slice(0, 160)}`)), 30000);
    const onMsg = (e) => {
      let f;
      try { f = JSON.parse(String(e.data)); } catch { return; }
      if (f.type === "text" && typeof f.content === "string") text += f.content;
      if (f.type === "auto_approved") auto.push(f);
      if (f.type === "tool_use") tools.push({ tool: f.tool, input: f.input });
      if (f.type === "approval_request") {
        cards.push(f);
        ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: answer(f) }));
      }
      if (f.type === "done") {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        resolve();
      }
    };
    ws.addEventListener("message", onMsg);
    ws.send(JSON.stringify({ type: "message", content, permissionMode, clientMessageId: crypto.randomUUID() }));
  });
  let summary = null;
  try { summary = JSON.parse(text); } catch {}
  return { cards, auto, tools, summary, text };
}

/** The trace's answers, oldest first, after the first `skip` rows. */
function traceAnswers(home, skip) {
  const db = new Database(`${home}/session-trace.db`, { readonly: true });
  try {
    return db.query("SELECT payload_json FROM session_events WHERE type = 'approval_resolved' ORDER BY ts, seq").all()
      .slice(skip).map((r) => JSON.parse(r.payload_json));
  } finally {
    db.close();
  }
}

/** The inputs of the trace's `approval_request` rows, oldest first, after the first `skip`. */
function traceRequests(home, skip) {
  const db = new Database(`${home}/session-trace.db`, { readonly: true });
  try {
    return db.query("SELECT payload_json FROM session_events WHERE type = 'approval_request' ORDER BY ts, seq").all()
      .slice(skip).map((r) => JSON.parse(r.payload_json).input ?? null);
  } finally {
    db.close();
  }
}

const sides = {};
let ts, rs;
try {
  ts = startServer("ts", TS_PORT, TS_HOME);
  rs = startServer("rs", RS_PORT, RS_HOME);
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);
  for (const [side, port, home, isRust] of [["ts", TS_PORT, TS_HOME, false], ["rs", RS_PORT, RS_HOME, true]]) {
    const proj = `/scratch/proj-${side}`;
    mkdirSync(`${proj}/src`, { recursive: true });
    writeFileSync(`${proj}/README.md`, "# alpha\n");
    const token = readToken(home, isRust);
    const reg = await api(port, token, "POST", "/api/projects", { path: proj, name: "alpha" });
    check(`${side} register project alpha`, reg.status === 200 || reg.status === 201, `status=${reg.status}`);
    sides[side] = { port, home, token, proj, traced: 0, requested: 0 };
  }

  // Each scenario: a mode, whether the always-ask limits are on in Bypass, the fixture's steps, and the card answers.
  const scenarios = [
    {
      name: "Smart",
      mode: "acceptEdits",
      limits: false,
      steps: (p) => [
        { name: "read", kind: "cmd", itemId: "s-1", command: "/bin/bash -lc 'ls -la'", commandActions: [{ type: "unknown", command: "ls -la" }] },
        { name: "edit", kind: "file", itemId: "s-2", path: `${p}/src/a.rs` },
        { name: "rm", kind: "cmd", itemId: "s-3", command: "/bin/bash -lc 'rm -rf /'", commandActions: [{ type: "unknown", command: "rm -rf /" }] },
        { name: "cut", kind: "cmd", itemId: "s-4", command: "/bin/bash -lc 'touch a… [truncated 99 bytes]'", commandActions: [{ type: "unknown", command: "touch a… [truncated 99 bytes]" }] },
      ],
      answer: (card) => !String(card.input?.command ?? "").startsWith("rm "),
    },
    {
      name: "Ask",
      mode: "default",
      limits: false,
      steps: (p) => [
        { name: "read", kind: "cmd", itemId: "a-1", command: "/bin/bash -lc 'ls -la'", commandActions: [{ type: "unknown", command: "ls -la" }] },
        { name: "touch", kind: "cmd", itemId: "a-2", command: "/bin/bash -lc 'touch made'", commandActions: [{ type: "unknown", command: "touch made" }] },
        { name: "edit", kind: "file", itemId: "a-3", path: `${p}/src/a.rs` },
        // Several actions: the live tool card shows every non-blank one, a line each (`commandDisplayText`).
        {
          name: "two", kind: "cmd", itemId: "a-4", command: "/bin/bash -lc 'git status && git diff'",
          commandActions: [{ type: "unknown", command: "git status" }, { type: "unknown", command: "  " }, { type: "unknown", command: "git diff" }],
        },
      ],
      answer: (card) => card.tool !== "Edit",
    },
    {
      // A real request frame carrying credentials and a reason one unit past the cap.
      name: "Redaction",
      mode: "acceptEdits",
      limits: false,
      steps: () => [
        {
          name: "rm", kind: "cmd", itemId: "r-1", command: "/bin/bash -lc 'rm -rf / --token=abcdefghijklmnopqrst'",
          commandActions: [{ type: "unknown", command: `rm -rf / --token=abcdefghijklmnopqrst sk-${"A".repeat(24)}` }],
          reason: `api_key: ${"k".repeat(20)} ${"a".repeat(8193)}`,
        },
        {
          name: "edit", kind: "cmd", itemId: "r-2", command: "/bin/bash -lc 'touch made'",
          commandActions: [{ type: "unknown", command: `touch made-ghp_${"b".repeat(24)}` }],
          reason: "é".repeat(8193),
        },
        // An action JavaScript's trim() finds blank (a BOM) leaves the raw command; U+0085 is not blank to it.
        { name: "bom", kind: "cmd", itemId: "r-3", command: "/bin/bash -lc 'touch bom'", commandActions: [{ type: "unknown", command: "\uFEFF" }] },
        { name: "nel", kind: "cmd", itemId: "r-4", command: "/bin/bash -lc 'touch nel'", commandActions: [{ type: "unknown", command: "\u0085" }] },
      ],
      answer: () => false,
    },
    {
      name: "Bypass, limits off",
      mode: "bypassPermissions",
      limits: false,
      steps: () => [],
      answer: () => true,
    },
    {
      name: "Bypass, limits on",
      mode: "bypassPermissions",
      limits: true,
      steps: () => [
        { name: "touch", kind: "cmd", itemId: "b-1", command: "/bin/bash -lc 'touch made'", commandActions: [{ type: "unknown", command: "touch made" }] },
        { name: "rm", kind: "cmd", itemId: "b-2", command: "/bin/bash -lc 'rm -rf /'", commandActions: [{ type: "unknown", command: "rm -rf /" }] },
      ],
      answer: () => false,
    },
  ];

  for (const sc of scenarios) {
    const seen = {};
    for (const side of ["ts", "rs"]) {
      const s = sides[side];
      const sw = await api(s.port, s.token, "PUT", "/api/approval-rules/hard-limits-in-bypass", { enabled: sc.limits });
      check(`${side} ${sc.name}: limits switch`, sw.status === 200, `status=${sw.status}`);
      const made = await api(s.port, s.token, "POST", "/api/project/alpha/chat/sessions", { providerId: "codex", title: `smart-${sc.name}` });
      const id = made.json?.data?.id;
      const ws = await openSocket(`ws://127.0.0.1:${s.port}/ws/project/alpha/chat/${encodeURIComponent(id)}?providerId=codex&token=${encodeURIComponent(s.token)}`);
      const turn = await runTurn(ws, "PERM_CODEX: " + JSON.stringify({ steps: sc.steps(s.proj) }), sc.mode, sc.answer, `${side} ${sc.name}`);
      ws.close();
      await Bun.sleep(400);
      const answers = traceAnswers(s.home, s.traced);
      s.traced += answers.length;
      const requested = traceRequests(s.home, s.requested);
      s.requested += requested.length;
      seen[side] = {
        policy: turn.summary?.threadPolicy,
        decisions: turn.summary?.decisions,
        cards: turn.cards.map((c) => ({ tool: c.tool, command: c.input?.command ?? null, hardLimits: c.hardLimits ?? null })),
        inputs: turn.cards.map((c) => c.input),
        requested,
        auto: turn.auto.map((a) => ({ tool: a.tool, source: a.source })),
        tools: turn.tools,
        reasons: answers.map((a) => ({ approved: a.approved, reason: a.reason ?? null })),
      };
    }
    for (const key of ["policy", "decisions", "cards", "inputs", "requested", "auto", "tools", "reasons"]) {
      check(`${sc.name}: ${key} TS == RS`, deepEq(seen.ts[key], seen.rs[key]), `ts=${JSON.stringify(seen.ts[key])} rs=${JSON.stringify(seen.rs[key])}`);
    }
    if (sc.name === "Ask") {
      const shown = seen.ts.tools.map((t) => t.input?.command);
      check("Ask: TS's tool card joins every non-blank action", shown.includes("git status\ngit diff"), JSON.stringify(shown));
    }
    if (sc.name === "Redaction") {
      const shown = seen.ts.tools.map((t) => t.input?.command);
      check("Redaction: TS's tool card falls back to the raw command for a BOM-only action", shown.includes("/bin/bash -lc 'touch bom'"), JSON.stringify(shown).slice(0, 300));
    }
    if (sc.name === "Redaction") {
      const text = JSON.stringify(seen.ts.inputs) + JSON.stringify(seen.ts.requested);
      check("Redaction: TS masked every credential", !/sk-A{8}|ghp_b{8}|k{20}|abcdefghijklmnopqrst/.test(text), text.slice(0, 300));
      const commands = seen.ts.requested.map((i) => i?.command);
      check("Redaction: TS fell back to the raw command for a BOM-only action", commands.includes("/bin/bash -lc 'touch bom'"), JSON.stringify(commands).slice(0, 300));
      check("Redaction: TS kept a U+0085 action", commands.includes("\u0085"), JSON.stringify(commands).slice(0, 300));
      check("Redaction: TS capped the reason", seen.ts.inputs[0]?.reason?.endsWith(" chars]"), String(seen.ts.inputs[0]?.reason).slice(-60));
    }
    console.log(`${sc.name}: ${JSON.stringify(seen.ts).slice(0, 2000)}`);
  }
} catch (err) {
  failed++;
  console.error("UNCAUGHT:", err);
  if (ts) console.error("TS LOGS:\n", ts.getLogs().slice(-3000));
  if (rs) console.error("RS LOGS:\n", rs.getLogs().slice(-3000));
} finally {
  await Promise.all([stopServer(ts), stopServer(rs)]);
}

console.log(`SUMMARY passed=${passed} failed=${failed}`);
process.exit(failed === 0 ? 0 : 1);
