// Paired TS (76b70b9d1) == Rust contract for p15-memguard (server-side memory guard).
// Reference pin: 76b70b9d1 (not b22b8718) because live TS PPM already includes `memory_wait`,
// warn-level pressure release, and 10m default idle CLI release added after b22b8718.
// 1. Settings validation: ai.memory_warn_free_gb, ai.memory_block_free_gb, ai.idle_cli_release_minutes, ai.ppm_tools.memory_wait.
// 2. Watchdog pulse file: <ppm_home>/memory-pulse/<server_pid>.json schema + MAX_SAMPLES=4 cap.
// 3. Low-memory alert notification: fires once on threshold crossing into notification feed, no duplicates while level stays high.
// 4. `memory_wait` session MCP tool on /api/sessions-mcp: schema, validation, free_now, waiting + memory-waits.json persistence, cancel/not_waiting, Settings -> Tools switch.
// 5. Heavy-command gate in Claude PreToolUse hook: bypass (timeout 600, deny Bash/PowerShell heavy, allow light & watchers), non-bypass (deny after user approval), off when block_free_gb=0.
// 6. Watchdog-driven `memory_wait` expiry wake: wakes chat with exact `[PPM] Your memory wait ran out...` message and hands note back.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const RS_PORT = Number(process.env.PPM_RS_PORT);
const TS_PORT = Number(process.env.PPM_TS_PORT);
const TS_HOME = process.env.PPM_HOME;
const RS_HOME = process.env.PPM_RS_HOME;
const PORTS = { ts: TS_PORT, rs: RS_PORT };
const HOMES = { ts: TS_HOME, rs: RS_HOME };

let passed = 0;
let failed = 0;
function check(name, ok, detail = "") {
  if (ok) {
    passed++;
    console.log(`PASS ${name}`);
  } else {
    failed++;
    console.error(`FAIL ${name}${detail ? ` — ${detail}` : ""}`);
  }
}

async function waitFor(fn, label, timeoutMs = 25_000, everyMs = 100) {
  const end = Date.now() + timeoutMs;
  let last;
  while (Date.now() < end) {
    try {
      last = await fn();
      if (last) return last;
    } catch (e) {
      last = e;
    }
    await Bun.sleep(everyMs);
  }
  throw new Error(`timed out waiting for ${label} (last=${last instanceof Error ? last.message : JSON.stringify(last)})`);
}

function readToken(side) {
  const { Database } = require("bun:sqlite");
  const [home, dbName, sql] = side === "ts"
    ? [TS_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"]
    : [RS_HOME, "ppm-rs.db", "SELECT token FROM auth"];
  const db = new Database(join(home, dbName), { readonly: true });
  try {
    return db.query(sql).get()?.token ?? null;
  } finally {
    db.close();
  }
}

// Start TS reference server (76b70b9d1) and Rust ppm-server side by side.
const tsLog = [];
const rsLog = [];
const tsProc = spawn("/tools/bun", ["src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"], {
  cwd: "/oracle",
  env: {
    ...process.env,
    PPM_HOME: TS_HOME,
    PPM_MEM_WATCHDOG_INTERVAL_MS: "400",
  },
  stdio: ["ignore", "pipe", "pipe"],
});
tsProc.stdout.on("data", (d) => tsLog.push(d.toString()));
tsProc.stderr.on("data", (d) => tsLog.push(d.toString()));

const rsProc = spawn("/tools/ppm-server", [], {
  cwd: "/oracle",
  env: {
    ...process.env,
    PPM_RS_HOME: RS_HOME,
    PPM_RS_PORT: String(RS_PORT),
    PPM_WEB_DIST: "/oracle/dist/web",
    PPM_MEM_WATCHDOG_INTERVAL_MS: "400",
  },
  stdio: ["ignore", "pipe", "pipe"],
});
rsProc.stdout.on("data", (d) => rsLog.push(d.toString()));
rsProc.stderr.on("data", (d) => rsLog.push(d.toString()));

const PIDS = { ts: tsProc.pid, rs: rsProc.pid };

function stopAll() {
  for (const p of [tsProc, rsProc]) {
    try { p.kill("SIGTERM"); } catch {}
  }
}

const tokens = { ts: "", rs: "" };

async function call(side, path, method = "GET", body) {
  const headers = { Authorization: `Bearer ${tokens[side]}` };
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch { json = text; }
  return { status: res.status, body: json };
}

function openChatWs(side, project, sessionId) {
  const url = `ws://127.0.0.1:${PORTS[side]}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(tokens[side])}`;
  const ws = new WebSocket(url);
  const frames = [];
  ws.onmessage = (e) => frames.push(JSON.parse(e.data));
  return {
    ws,
    frames,
    async ready() {
      await waitFor(() => frames.find((f) => f.type === "session_state"), `${side} session_state`);
    },
    async runTurn(label, content, { permissionMode = "bypassPermissions", approveAll = false } = {}) {
      const startIdx = frames.length;
      const approvals = [];
      const onMsg = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "approval_request") {
          approvals.push(f.tool);
          if (approveAll) {
            ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: true }));
          }
        }
      };
      ws.addEventListener("message", onMsg);
      try {
        ws.send(JSON.stringify({ type: "message", content, permissionMode, clientMessageId: crypto.randomUUID() }));
        await waitFor(() => frames.slice(startIdx).find((f) => f.type === "done"), `${side} done(${label})`, 25_000);
      } finally {
        ws.removeEventListener("message", onMsg);
      }
      const turnFrames = frames.slice(startIdx);
      const text = turnFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
      return { text, approvals, turnFrames };
    },
    close() {
      try { ws.close(); } catch {}
    },
  };
}

function readWakes(cwd) {
  const p = "/scratch/wakes.jsonl";
  if (!existsSync(p)) return [];
  return readFileSync(p, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((w) => w.cwd === cwd);
}

try {
  // Wait for both servers to become healthy and read their auth tokens.
  for (const side of ["ts", "rs"]) {
    await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`).catch(() => null);
      return r && r.ok;
    }, `${side} health`, 30_000, 150);
  }
  tokens.ts = readToken("ts");
  tokens.rs = readToken("rs");
  assert.ok(tokens.ts && tokens.rs, "failed to read auth tokens");

  // ── 1. Settings validation parity (memory_warn_free_gb, memory_block_free_gb, idle_cli_release_minutes, ppm_tools.memory_wait) ──
  const validPatch = {
    memory_warn_free_gb: 15.5,
    memory_block_free_gb: 10.5,
    idle_cli_release_minutes: 10,
    ppm_tools: { session_status: true, memory_wait: true },
  };
  const validTs = await call("ts", "/api/settings/ai", "PUT", validPatch);
  const validRs = await call("rs", "/api/settings/ai", "PUT", validPatch);
  check("settings valid memory guard + ppm_tools.memory_wait -> 200",
    validTs.status === 200 && validRs.status === 200
    && validTs.body.data.memory_warn_free_gb === 15.5 && validRs.body.data.memory_warn_free_gb === 15.5
    && validTs.body.data.memory_block_free_gb === 10.5 && validRs.body.data.memory_block_free_gb === 10.5
    && validTs.body.data.idle_cli_release_minutes === 10 && validRs.body.data.idle_cli_release_minutes === 10
    && validTs.body.data.ppm_tools.memory_wait === true && validRs.body.data.ppm_tools.memory_wait === true,
    JSON.stringify({ ts: validTs, rs: validRs }));

  for (const [label, badPatch] of [
    ["warn non-half", { memory_warn_free_gb: 1.3 }],
    ["warn > 512", { memory_warn_free_gb: 513 }],
    ["block negative", { memory_block_free_gb: -1 }],
    ["idle > 10080", { idle_cli_release_minutes: 10081 }],
    ["idle fractional", { idle_cli_release_minutes: 2.5 }],
  ]) {
    const rTs = await call("ts", "/api/settings/ai", "PUT", badPatch);
    const rRs = await call("rs", "/api/settings/ai", "PUT", badPatch);
    check(`settings invalid ${label} -> 400`, rTs.status === 400 && rRs.status === 400,
      JSON.stringify({ ts: rTs.status, rs: rRs.status }));
  }

  // ── 2. Watchdog pulse file (<ppm_home>/memory-pulse/<pid>.json) ──
  const pulses = {};
  for (const side of ["ts", "rs"]) {
    const pulseFile = join(HOMES[side], "memory-pulse", `${PIDS[side]}.json`);
    pulses[side] = await waitFor(() => {
      if (!existsSync(pulseFile)) return null;
      const p = JSON.parse(readFileSync(pulseFile, "utf8"));
      return p?.samples?.length >= 1 ? p : null;
    }, `${side} memory-pulse/${PIDS[side]}.json`, 15_000, 150);
  }
  for (const side of ["ts", "rs"]) {
    const p = pulses[side];
    const s = p.samples[p.samples.length - 1];
    check(`watchdog pulse schema (${side})`,
      p.pid === PIDS[side] && p.samples.length >= 1 && p.samples.length <= 4
      && typeof s.t === "number" && s.commit && s.commit.freeMB > 0 && s.commit.limitMB >= s.commit.freeMB
      && Array.isArray(s.branches) && typeof s.childrenMB === "number" && typeof s.mcpServers === "number",
      JSON.stringify(p));
  }
  // Wait for several ticks and confirm MAX_SAMPLES = 4 cap holds.
  await Bun.sleep(1600);
  for (const side of ["ts", "rs"]) {
    const p = JSON.parse(readFileSync(join(HOMES[side], "memory-pulse", `${PIDS[side]}.json`), "utf8"));
    check(`watchdog pulse MAX_SAMPLES <= 4 (${side})`, p.samples.length >= 2 && p.samples.length <= 4,
      `len=${p.samples.length}`);
  }

  // ── 3. Low-memory alert notification (feed parity + no duplicate at same level) ──
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/notifications/settings", "PUT", { delay_seconds: 0, events: { memory: true } })).status, 200);
    assert.equal((await call(side, "/api/settings/ai", "PUT", { memory_warn_free_gb: 512, memory_block_free_gb: 512 })).status, 200);
  }
  const alerts = {};
  for (const side of ["ts", "rs"]) {
    alerts[side] = await waitFor(async () => {
      const r = await call(side, "/api/notifications/feed");
      const items = (r.body?.data?.rows ?? r.body?.data?.items ?? r.body?.data ?? []).filter((i) => i.kind === "other" && (i.title ?? "").startsWith("Low memory:"));
      return items.length >= 1 ? items : null;
    }, `${side} low-memory notification`, 10_000, 150);
  }
  for (const side of ["ts", "rs"]) {
    const item = alerts[side][0];
    check(`low-memory alert title & body (${side})`,
      /^Low memory: \d+\.\d of \d+\.\d GB free$/.test(item.title ?? "")
      && (item.body ?? "").includes("Under 512 GB: new test runs, type checks and builds from chats are held until memory comes back."),
      JSON.stringify(item));
  }
  await Bun.sleep(1200);
  for (const side of ["ts", "rs"]) {
    const r = await call(side, "/api/notifications/feed");
    const items = (r.body?.data?.rows ?? r.body?.data?.items ?? r.body?.data ?? []).filter((i) => i.kind === "other" && (i.title ?? "").startsWith("Low memory:"));
    check(`low-memory alert does not duplicate at same level (${side})`, items.length === 1, `count=${items.length}`);
  }
  // Reset thresholds to low values so level can recover, and disable block during MCP tests.
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/settings/ai", "PUT", { memory_warn_free_gb: 1, memory_block_free_gb: 0 })).status, 200);
  }

  // Register scratch projects and open a Claude chat on each side.
  const projDirs = {};
  const chats = {};
  for (const side of ["ts", "rs"]) {
    const dir = `/scratch/proj-${side}`;
    mkdirSync(dir, { recursive: true });
    projDirs[side] = dir;
    assert.equal((await call(side, "/api/projects", "POST", { name: "memproj", path: dir })).status, 201);
    const created = await call(side, "/api/project/memproj/chat/sessions", "POST", { providerId: "claude", title: "MemGuard Chat" });
    assert.equal(created.status, 201);
    chats[side] = { id: created.body.data.id, ws: openChatWs(side, "memproj", created.body.data.id) };
    await chats[side].ws.ready();
  }

  // ── 4. `memory_wait` MCP tool on /api/sessions-mcp (TS == Rust) ──
  const listRes = {};
  for (const side of ["ts", "rs"]) {
    const turn = await chats[side].ws.runTurn("list_mcp", "LIST_SESSIONS_MCP");
    const parsed = JSON.parse(turn.text);
    assert.equal(parsed.status, 200, `${side} tools/list failed: ${turn.text}`);
    listRes[side] = parsed.body.result.tools.find((t) => t.name === "memory_wait");
  }
  check("memory_wait tool definition matches TS exactly",
    listRes.ts && listRes.rs
    && listRes.rs.name === listRes.ts.name
    && listRes.rs.description === listRes.ts.description
    && JSON.stringify(listRes.rs.inputSchema) === JSON.stringify(listRes.ts.inputSchema),
    JSON.stringify({ ts: listRes.ts, rs: listRes.rs }));

  // Validation errors match TS word-for-word.
  for (const [label, badArgs] of [
    ["missing free_gb", {}],
    ["string free_gb", { free_gb: "12" }],
    ["below min", { free_gb: 0.5 }],
    ["above max", { free_gb: 513 }],
    ["hours 0", { free_gb: 12, hours: 0 }],
    ["hours 25", { free_gb: 12, hours: 25 }],
    ["numeric note", { free_gb: 12, note: 3 }],
  ]) {
    const outs = {};
    for (const side of ["ts", "rs"]) {
      const turn = await chats[side].ws.runTurn(`bad_${label}`, `CALL_MEMORY_WAIT ${JSON.stringify(badArgs)}`);
      outs[side] = JSON.parse(turn.text).body.result;
    }
    check(`memory_wait validation (${label}) TS==Rust`,
      outs.ts.isError === true && outs.rs.isError === true
      && outs.rs.content[0].text === outs.ts.content[0].text,
      JSON.stringify(outs));
  }

  // Already free (free_gb: 1).
  const freeNow = {};
  for (const side of ["ts", "rs"]) {
    const turn = await chats[side].ws.runTurn("free_now", `CALL_MEMORY_WAIT ${JSON.stringify({ free_gb: 1 })}`);
    const res = JSON.parse(turn.text).body.result;
    assert.ok(!res.isError, `${side} free_now error: ${JSON.stringify(res)}`);
    freeNow[side] = JSON.parse(res.content[0].text);
  }
  check("memory_wait free_now TS==Rust",
    freeNow.ts.status === "free_now" && freeNow.rs.status === "free_now"
    && freeNow.ts.free_now_gb >= 1 && freeNow.rs.free_now_gb >= 1
    && Math.abs(freeNow.ts.free_now_gb - freeNow.rs.free_now_gb) <= 2.0
    && /at least the 1 GB you asked for: go on now, no wait was set\.$/.test(freeNow.ts.message)
    && /at least the 1 GB you asked for: go on now, no wait was set\.$/.test(freeNow.rs.message),
    JSON.stringify(freeNow));

  // Record a wait (free_gb: 500, hours: 2, trimmed note) and check memory-waits.json on disk.
  const waiting = {};
  const waitFiles = {};
  for (const side of ["ts", "rs"]) {
    const turn = await chats[side].ws.runTurn("wait_500", `CALL_MEMORY_WAIT ${JSON.stringify({ free_gb: 500, hours: 2, note: "  run release suite  " })}`);
    const res = JSON.parse(turn.text).body.result;
    assert.ok(!res.isError, `${side} wait_500 error: ${JSON.stringify(res)}`);
    waiting[side] = JSON.parse(res.content[0].text);
    const wf = join(HOMES[side], "memory-waits.json");
    assert.ok(existsSync(wf), `${side} memory-waits.json missing`);
    waitFiles[side] = JSON.parse(readFileSync(wf, "utf8"));
  }
  check("memory_wait waiting response & memory-waits.json schema TS==Rust",
    waiting.ts.status === "waiting" && waiting.rs.status === "waiting"
    && waiting.ts.free_gb === 500 && waiting.rs.free_gb === 500
    && /End your turn now/.test(waiting.ts.message) && /End your turn now/.test(waiting.rs.message)
    && waitFiles.ts.length === 1 && waitFiles.rs.length === 1
    && waitFiles.ts[0].freeGB === 500 && waitFiles.rs[0].freeGB === 500
    && waitFiles.ts[0].note === "run release suite" && waitFiles.rs[0].note === "run release suite"
    && waitFiles.ts[0].projectName === "memproj" && waitFiles.rs[0].projectName === "memproj"
    && waitFiles.ts[0].providerId === "claude" && waitFiles.rs[0].providerId === "claude"
    && waitFiles.ts[0].sessionId === chats.ts.id && waitFiles.rs[0].sessionId === chats.rs.id,
    JSON.stringify({ waiting, waitFiles }));

  // Cancel wait (free_gb: 0) and second cancel -> not_waiting.
  const cancel1 = {};
  const cancel2 = {};
  for (const side of ["ts", "rs"]) {
    const t1 = await chats[side].ws.runTurn("cancel1", `CALL_MEMORY_WAIT ${JSON.stringify({ free_gb: 0 })}`);
    cancel1[side] = JSON.parse(JSON.parse(t1.text).body.result.content[0].text);
    const t2 = await chats[side].ws.runTurn("cancel2", `CALL_MEMORY_WAIT ${JSON.stringify({ free_gb: 0 })}`);
    cancel2[side] = JSON.parse(JSON.parse(t2.text).body.result.content[0].text);
  }
  check("memory_wait cancel & not_waiting TS==Rust",
    JSON.stringify(cancel1.rs) === JSON.stringify(cancel1.ts)
    && cancel1.rs.status === "cancelled"
    && JSON.stringify(cancel2.rs) === JSON.stringify(cancel2.ts)
    && cancel2.rs.status === "not_waiting",
    JSON.stringify({ cancel1, cancel2 }));

  // Settings -> Tools switch off hides memory_wait and refuses calls with exact message.
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/settings/ai", "PUT", { ppm_tools: { memory_wait: false } })).status, 200);
  }
  const offCheck = {};
  for (const side of ["ts", "rs"]) {
    const l = JSON.parse((await chats[side].ws.runTurn("list_off", "LIST_SESSIONS_MCP")).text).body.result.tools;
    const c = JSON.parse((await chats[side].ws.runTurn("call_off", `CALL_MEMORY_WAIT ${JSON.stringify({ free_gb: 1 })}`)).text).body.result;
    offCheck[side] = { listed: l.some((t) => t.name === "memory_wait"), isError: c.isError === true, text: c.content[0].text };
  }
  check("memory_wait Settings->Tools switch off TS==Rust",
    JSON.stringify(offCheck.rs) === JSON.stringify(offCheck.ts)
    && offCheck.rs.listed === false && offCheck.rs.isError === true
    && offCheck.rs.text === "The user turned off memory_wait in PPM's settings (Settings → Tools), so it did nothing.",
    JSON.stringify(offCheck));
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/settings/ai", "PUT", { ppm_tools: { memory_wait: true } })).status, 200);
  }

  // ── 5. Heavy-command gate in Claude PreToolUse hook (TS == Rust) ──
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/settings/ai", "PUT", { memory_block_free_gb: 512 })).status, 200);
  }
  // 5a. Bypass mode: Bash heavy denied (with timeout 600), PowerShell heavy denied, git status & tsc --watch allowed.
  const bypassDeny = {};
  const bypassPsDeny = {};
  const bypassLight = {};
  const bypassWatch = {};
  for (const side of ["ts", "rs"]) {
    const t1 = await chats[side].ws.runTurn("bypass_jest", "HOOK_SHELL Bash npx jest");
    bypassDeny[side] = JSON.parse(t1.text);
    const t2 = await chats[side].ws.runTurn("bypass_ps", "HOOK_SHELL PowerShell $env:NODE_OPTIONS='--max-old-space-size=8192'; node node_modules/jest/bin/jest.js --maxWorkers=2");
    bypassPsDeny[side] = JSON.parse(t2.text);
    const t3 = await chats[side].ws.runTurn("bypass_git", "HOOK_SHELL Bash git status");
    bypassLight[side] = JSON.parse(t3.text);
    const t4 = await chats[side].ws.runTurn("bypass_watch", "HOOK_SHELL Bash npx tsc --watch");
    bypassWatch[side] = JSON.parse(t4.text);
  }
  const denyDecision = (x) => x?.response?.response?.hookSpecificOutput;
  check("heavy-gate bypass Bash npx jest denied with timeout=600 TS==Rust",
    bypassDeny.ts.timeout === 600 && bypassDeny.rs.timeout === 600
    && denyDecision(bypassDeny.ts)?.permissionDecision === "deny"
    && denyDecision(bypassDeny.rs)?.permissionDecision === "deny"
    && (denyDecision(bypassDeny.ts)?.permissionDecisionReason ?? "").includes("(under 512 GB)")
    && (denyDecision(bypassDeny.rs)?.permissionDecisionReason ?? "").includes("(under 512 GB)")
    && (denyDecision(bypassDeny.rs)?.permissionDecisionReason ?? "").includes("Call memory_wait")
    && (denyDecision(bypassDeny.rs)?.permissionDecisionReason ?? "").includes("--maxWorkers=1"),
    JSON.stringify(bypassDeny));
  check("heavy-gate bypass PowerShell jest denied TS==Rust",
    denyDecision(bypassPsDeny.ts)?.permissionDecision === "deny"
    && denyDecision(bypassPsDeny.rs)?.permissionDecision === "deny",
    JSON.stringify(bypassPsDeny));
  check("heavy-gate bypass light command (git status) allowed TS==Rust",
    denyDecision(bypassLight.ts)?.permissionDecision !== "deny"
    && denyDecision(bypassLight.rs)?.permissionDecision !== "deny",
    JSON.stringify(bypassLight));
  check("heavy-gate bypass watcher (npx tsc --watch) allowed TS==Rust",
    denyDecision(bypassWatch.ts)?.permissionDecision !== "deny"
    && denyDecision(bypassWatch.rs)?.permissionDecision !== "deny",
    JSON.stringify(bypassWatch));

  // 5b. Non-bypass mode (permissionMode: "default"): user approves card, heavy-gate STILL denies!
  const defaultDeny = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/memproj/chat/sessions", "POST", { providerId: "claude", title: "Default Mode Gate" });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, "memproj", created.body.data.id);
    await ws.ready();
    const turn = await ws.runTurn("default_bun_test", "HOOK_SHELL Bash bun test", { permissionMode: "default", approveAll: true });
    defaultDeny[side] = { approvals: turn.approvals, body: JSON.parse(turn.text) };
    ws.close();
  }
  check("heavy-gate non-bypass denies heavy command after user approval TS==Rust",
    defaultDeny.ts.approvals.includes("Bash") && defaultDeny.rs.approvals.includes("Bash")
    && denyDecision(defaultDeny.ts.body)?.permissionDecision === "deny"
    && denyDecision(defaultDeny.rs.body)?.permissionDecision === "deny"
    && (denyDecision(defaultDeny.rs.body)?.permissionDecisionReason ?? "").includes("(under 512 GB)"),
    JSON.stringify(defaultDeny));

  // 5c. block_free_gb = 0 disables low-memory refusal.
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/settings/ai", "PUT", { memory_block_free_gb: 0 })).status, 200);
  }
  const blockOff = {};
  for (const side of ["ts", "rs"]) {
    const t = await chats[side].ws.runTurn("block_off_jest", "HOOK_SHELL Bash npx jest");
    blockOff[side] = JSON.parse(t.text);
  }
  check("heavy-gate allows heavy command when memory_block_free_gb=0 TS==Rust",
    denyDecision(blockOff.ts)?.permissionDecision !== "deny"
    && denyDecision(blockOff.rs)?.permissionDecision !== "deny",
    JSON.stringify(blockOff));

  // ── 6. Watchdog-driven `memory_wait` expiry wake (TS == Rust) ──
  for (const side of ["ts", "rs"]) {
    const turn = await chats[side].ws.runTurn(
      "wait_expire",
      `CALL_MEMORY_WAIT ${JSON.stringify({ free_gb: 500, hours: 0.0002, note: "nightly e2e" })}`,
    );
    const res = JSON.parse(JSON.parse(turn.text).body.result.content[0].text);
    assert.equal(res.status, "waiting", `${side} expiry wait did not register`);
  }
  for (const side of ["ts", "rs"]) {
    const wakes = await waitFor(() => {
      const list = readWakes(projDirs[side]).filter((w) => w.session === chats[side].id);
      return list.length >= 1 ? list : null;
    }, `${side} expiry wake turn`, 15_000, 150);
    const msg = wakes[0].text;
    check(`memory_wait expiry wake message (${side})`,
      msg.startsWith("[PPM] Your memory wait ran out: you asked PPM (memory_wait) to wake you at 500 GB free, and it did not get there before the deadline")
      && msg.includes("Decide whether to run with less (fewer workers, a smaller heap), wait again with memory_wait, or tell whoever asked for the job.")
      && msg.endsWith("\nYour note: nightly e2e"),
      msg);
    const left = JSON.parse(readFileSync(join(HOMES[side], "memory-waits.json"), "utf8"));
    check(`memory_wait removed from memory-waits.json after wake (${side})`, left.length === 0, JSON.stringify(left));
  }

  for (const side of ["ts", "rs"]) chats[side].ws.close();
} finally {
  stopAll();
}

console.log(`SUMMARY p15-memguard: ${passed} pass, ${failed} fail`);
if (failed > 0) {
  console.error("--- TS LOG TAIL ---\n" + tsLog.join("").slice(-2500));
  console.error("--- RS LOG TAIL ---\n" + rsLog.join("").slice(-2500));
  process.exit(1);
}
