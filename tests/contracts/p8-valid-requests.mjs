// Paired valid-request audit fixture for the remaining P8 routes whose family suites previously
// covered only refusal paths or only POST:
//   1. All 7 HTTP methods (GET, HEAD, OPTIONS, PATCH, POST, PUT, DELETE) on /api/assistant-mcp,
//      /api/sessions-mcp, and /api/specs-mcp — both unauthenticated/malformed/Origin-refused AND
//      with real live per-session capability tokens from Codex turns.
//   2. POST /api/assistant/cards/:id/answer — stale approval resolution (200 stale:true), live
//      approval allow (200 + marker written + repeat 409), live approval deny (200 + no marker),
//      incomplete card payload allow refusal (400) + deny (200), and live incomplete patch
//      defense-in-depth allow refusal (stale, live approval stays open) + deny (200).
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { Database } from "bun:sqlite";

const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);
const TS_PORT = Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8305);

const SERVERS = [
  ["ts", TS_PORT, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  ["rs", RS_PORT, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];

function canon(v) {
  if (Array.isArray(v)) return v.map(canon);
  if (v && typeof v === "object") {
    return Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]));
  }
  return v;
}

function scrubCard(v, projectPath) {
  return JSON.parse(
    JSON.stringify(v, (k, val) => {
      if (["createdAt", "updatedAt", "at"].includes(k) && typeof val === "number") return "<time>";
      if ((k === "sessionId" || k === "requestId") && typeof val === "string") return "<" + k + ">";
      if (val === projectPath) return "<project>";
      return val;
    }),
  );
}

async function runScenario(label, port, home, file, tokenSql) {
  assert.ok(home && home.startsWith("/scratch/"), "scratch home required for " + label);
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(tokenSql).get();
  db.close();

  const base = "http://127.0.0.1:" + port;
  const authHeaders = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
  const log = [];
  const rec = (step, value) => log.push([step, canon(value)]);

  async function rawCall(method, path, body, headers = {}) {
    const res = await fetch(base + path, {
      method,
      headers,
      body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
      redirect: "manual",
    });
    const text = method === "HEAD" ? "" : await res.text();
    let parsed = null;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch {
        parsed = text;
      }
    }
    return {
      status: res.status,
      allow: res.headers.get("allow"),
      acao: res.headers.get("access-control-allow-origin"),
      acam: res.headers.get("access-control-allow-methods"),
      acah: res.headers.get("access-control-allow-headers"),
      vary: res.headers.get("vary"),
      body: parsed,
    };
  }

  async function api(method, path, body) {
    const res = await fetch(base + "/api/" + path, {
      method,
      headers: authHeaders,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return [res.status, await res.json()];
  }

  // ── 1. Unauthenticated / bad-Bearer / Origin matrix across all 7 verbs on all 3 P8 MCP mounts ──
  const rpc = { jsonrpc: "2.0", id: 1, method: "tools/list" };
  for (const endpoint of ["/api/assistant-mcp", "/api/sessions-mcp", "/api/specs-mcp"]) {
    for (const method of ["GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "DELETE"]) {
      const body = ["POST", "PUT", "PATCH"].includes(method) ? rpc : undefined;
      const ct = body ? { "Content-Type": "application/json" } : {};
      rec(`${endpoint} ${method} no-auth`, await rawCall(method, endpoint, body, ct));
      rec(`${endpoint} ${method} login-token`, await rawCall(method, endpoint, body, { ...ct, Authorization: "Bearer " + token }));
      rec(`${endpoint} ${method} browser-origin`, await rawCall(method, endpoint, body, { ...ct, Origin: "http://localhost:5173" }));
    }
    for (const auth of ["bearer lower", "Bearer", "Bearer   ", "Bearer  two  words", "Basic abc", "Bearer a b"]) {
      rec(`${endpoint} POST bad-auth ${JSON.stringify(auth)}`, await rawCall("POST", endpoint, rpc, { "Content-Type": "application/json", Authorization: auth }));
    }
    rec(`${endpoint} POST empty-origin`, await rawCall("POST", endpoint, rpc, { "Content-Type": "application/json", Origin: "" }));
    rec(
      `${endpoint} OPTIONS preflight`,
      await rawCall("OPTIONS", endpoint, undefined, {
        Origin: "http://x",
        "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "content-type , Authorization,x-ppm-request",
      }),
    );
  }

  // ── 2. Live capability-token matrix across all 7 HTTP methods on all 3 P8 MCP mounts ──
  const projectPath = "/scratch/valid-req-" + label;
  mkdirSync(projectPath, { recursive: true });
  assert.equal((await api("POST", "projects", { name: "valid-req", path: projectPath }))[0], 201);
  // Ensure sessions-mcp & specs-mcp tools are enabled on ordinary chats.
  assert.equal(
    (await api("PUT", "settings/ai", { ppm_tools: { session_status: true, send_to_session: true, create_session: true } }))[0],
    200,
  );

  async function runCodexText(project, sessionId, content) {
    const ws = new WebSocket(
      "ws://127.0.0.1:" + port + "/ws/project/" + project + "/chat/" + sessionId + "?providerId=codex&token=" + encodeURIComponent(token),
    );
    let text = "";
    let migrated = null;
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(label + " codex turn timeout: " + content)), 20000);
        let sent = false;
        ws.onerror = (e) => { clearTimeout(timer); reject(e); };
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_migrated") migrated = f.newSessionId;
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", content, permissionMode: "default", clientMessageId: crypto.randomUUID() }));
          }
          if (f.type === "text") text += f.content;
          if (f.type === "done") { clearTimeout(timer); resolve(); }
        };
      });
    } finally {
      ws.close();
    }
    return { text, migrated };
  }

  const ordinaryChat = (await api("POST", "project/valid-req/chat/sessions", { providerId: "codex", title: "MCP probe" }))[1].data.id;
  const ordinaryReport = JSON.parse((await runCodexText("valid-req", ordinaryChat, "mcp methods fixture")).text);
  assert.ok(ordinaryReport["mcp_servers.ppm_specs"], label + " missing ppm_specs probe");
  assert.ok(ordinaryReport["mcp_servers.ppm_sessions"], label + " missing ppm_sessions probe");
  rec("live mcp methods ordinary (specs + sessions)", ordinaryReport);

  const assistantChat = (await api("POST", "project/__assistant__/chat/sessions", { providerId: "codex", title: "Assistant MCP probe", assistant: true }))[1].data.id;
  const assistantReport = JSON.parse((await runCodexText("__assistant__", assistantChat, "mcp methods fixture")).text);
  assert.ok(assistantReport["mcp_servers.ppm_assistant"], label + " missing ppm_assistant probe");
  assert.ok(assistantReport["mcp_servers.ppm_sessions"], label + " missing ppm_sessions on assistant");
  rec("live mcp methods assistant", assistantReport);

  // ── 3. Valid POST /api/assistant/cards/:id/answer paired against TS ──
  const insertCard = (id, sessionId, requestId, decidingComplete = true) => {
    const wdb = new Database(home + "/" + file);
    wdb.exec("PRAGMA busy_timeout=5000");
    try {
      wdb.query(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,payload_json,created_at,updated_at) VALUES(?,'approval',?,?,?,'Fixture approval','open',?,?,?)",
      ).run(
        id,
        projectPath,
        sessionId,
        "Run command",
        JSON.stringify({
          projectName: "valid-req",
          requestId,
          deciding: { kind: "command", title: "Bash", facts: [], text: "printf fixture", complete: decidingComplete },
        }),
        Date.now(),
        Date.now(),
      );
    } finally {
      wdb.close();
    }
  };
  const cardId = (n) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");

  // (a) Stale approval card: valid decision on an open card whose requestId is no longer pending -> 200 stale:true.
  const staleId = cardId(701);
  insertCard(staleId, ordinaryChat, "no-longer-pending-req", true);
  const staleRes = await api("POST", "assistant/cards/" + staleId + "/answer", { decision: "allow" });
  assert.equal(staleRes[0], 200, label + " stale answer failed: " + JSON.stringify(staleRes));
  assert.equal(staleRes[1].data.stale, true);
  assert.equal(staleRes[1].data.card.status, "resolved");
  rec("card answer stale", scrubCard(staleRes, projectPath));

  // Helper: start a live Codex turn that raises an approval_request, run `onApproval(sessionId, requestId)`, and await `done`.
  async function liveApprovalTurn(prompt, onApproval) {
    const sid = (await api("POST", "project/valid-req/chat/sessions", { providerId: "codex", title: prompt }))[1].data.id;
    const ws = new WebSocket(
      "ws://127.0.0.1:" + port + "/ws/project/valid-req/chat/" + sid + "?providerId=codex&token=" + encodeURIComponent(token),
    );
    let canonical = sid;
    let handled = false;
    let approvalPromise = null;
    const texts = [];
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(label + " live approval turn timeout: " + prompt)), 20000);
        let sent = false;
        ws.onerror = (e) => { clearTimeout(timer); reject(e); };
        ws.onmessage = (e) => {
          try {
            const f = JSON.parse(e.data);
            if (f.type === "session_migrated") canonical = f.newSessionId;
            if (f.type === "text") texts.push(f.content);
            if (f.type === "session_state" && !sent) {
              sent = true;
              ws.send(JSON.stringify({ type: "message", content: prompt, permissionMode: "default", clientMessageId: crypto.randomUUID() }));
            }
            if (f.type === "approval_request" && !handled) {
              handled = true;
              approvalPromise = Promise.resolve().then(() => onApproval(canonical, f.requestId));
              approvalPromise.catch((err) => { clearTimeout(timer); reject(err); });
            }
            if (f.type === "done") {
              clearTimeout(timer);
              resolve();
            }
          } catch (err) {
            clearTimeout(timer);
            reject(err);
          }
        };
      });
      assert.ok(handled && approvalPromise, label + " never saw approval_request for " + prompt);
      await approvalPromise;
    } finally {
      ws.close();
    }
    return { canonical, texts };
  }

  const markerPath = projectPath + "/fixture-marker";
  const cleanMarker = () => { if (existsSync(markerPath)) rmSync(markerPath); };

  // (b) Live approval allow via POST /api/assistant/cards/:id/answer -> 200 answered, marker written, repeat -> 409.
  cleanMarker();
  let allowRes, allowRepeat;
  const allowTurn = await liveApprovalTurn("approval fixture", async (sessionId, requestId) => {
    const cid = cardId(702);
    insertCard(cid, sessionId, requestId, true);
    allowRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "allow" });
    allowRepeat = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "allow" });
  });
  assert.equal(allowRes[0], 200, label + " live allow failed: " + JSON.stringify(allowRes));
  assert.equal(allowRes[1].data.stale, undefined);
  assert.equal(allowRes[1].data.card.status, "answered");
  assert.equal(allowRes[1].data.card.answer.approved, true);
  assert.equal(allowRepeat[0], 409);
  assert.equal(existsSync(markerPath), true, label + " fixture-marker not created on allow");
  assert.equal(readFileSync(markerPath, "utf8"), "x");
  rec("card answer live allow", {
    res: scrubCard(allowRes, projectPath),
    repeatStatus: allowRepeat[0],
    repeatError: allowRepeat[1].error,
    marker: readFileSync(markerPath, "utf8"),
    texts: allowTurn.texts,
  });

  // (c) Live approval deny via POST /api/assistant/cards/:id/answer -> 200 answered (approved:false), no marker.
  cleanMarker();
  let denyRes;
  const denyTurn = await liveApprovalTurn("approval fixture", async (sessionId, requestId) => {
    const cid = cardId(703);
    insertCard(cid, sessionId, requestId, true);
    denyRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "deny" });
  });
  assert.equal(denyRes[0], 200, label + " live deny failed: " + JSON.stringify(denyRes));
  assert.equal(denyRes[1].data.stale, undefined);
  assert.equal(denyRes[1].data.card.status, "answered");
  assert.equal(denyRes[1].data.card.answer.approved, false);
  assert.equal(existsSync(markerPath), false, label + " fixture-marker must not exist on deny");
  rec("card answer live deny", {
    res: scrubCard(denyRes, projectPath),
    markerExists: existsSync(markerPath),
    texts: denyTurn.texts,
  });

  // (d) Incomplete deciding card: allow refused 400 at card layer, deny succeeds 200 and resolves live turn.
  cleanMarker();
  let incAllowRes, incDenyRes;
  const incTurn = await liveApprovalTurn("approval fixture", async (sessionId, requestId) => {
    const cid = cardId(704);
    insertCard(cid, sessionId, requestId, false);
    incAllowRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "allow" });
    incDenyRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "deny" });
  });
  assert.equal(incAllowRes[0], 400);
  assert.equal(incDenyRes[0], 200);
  assert.equal(incDenyRes[1].data.card.answer.approved, false);
  rec("card answer incomplete payload allow refused then deny", {
    allow: incAllowRes,
    deny: scrubCard(incDenyRes, projectPath),
    texts: incTurn.texts,
  });

  // (e) Defense-in-depth: live incomplete patch request where DB card claims complete=true.
  //     Server-side answerApproval refuses allow as stale without approving the patch; a second card denies cleanly.
  let patchAllowRes, patchDenyRes;
  const patchTurn = await liveApprovalTurn("incomplete patch fixture", async (sessionId, requestId) => {
    const cidAllow = cardId(705);
    const cidDeny = cardId(706);
    insertCard(cidAllow, sessionId, requestId, true);
    insertCard(cidDeny, sessionId, requestId, true);
    patchAllowRes = await api("POST", "assistant/cards/" + cidAllow + "/answer", { decision: "allow" });
    patchDenyRes = await api("POST", "assistant/cards/" + cidDeny + "/answer", { decision: "deny" });
  });
  assert.equal(patchAllowRes[0], 200);
  assert.equal(patchAllowRes[1].data.stale, true, label + " incomplete patch allow must be refused as stale");
  assert.equal(patchAllowRes[1].data.card.status, "resolved");
  assert.equal(patchDenyRes[0], 200);
  assert.equal(patchDenyRes[1].data.stale, undefined);
  assert.equal(patchDenyRes[1].data.card.status, "answered");
  assert.equal(patchDenyRes[1].data.card.answer.approved, false);
  rec("card answer live incomplete patch guard", {
    allow: scrubCard(patchAllowRes, projectPath),
    deny: scrubCard(patchDenyRes, projectPath),
    texts: patchTurn.texts,
  });

  console.log("RAN p8-valid-requests", label, port, log.length, "steps");
  return log;
}

const results = {};
for (const [label, port, home, file, sql] of SERVERS) {
  results[label] = await runScenario(label, port, home, file, sql);
}
assert.equal(results.rs.length, results.ts.length, "step count differs: rs=" + results.rs.length + " ts=" + results.ts.length);
let diffs = 0;
for (let i = 0; i < results.ts.length; i++) {
  const [name, tsVal] = results.ts[i];
  const [rsName, rsVal] = results.rs[i];
  assert.equal(rsName, name);
  try {
    assert.deepEqual(rsVal, tsVal);
  } catch {
    diffs++;
    console.error("DIFF step", i, name);
    console.error("  ts:", JSON.stringify(tsVal));
    console.error("  rs:", JSON.stringify(rsVal));
  }
}
assert.equal(diffs, 0, diffs + " step(s) differed between Rust and TS");
console.log("PASS p8-valid-requests", results.rs.length, "paired steps match TS");
