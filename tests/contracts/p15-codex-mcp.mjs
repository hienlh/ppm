#!/usr/bin/env bun
// Paired contract test: P1 Codex MCP tool approvals (Family 3d-2) — TS 76b70b9d1 == Rust ppm-server.
// Reference pin: TS 76b70b9d1 (`codex-mcp-approval.ts`, `planSmartMcpPrompts`). A project chat on the scripted
// Codex app-server (`codex-mcp-fixture.py`), compared side by side:
//   - whether the thread asked `config/read`, and which `mcp_servers.<name>.default_tools_approval_mode = "prompt"`
//     keys thread/start carried (the user's servers, never PPM's own; none in Bypass with its limits off);
//   - a config Codex cannot report, or a server name PPM cannot address, refuses the chat with the reference's text;
//   - each MCP approval (`mcpServer/elicitation/request` with `codex_approval_kind`, an empty form, the
//     `mcp_tool_call_approval` question) through PPM's pipeline: the card's tool and redacted input, Smart's
//     answers without a card, and the exact answer Codex got (accept / decline, or the Allow / deny option);
//   - an elicitation that is not an approval is refused, as before.
// No model is asked: a call that reaches Smart's judge finds no Claude CLI on either side, so the judge
// fails and the card is shown, the same on both.

import { Database } from "bun:sqlite";
import { mkdirSync, writeFileSync, rmSync } from "node:fs";
import { spawn } from "node:child_process";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8533);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8531);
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
  const errors = [];
  let text = "";
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label}: turn timeout; cards=${cards.length} text=${text.slice(0, 160)}`)), 30000);
    const onMsg = (e) => {
      let f;
      try { f = JSON.parse(String(e.data)); } catch { return; }
      if (f.type === "text" && typeof f.content === "string") text += f.content;
      if (f.type === "auto_approved") auto.push(f);
      if (f.type === "error") errors.push(f.message);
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
  return { cards, auto, errors, summary, text };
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

const CONFIG_FILE = "/scratch/codex/mcp-config.json";
const SERVERS = { config: { mcp_servers: { github: { command: "gh-mcp" }, ppm_tabs: { url: "http://127.0.0.1:1/x" }, "my-db_2": { command: "db-mcp" } } } };

const elicit = (name, tool, toolParams) => ({
  name, kind: "elicit",
  params: {
    serverName: "github", mode: "form", message: `Allow the github MCP server to run tool "${tool}"?`,
    requestedSchema: { type: "object", properties: {} },
    _meta: { codex_approval_kind: "mcp_tool_call", tool_name: tool, tool_params: toolParams },
  },
});
const STEPS = [
  elicit("e-create", "create_issue", { title: "Bug", token: "abcdefghijklmnopqrst", note: `key sk-${"A".repeat(24)}` }),
  elicit("e-list", "list_issues", { state: "open" }),
  {
    name: "e-empty-form", kind: "elicit",
    params: { serverName: "my-db_2", mode: "form", message: "Run query?", requestedSchema: { type: "object", properties: {} } },
  },
  {
    name: "q-named", kind: "question",
    params: { itemId: "q-1", questions: [{ id: "mcp_tool_call_approval_7", header: "Approve tool call",
      question: 'The my-db_2 MCP server wants to run tool "drop_table".',
      options: [{ label: "Allow" }, { label: "Allow for this session" }, { label: "Allow and don't ask me again" }, { label: "Cancel" }] }] },
  },
  {
    name: "q-anon", kind: "question",
    params: { itemId: "q-2", questions: [{ id: "mcp_tool_call_approval_8", question: "Run this tool?", options: [{ label: "Allow" }, { label: "Decline" }] }] },
  },
  {
    name: "e-not-approval", kind: "elicit",
    params: { serverName: "github", mode: "form", message: "Your name?", requestedSchema: { type: "object", properties: { name: { type: "string" } } } },
  },
];
// Deny the destructive one and the one that names nothing; allow the rest.
const ANSWER = (card) => !String(card.tool).includes("drop_table") && card.tool !== "MCP tool";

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

  // Each scenario: a mode, the always-ask limits in Bypass, what config/read answers, and the turn's approvals.
  const scenarios = [
    { name: "Smart", mode: "acceptEdits", limits: false, config: SERVERS, steps: STEPS },
    { name: "Ask", mode: "default", limits: false, config: SERVERS, steps: STEPS },
    { name: "Bypass, limits off", mode: "bypassPermissions", limits: false, config: SERVERS, steps: STEPS.slice(0, 1) },
    { name: "Bypass, limits on", mode: "bypassPermissions", limits: true, config: SERVERS, steps: STEPS.slice(0, 2) },
    { name: "No servers", mode: "acceptEdits", limits: false, config: { config: {} }, steps: [] },
    { name: "Config unreadable", mode: "acceptEdits", limits: false, config: { error: "unknown method config/read" }, steps: [] },
    { name: "Unsafe server name", mode: "acceptEdits", limits: false, config: { config: { mcp_servers: { ok: {}, "a.b": {} } } }, steps: [] },
  ];

  for (const sc of scenarios) {
    const seen = {};
    for (const side of ["ts", "rs"]) {
      const s = sides[side];
      const sw = await api(s.port, s.token, "PUT", "/api/approval-rules/hard-limits-in-bypass", { enabled: sc.limits });
      check(`${side} ${sc.name}: limits switch`, sw.status === 200, `status=${sw.status}`);
      rmSync(CONFIG_FILE, { force: true });
      writeFileSync(CONFIG_FILE, JSON.stringify(sc.config));
      const made = await api(s.port, s.token, "POST", "/api/project/alpha/chat/sessions", { providerId: "codex", title: `mcp-${sc.name}` });
      const id = made.json?.data?.id;
      const ws = await openSocket(`ws://127.0.0.1:${s.port}/ws/project/alpha/chat/${encodeURIComponent(id)}?providerId=codex&token=${encodeURIComponent(s.token)}`);
      const turn = await runTurn(ws, "CODEX_MCP: " + JSON.stringify({ steps: sc.steps }), sc.mode, ANSWER, `${side} ${sc.name}`);
      ws.close();
      await Bun.sleep(400);
      const answers = traceAnswers(s.home, s.traced);
      s.traced += answers.length;
      const requested = traceRequests(s.home, s.requested);
      s.requested += requested.length;
      seen[side] = {
        summary: turn.summary,
        errors: turn.errors,
        cards: turn.cards.map((c) => ({ tool: c.tool, input: c.input, hardLimits: c.hardLimits ?? null })),
        requested,
        auto: turn.auto.map((a) => ({ tool: a.tool, source: a.source })),
        reasons: answers.map((a) => ({ approved: a.approved, reason: a.reason ?? null })),
      };
    }
    for (const key of ["summary", "errors", "cards", "requested", "auto", "reasons"]) {
      check(`${sc.name}: ${key} TS == RS`, deepEq(seen.ts[key], seen.rs[key]), `ts=${JSON.stringify(seen.ts[key])} rs=${JSON.stringify(seen.rs[key])}`);
    }
    // What the reference itself must show, so a comparison of two empty results cannot pass.
    if (sc.name === "Smart" || sc.name === "Ask") {
      check(`${sc.name}: TS set the user's servers to ask`, deepEq(seen.ts.summary?.promptKeys,
        { "mcp_servers.github.default_tools_approval_mode": "prompt", "mcp_servers.my-db_2.default_tools_approval_mode": "prompt" }),
        JSON.stringify(seen.ts.summary?.promptKeys));
      check(`${sc.name}: TS answered every approval`, Object.keys(seen.ts.summary?.answers ?? {}).length === STEPS.length, JSON.stringify(seen.ts.summary));
      check(`${sc.name}: TS refused the elicitation that is no approval`, deepEq(seen.ts.summary?.answers?.["e-not-approval"], { error: true }));
      check(`${sc.name}: TS redacted the card`, !/abcdefghijklmnopqrst|sk-A{8}/.test(JSON.stringify(seen.ts.cards)), JSON.stringify(seen.ts.cards).slice(0, 300));
    }
    if (sc.name === "Bypass, limits off") check("Bypass, limits off: TS never read the config", seen.ts.summary?.configReads === 0, JSON.stringify(seen.ts.summary));
    if (sc.name.startsWith("Config") || sc.name.startsWith("Unsafe")) {
      check(`${sc.name}: TS refused the chat`, seen.ts.summary === null && seen.ts.errors.some((m) => m.includes("Codex could not report its MCP configuration")), JSON.stringify(seen.ts.errors));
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
