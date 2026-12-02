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
  // TS's onApprovalShown auto-creates a mirrored card at Date.now() for ordinary project chats; start
  // fixture card timestamps strictly ahead of Date.now() so ORDER BY created_at DESC never ties with it.
  let nextCardTs = Date.now() + 10_000;
  const allocCardTs = () => {
    nextCardTs = Math.max(nextCardTs + 10, Date.now() + 10_000);
    return nextCardTs;
  };
  const insertCard = (id, sessionId, requestId, decidingComplete = true, createdAt = allocCardTs()) => {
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
        createdAt,
        createdAt,
      );
    } finally {
      wdb.close();
    }
  };
  const readCardDb = (id) => {
    const rdb = new Database(home + "/" + file, { readonly: true });
    rdb.exec("PRAGMA busy_timeout=5000");
    try {
      const row = rdb.query("SELECT status, answer_json FROM assistant_cards WHERE id = ?").get(id);
      return row ? { status: row.status, answer: row.answer_json ? JSON.parse(row.answer_json) : null } : null;
    } finally {
      rdb.close();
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

  // Helper: start a live Codex turn that raises an approval_request, run `onApproval(sessionId, requestId, ctx)`, and await `done`.
  async function liveApprovalTurn(prompt, onApproval) {
    const sid = (await api("POST", "project/valid-req/chat/sessions", { providerId: "codex", title: prompt }))[1].data.id;
    const ws = new WebSocket(
      "ws://127.0.0.1:" + port + "/ws/project/valid-req/chat/" + sid + "?providerId=codex&token=" + encodeURIComponent(token),
    );
    let canonical = sid;
    let handled = false;
    let approvalPromise = null;
    const texts = [];
    const staleFrames = [];
    const resolvedFrames = [];
    const waiters = [];
    const notifyWaiters = () => {
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (waiters[i].check()) {
          const w = waiters.splice(i, 1)[0];
          clearTimeout(w.timer);
          w.resolve(w.value());
        }
      }
    };
    const waitForFrame = (arr, requestId, ms = 5000) => {
      const find = () => arr.find((f) => f.requestId === requestId);
      const hit = find();
      if (hit) return Promise.resolve(hit);
      return new Promise((resolve, reject) => {
        const entry = {
          check: () => Boolean(find()),
          value: () => find(),
          resolve,
          timer: setTimeout(() => {
            const idx = waiters.indexOf(entry);
            if (idx >= 0) waiters.splice(idx, 1);
            reject(new Error(label + " timed out waiting for frame on " + requestId));
          }, ms),
        };
        waiters.push(entry);
      });
    };
    const ctx = {
      ws,
      staleFrames,
      resolvedFrames,
      waitForStale: (requestId, ms) => waitForFrame(staleFrames, requestId, ms),
      waitForResolved: (requestId, ms) => waitForFrame(resolvedFrames, requestId, ms),
    };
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
            if (f.type === "approval_stale") { staleFrames.push(f); notifyWaiters(); }
            if (f.type === "approval_resolved") { resolvedFrames.push(f); notifyWaiters(); }
            if (f.type === "session_state" && !sent) {
              sent = true;
              ws.send(JSON.stringify({ type: "message", content: prompt, permissionMode: "default", clientMessageId: crypto.randomUUID() }));
            }
            if (f.type === "approval_request" && !handled) {
              handled = true;
              approvalPromise = Promise.resolve().then(() => onApproval(canonical, f.requestId, ctx));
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
    return { canonical, texts, staleFrames, resolvedFrames };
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

  const STALE_WS_MSG =
    "This approval request is no longer valid — it was already answered, timed out or withdrawn, or PPM restarted. Nothing was run.";

  // (f) Conflicting HTTP allow vs WS deny (HTTP first): HTTP wins and provider runs allow; WS gets approval_stale.
  cleanMarker();
  let httpFirstRes, httpFirstStale;
  const httpFirstTurn = await liveApprovalTurn("approval fixture", async (sessionId, requestId, ctx) => {
    const cid = cardId(707);
    insertCard(cid, sessionId, requestId, true);
    httpFirstRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "allow" });
    ctx.ws.send(JSON.stringify({ type: "approval_response", requestId, approved: false }));
    httpFirstStale = await ctx.waitForStale(requestId);
  });
  assert.equal(httpFirstRes[0], 200);
  assert.equal(httpFirstRes[1].data.stale, undefined);
  assert.equal(httpFirstRes[1].data.card.status, "answered");
  assert.equal(httpFirstRes[1].data.card.answer.approved, true);
  assert.equal(httpFirstStale.type, "approval_stale");
  assert.equal(httpFirstStale.message, STALE_WS_MSG);
  assert.equal(existsSync(markerPath), true, label + " HTTP allow won but fixture-marker missing");
  rec("card answer conflict HTTP allow then WS deny", {
    http: scrubCard(httpFirstRes, projectPath),
    wsStale: { type: httpFirstStale.type, message: httpFirstStale.message },
    markerExists: existsSync(markerPath),
    texts: httpFirstTurn.texts,
  });

  // (g) Conflicting WS deny vs HTTP allow (WS first): WS wins, resolves the open DB card, and provider runs deny;
  //     HTTP gets 409 already_answered (card status: "resolved", note: "Answered in the manager chat"), matching TS.
  cleanMarker();
  let wsFirstRes;
  const wsFirstTurn = await liveApprovalTurn("approval fixture", async (sessionId, requestId, ctx) => {
    const cid = cardId(708);
    insertCard(cid, sessionId, requestId, true);
    ctx.ws.send(JSON.stringify({ type: "approval_response", requestId, approved: false }));
    await ctx.waitForResolved(requestId);
    wsFirstRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: "allow" });
  });
  assert.equal(wsFirstRes[0], 409, label + " WS deny won so HTTP allow must return 409: " + JSON.stringify(wsFirstRes));
  assert.equal(wsFirstRes[1].error, "already_answered");
  assert.equal(wsFirstRes[1].data.card.status, "resolved");
  assert.equal(wsFirstRes[1].data.card.answer.approved, false);
  assert.equal(wsFirstRes[1].data.card.answer.note, "Answered in the manager chat");
  assert.equal(wsFirstTurn.staleFrames.length, 0, label + " winning WS must not receive approval_stale");
  assert.equal(existsSync(markerPath), false, label + " WS deny won so fixture-marker must not exist");
  rec("card answer conflict WS deny then HTTP allow", {
    http: scrubCard(wsFirstRes, projectPath),
    wsStaleCount: wsFirstTurn.staleFrames.length,
    markerExists: existsSync(markerPath),
    texts: wsFirstTurn.texts,
  });

  // (h) Simultaneous conflicting race between HTTP and WS on the same live card (both directions and launch orders).
  //     Invariant: whichever side wins the single atomic claim dictates the exact decision delivered to the provider;
  //     HTTP reports `answered` if and only if provider executed HTTP's decision (and WS receives `approval_stale`).
  const racePlans = [
    { id: 711, httpDecision: "allow", wsApproved: false, wsLaunchFirst: true },
    { id: 712, httpDecision: "allow", wsApproved: false, wsLaunchFirst: false },
    { id: 713, httpDecision: "deny", wsApproved: true, wsLaunchFirst: true },
    { id: 714, httpDecision: "deny", wsApproved: true, wsLaunchFirst: false },
    { id: 715, httpDecision: "allow", wsApproved: false, wsLaunchFirst: true },
    { id: 716, httpDecision: "deny", wsApproved: true, wsLaunchFirst: true },
  ];
  const raceSummary = [];
  for (const plan of racePlans) {
    cleanMarker();
    let httpRes;
    let capturedReqId;
    const raceTurn = await liveApprovalTurn("approval fixture", async (sessionId, requestId, ctx) => {
      capturedReqId = requestId;
      const cid = cardId(plan.id);
      insertCard(cid, sessionId, requestId, true);
      if (plan.wsLaunchFirst) {
        ctx.ws.send(JSON.stringify({ type: "approval_response", requestId, approved: plan.wsApproved }));
        httpRes = await api("POST", "assistant/cards/" + cid + "/answer", { decision: plan.httpDecision });
      } else {
        const p = api("POST", "assistant/cards/" + cid + "/answer", { decision: plan.httpDecision });
        ctx.ws.send(JSON.stringify({ type: "approval_response", requestId, approved: plan.wsApproved }));
        httpRes = await p;
      }
      // If HTTP won the atomic claim, wait for the server's approval_stale response to the losing WS frame before closing.
      if (httpRes[0] === 200 && httpRes[1].data.stale === undefined) {
        const stale = await ctx.waitForStale(requestId, 3000);
        assert.equal(stale.message, STALE_WS_MSG);
      }
    });
    const markerExists = existsSync(markerPath);
    const providerRanAllow = markerExists;
    const expectedTexts = providerRanAllow ? allowTurn.texts : denyTurn.texts;
    assert.deepEqual(raceTurn.texts, expectedTexts, label + " provider texts disagreed with marker on race " + plan.id);
    if (httpRes[0] === 200 && httpRes[1].data.stale === undefined) {
      // HTTP claimed the card: provider MUST have executed HTTP's decision, and WS MUST have received approval_stale.
      const httpWantedAllow = plan.httpDecision === "allow";
      assert.equal(httpRes[1].data.card.status, "answered");
      assert.equal(httpRes[1].data.card.answer.approved, httpWantedAllow);
      assert.equal(
        providerRanAllow,
        httpWantedAllow,
        label + " SPLIT-BRAIN on race " + plan.id + ": HTTP reported answered(" + httpWantedAllow + ") but provider ran allow=" + providerRanAllow,
      );
      assert.ok(
        raceTurn.staleFrames.some((f) => f.requestId === capturedReqId && f.message === STALE_WS_MSG),
        label + " missing approval_stale on WS after HTTP won race " + plan.id,
      );
    } else {
      // WS claimed the card: HTTP MUST report 409 already_answered (resolved), 409 approval_in_progress (in-flight
      // busy — never prematurely closing the open DB card), or 200 stale:true (resolved); provider MUST have executed
      // WS's decision, WS got no approval_stale, and the DB card ended up resolved with WS's decision.
      const isConflict = httpRes[0] === 409 && httpRes[1].error === "already_answered" && httpRes[1].data?.card?.status === "resolved";
      const isBusy = httpRes[0] === 409 && httpRes[1].error === "approval_in_progress" && httpRes[1].data?.card?.status === "open";
      const isStale = httpRes[0] === 200 && httpRes[1].data?.stale === true && httpRes[1].data?.card?.status === "resolved";
      assert.ok(isConflict || isBusy || isStale, label + " WS won race " + plan.id + " but HTTP returned unexpected: " + JSON.stringify(httpRes));
      if (isBusy) {
        const afterCards = await api("GET", "assistant/cards?limit=100");
        const finalCard = afterCards[1].data.cards.find((c) => c.id === cardId(plan.id));
        assert.equal(finalCard?.status, "resolved", label + " WS won busy race " + plan.id + " but DB card did not resolve: " + JSON.stringify(finalCard));
        assert.equal(finalCard?.answer?.approved, plan.wsApproved);
      }
      assert.equal(
        providerRanAllow,
        plan.wsApproved,
        label + " SPLIT-BRAIN on race " + plan.id + ": HTTP reported rejected/stale but provider ran allow=" + providerRanAllow + " instead of WS=" + plan.wsApproved,
      );
      assert.equal(
        raceTurn.staleFrames.filter((f) => f.requestId === capturedReqId).length,
        0,
        label + " winning WS received spurious approval_stale on race " + plan.id,
      );
    }
    raceSummary.push({ id: plan.id, consistent: true });
  }
  rec("card answer conflicting HTTP vs WS simultaneous races", raceSummary);

  // (i) Two distinct live Codex sessions with colliding requestId in assistant_cards:
  //     session A holds open cardA(sessA, reqA, createdAt=t) and session B holds a NEWER colliding card
  //     cardCollision(sessB, reqA, createdAt=t+1000) plus its own live cardB(sessB, reqB).
  //     Answering sessA via WS deny must resolve ONLY cardA (leaving cardCollision on sessB open on Rust;
  //     TS's unscoped findOpenRequestCard resolves the newer wrong-session row — documented in docs/deviations.md),
  //     and each session's provider receives its own exact decision.
  {
    cleanMarker();
    const startPendingTurn = async (title) => {
      const sid = (await api("POST", "project/valid-req/chat/sessions", { providerId: "codex", title }))[1].data.id;
      const ws = new WebSocket(
        "ws://127.0.0.1:" + port + "/ws/project/valid-req/chat/" + sid + "?providerId=codex&token=" + encodeURIComponent(token),
      );
      let canonical = sid;
      const texts = [];
      let resolveAsked, rejectAsked, resolveDone, rejectDone, resolveResolved;
      const asked = new Promise((res, rej) => { resolveAsked = res; rejectAsked = rej; });
      const done = new Promise((res, rej) => { resolveDone = res; rejectDone = rej; });
      const resolved = new Promise((res) => { resolveResolved = res; });
      const timer = setTimeout(() => {
        const err = new Error(label + " two-session approval timeout: " + title);
        rejectAsked(err);
        rejectDone(err);
      }, 20000);
      let sent = false;
      ws.onerror = (e) => { clearTimeout(timer); rejectAsked(e); rejectDone(e); };
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_migrated") canonical = f.newSessionId;
        if (f.type === "text") texts.push(f.content);
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({ type: "message", content: "approval fixture", permissionMode: "default", clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "approval_request") resolveAsked({ sessionId: canonical, requestId: f.requestId });
        if (f.type === "approval_resolved") resolveResolved(f);
        if (f.type === "done") { clearTimeout(timer); resolveDone(); }
      };
      const req = await asked;
      return { sid, ws, canonical: req.sessionId, requestId: req.requestId, texts, done, resolved };
    };

    const sessA = await startPendingTurn("collision session A");
    const sessB = await startPendingTurn("collision session B");
    try {
      assert.notEqual(sessA.canonical, sessB.canonical);
      const t0 = allocCardTs();
      const cardAId = cardId(720);
      const cardCollisionId = cardId(721);
      const cardBId = cardId(722);
      // cardA belongs to sessA (older); cardCollision belongs to sessB with the SAME requestId as sessA (NEWER!).
      insertCard(cardAId, sessA.canonical, sessA.requestId, true, t0);
      insertCard(cardCollisionId, sessB.canonical, sessA.requestId, true, t0 + 1000);
      insertCard(cardBId, sessB.canonical, sessB.requestId, true, t0 + 2000);
      nextCardTs = t0 + 2000;

      // Answer sessA via WS deny -> provider A must run deny (no marker).
      sessA.ws.send(JSON.stringify({ type: "approval_response", requestId: sessA.requestId, approved: false }));
      await sessA.resolved;
      await sessA.done;
      assert.equal(existsSync(markerPath), false, label + " sessA WS deny must not create marker");
      assert.deepEqual(sessA.texts, denyTurn.texts);

      const persistedA = readCardDb(cardAId);
      const persistedCollision = readCardDb(cardCollisionId);
      if (label === "rs") {
        // Rust scopes card resolution by owning session + requestId: cardA resolved, cardCollision untouched.
        assert.equal(persistedA.status, "resolved", "Rust cardA must be resolved");
        assert.equal(persistedA.answer?.approved, false);
        assert.equal(persistedA.answer?.note, "Answered in the manager chat");
        assert.equal(persistedCollision.status, "open", "Rust must NOT resolve another session's card with colliding requestId");
        assert.equal(persistedCollision.answer, null);
        const retryA = await api("POST", "assistant/cards/" + cardAId + "/answer", { decision: "allow" });
        assert.equal(retryA[0], 409);
        assert.equal(retryA[1].error, "already_answered");
      } else {
        // Pin TS's documented unscoped behavior (`docs/deviations.md`): TS resolved the newer wrong-session card.
        assert.equal(persistedCollision.status, "resolved");
        assert.equal(persistedA.status, "open");
      }

      // Now answer sessB via HTTP allow on cardB -> provider B must run allow (marker created with "x").
      const ansB = await api("POST", "assistant/cards/" + cardBId + "/answer", { decision: "allow" });
      await sessB.done;
      assert.equal(ansB[0], 200);
      assert.equal(ansB[1].data.stale, undefined);
      assert.equal(ansB[1].data.card.status, "answered");
      assert.equal(ansB[1].data.card.answer.approved, true);
      assert.equal(existsSync(markerPath), true, label + " sessB HTTP allow must create marker");
      assert.equal(readFileSync(markerPath, "utf8"), "x");
      assert.deepEqual(sessB.texts, allowTurn.texts);
      assert.equal(readCardDb(cardBId).status, "answered");

      rec("two distinct sessions colliding requestId provider decisions", {
        sessATexts: sessA.texts,
        sessBTexts: sessB.texts,
        sessBHttpStatus: ansB[0],
        sessBCardStatus: ansB[1].data.card.status,
        marker: readFileSync(markerPath, "utf8"),
      });
    } finally {
      sessA.ws.close();
      sessB.ws.close();
    }
  }

  // (j) Live session deleted/shut down while approval is pending: no provider allow executes,
  //     and a late HTTP allow on the card never reports `answered` (must report stale/resolved or 409).
  {
    cleanMarker();
    const sid = (await api("POST", "project/valid-req/chat/sessions", { providerId: "codex", title: "shutdown mid approval" }))[1].data.id;
    const ws = new WebSocket(
      "ws://127.0.0.1:" + port + "/ws/project/valid-req/chat/" + sid + "?providerId=codex&token=" + encodeURIComponent(token),
    );
    let canonical = sid;
    const asked = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(label + " shutdown fixture timeout")), 15000);
      let sent = false;
      ws.onerror = (e) => { clearTimeout(timer); reject(e); };
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_migrated") canonical = f.newSessionId;
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({ type: "message", content: "approval fixture", permissionMode: "default", clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "approval_request") {
          clearTimeout(timer);
          resolve({ sessionId: canonical, requestId: f.requestId });
        }
      };
    });
    const shutdownCardId = cardId(725);
    insertCard(shutdownCardId, asked.sessionId, asked.requestId, true);
    const delRes = await api("DELETE", "project/valid-req/chat/sessions/" + asked.sessionId + "?providerId=codex");
    assert.equal(delRes[0], 200, label + " delete session mid-approval failed: " + JSON.stringify(delRes));
    ws.close();
    await Bun.sleep(100);
    const lateAllow = await api("POST", "assistant/cards/" + shutdownCardId + "/answer", { decision: "allow" });
    assert.equal(existsSync(markerPath), false, label + " deleted session must never execute allow");
    const lateStale = lateAllow[0] === 200 && lateAllow[1].data?.stale === true && lateAllow[1].data?.card?.status === "resolved";
    const lateConflict = lateAllow[0] === 409 && lateAllow[1].error === "already_answered" && lateAllow[1].data?.card?.status === "resolved";
    assert.ok(lateStale || lateConflict, label + " late allow after session shutdown returned unexpected: " + JSON.stringify(lateAllow));
    rec("session shutdown mid-approval refuses late allow", {
      deleteStatus: delRes[0],
      markerExists: existsSync(markerPath),
      lateResolvedNotAnswered: true,
    });
  }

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
