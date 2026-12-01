// Paired TS-vs-Rust contract for Claude background-task status handling and assistant_permissions restart:
// 1. `task_started` followed by `task_updated` carrying ONLY `{ patch: { status: "completed" } }` (no top-level
//    status, no later `task_notification`) clears the tracked task on final `result` and triggers exactly one
//    `assistant_permissions` restart (cold-first and warm-first), updating the next turn's `coldReason` and flags.
// 2. A non-terminal `task_notification` (`status: "running"`) after `done` preserves the tracked task so a
//    permission save after it does NOT abort early; once a patched-status terminal `task_updated` + follow-up
//    `result` complete, exactly one `assistant_permissions` restart fires.
// 3. An ordinary project chat running the same task sequence is never restarted.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

const PORTS = {
  rs: Number(process.env.PPM_RS_PORT || 8383),
  ts: Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8385),
};
const HOMES = {
  rs: process.env.PPM_RS_HOME,
  ts: process.env.PPM_HOME,
};
assert.ok(HOMES.rs?.startsWith("/scratch/") && HOMES.ts?.startsWith("/scratch/"));

function readToken(side) {
  const dbPath = side === "rs" ? `${HOMES.rs}/ppm-rs.db` : `${HOMES.ts}/ppm.db`;
  const sql = side === "rs"
    ? "SELECT token FROM auth"
    : "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'";
  const db = new Database(dbPath, { readonly: true });
  try {
    return db.query(sql).get().token;
  } finally {
    db.close();
  }
}

const tokens = { rs: readToken("rs"), ts: readToken("ts") };

async function call(side, path, method = "GET", body) {
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${tokens[side]}`,
      ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  let json = null;
  try { json = await res.json(); } catch {}
  return { status: res.status, body: json };
}

async function waitFile(path, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(path)) return;
    await Bun.sleep(20);
  }
  throw new Error(`timed out waiting for ${path}`);
}

async function traceAbortReasons(side, sessionId) {
  const r = await call(side, `/api/trace/sessions/${sessionId}`);
  assert.equal(r.status, 200, `${side}: trace read failed: ${JSON.stringify(r.body)}`);
  return (r.body?.data?.events ?? [])
    .filter((e) => e.type === "turn_aborted")
    .map((e) => e.payload?.reason ?? null);
}

async function waitForAbortCount(side, sessionId, expected, timeoutMs = 4000) {
  const deadline = Date.now() + timeoutMs;
  let reasons = [];
  while (Date.now() < deadline) {
    reasons = await traceAbortReasons(side, sessionId);
    if (reasons.length >= expected) return reasons;
    await Bun.sleep(40);
  }
  return reasons;
}

async function latestUsageCold(side, project, sessionId) {
  const r = await call(side, `/api/project/${project}/chat/sessions/${sessionId}/usage?limit=1`);
  assert.equal(r.status, 200, `${side}: usage read failed (${project}/${sessionId}): ${JSON.stringify(r.body)}`);
  const u = r.body?.data?.turns?.[0]?.usage ?? null;
  return u ? { coldStart: u.coldStart === true, coldReason: u.coldReason ?? null } : null;
}

function doneCold(doneFrame) {
  const u = doneFrame?.usage ?? null;
  return u ? { coldStart: u.coldStart === true, coldReason: u.coldReason ?? null } : null;
}

function openChatSocket(side, project, sessionId) {
  const qTok = encodeURIComponent(tokens[side]);
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/${project}/chat/${sessionId}?providerId=claude&token=${qTok}`);
  const waiters = [];
  const subagentStatuses = [];
  let textBuf = "";
  let readyResolve;
  const ready = new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`${side}: open timeout (${project}/${sessionId})`)), 15000);
    ws.onerror = () => { clearTimeout(t); reject(new Error(`${side}: ws error (${project}/${sessionId})`)); };
    readyResolve = () => { clearTimeout(t); resolve(); };
  });
  ws.onmessage = (e) => {
    const f = JSON.parse(e.data);
    if (f.type === "session_state" && readyResolve) { const r = readyResolve; readyResolve = null; r(); }
    if (f.type === "text" && typeof f.content === "string") textBuf += f.content;
    if (f.type === "subagent_status") subagentStatuses.push(f.status ?? null);
    for (let i = waiters.length - 1; i >= 0; i--) {
      if (waiters[i].pred(f)) {
        const w = waiters.splice(i, 1)[0];
        clearTimeout(w.timer);
        w.resolve(f);
      }
    }
  };
  function waitFor(pred, label, timeoutMs = 20000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${side}: timeout waiting for ${label}`)), timeoutMs);
      waiters.push({ pred, resolve, timer });
    });
  }
  async function runTurn(content) {
    textBuf = "";
    const doneP = waitFor((f) => f.type === "done", `done (${content})`);
    ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() }));
    const done = await doneP;
    return { done, text: textBuf };
  }
  return { ready, ws, waitFor, runTurn, subagentStatuses, takeText: () => { const t = textBuf; textBuf = ""; return t; } };
}

async function runSide(side) {
  const dir = `/scratch/task-restart-proj-${side}`;
  mkdirSync(dir, { recursive: true });
  assert.equal((await call(side, "/api/projects", "POST", { name: "taskproj", path: dir })).status, 201);

  async function setMode(mode, actOnOwn) {
    assert.equal((await call(side, "/api/assistant/settings", "PUT", {
      permission_mode: mode, act_on_own: actOnOwn,
    })).status, 200);
  }

  // Case 1: task_started -> PUT permission_mode=full -> task_updated {patch:{status:"completed"}} (NO notification) -> single result.
  // Tested both cold-first and warm-first.
  async function runPatchedMid(warmFirst, suffix) {
    await setMode("ask", false);
    const id = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
      assistant: true, providerId: "claude", title: `Patched ${suffix}`,
    })).body.data.id;
    const chat = openChatSocket(side, "__assistant__", id);
    try {
      await chat.ready;
      if (warmFirst) {
        const w = await chat.runTurn("PING");
        assert.deepEqual(doneCold(w.done), { coldStart: false, coldReason: null });
      }
      const tag = `${side}-mid-${suffix}`;
      const doneP = chat.waitFor((f) => f.type === "done", `patched mid done (${tag})`);
      chat.takeText();
      chat.ws.send(JSON.stringify({ type: "message", content: `TASK_PATCH_MID:${tag}`, clientMessageId: crypto.randomUUID() }));
      await waitFile(`/scratch/${tag}-started`);

      await setMode("full", true);
      await Bun.sleep(350);
      const abortsWhileRunning = await traceAbortReasons(side, id);

      writeFileSync(`/scratch/${tag}-finish`, "go");
      const done1 = await doneP;
      const text1 = chat.takeText();

      const abortsAfterDone = await waitForAbortCount(side, id, 1);
      await Bun.sleep(350);
      const abortsSettled = await traceAbortReasons(side, id);

      const next = await chat.runTurn("PING");
      const nextRoute = await latestUsageCold(side, "__assistant__", id);
      return {
        abortsWhileRunning,
        done1Cold: doneCold(done1),
        text1,
        abortsAfterDone,
        abortsSettled,
        nextColdWs: doneCold(next.done),
        nextColdRoute: nextRoute,
        nextText: next.text,
      };
    } finally {
      chat.ws.close();
    }
  }

  // Case 2: task_started -> done #1 -> non-terminal task_notification {status:"running"} -> PUT permission_mode=full
  // -> must NOT abort early (task still tracked!) -> task_updated {patch:{status:"completed"}} + follow-up result
  // -> exactly one assistant_permissions restart. Tested both cold-first and warm-first.
  async function runNonTerminalPostDone(warmFirst, suffix) {
    await setMode("ask", false);
    const id = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
      assistant: true, providerId: "claude", title: `NonTerm ${suffix}`,
    })).body.data.id;
    const chat = openChatSocket(side, "__assistant__", id);
    try {
      await chat.ready;
      if (warmFirst) {
        const w = await chat.runTurn("PING");
        assert.deepEqual(doneCold(w.done), { coldStart: false, coldReason: null });
      }
      const tag = `${side}-nonterm-${suffix}`;
      const done1P = chat.waitFor((f) => f.type === "done", `nonterm done1 (${tag})`);
      chat.takeText();
      chat.ws.send(JSON.stringify({ type: "message", content: `TASK_NONTERM_POST_DONE:${tag}`, clientMessageId: crypto.randomUUID() }));
      const done1 = await done1P;

      // Deliver non-terminal task_notification (`status: "running"`) while phase is idle after done #1.
      writeFileSync(`/scratch/${tag}-send-nonterm`, "go");
      await waitFile(`/scratch/${tag}-nonterm-sent`);
      await Bun.sleep(150);
      const subagentStatusesAfterNonTerm = [...chat.subagentStatuses];

      // Permission save AFTER the non-terminal notification must STILL be deferred (task still tracked!).
      await setMode("full", true);
      await Bun.sleep(450);
      const abortsAfterNonTermSave = await traceAbortReasons(side, id);

      // Now complete via patched task_updated (no later notification) + follow-up result.
      const done2P = chat.waitFor((f) => f.type === "done", `nonterm done2 (${tag})`);
      writeFileSync(`/scratch/${tag}-complete-patch`, "go");
      const done2 = await done2P;

      const abortsAfterPatchDone = await waitForAbortCount(side, id, 1);
      await Bun.sleep(350);
      const abortsSettled = await traceAbortReasons(side, id);

      const next = await chat.runTurn("PING");
      const nextRoute = await latestUsageCold(side, "__assistant__", id);
      return {
        done1Cold: doneCold(done1),
        subagentStatusesAfterNonTerm,
        abortsAfterNonTermSave,
        done2Cold: doneCold(done2),
        abortsAfterPatchDone,
        abortsSettled,
        nextColdWs: doneCold(next.done),
        nextColdRoute: nextRoute,
        nextText: next.text,
      };
    } finally {
      chat.ws.close();
    }
  }

  // Case 3: ordinary chat unaffected.
  await setMode("ask", false);
  const ordId = (await call(side, "/api/project/taskproj/chat/sessions", "POST", {
    providerId: "claude", title: "Ordinary Task Chat",
  })).body.data.id;
  const ordChat = openChatSocket(side, "taskproj", ordId);
  let ordinaryResult;
  try {
    await ordChat.ready;
    const ordTag = `${side}-ord`;
    const doneP = ordChat.waitFor((f) => f.type === "done", "ord done");
    ordChat.ws.send(JSON.stringify({ type: "message", content: `TASK_PATCH_MID:${ordTag}`, clientMessageId: crypto.randomUUID() }));
    await waitFile(`/scratch/${ordTag}-started`);
    await setMode("full", true);
    writeFileSync(`/scratch/${ordTag}-finish`, "go");
    await doneP;
    await Bun.sleep(350);
    const ordAborts = await traceAbortReasons(side, ordId);
    const ordNext = await ordChat.runTurn("PING");
    ordinaryResult = { ordAborts, ordNextCold: doneCold(ordNext.done) };
  } finally {
    ordChat.ws.close();
  }

  const patchedCold = await runPatchedMid(false, "cold");
  const patchedWarm = await runPatchedMid(true, "warm");
  const nonTermCold = await runNonTerminalPostDone(false, "cold");
  const nonTermWarm = await runNonTerminalPostDone(true, "warm");

  return { patchedCold, patchedWarm, nonTermCold, nonTermWarm, ordinaryResult };
}

const [ts, rs] = [await runSide("ts"), await runSide("rs")];
assert.deepEqual(rs, ts);

for (const res of [rs.patchedCold, rs.patchedWarm]) {
  assert.deepEqual(res.abortsWhileRunning, []);
  assert.deepEqual(res.done1Cold, { coldStart: false, coldReason: null });
  assert.equal(res.text1, "patched-done disallowed=yes");
  assert.deepEqual(res.abortsAfterDone, ["assistant_permissions"]);
  assert.deepEqual(res.abortsSettled, ["assistant_permissions"]);
  assert.deepEqual(res.nextColdWs, { coldStart: true, coldReason: "assistant_permissions" });
  assert.deepEqual(res.nextColdRoute, { coldStart: true, coldReason: "assistant_permissions" });
  assert.equal(res.nextText, "pong disallowed=no");
}

for (const res of [rs.nonTermCold, rs.nonTermWarm]) {
  assert.deepEqual(res.done1Cold, { coldStart: false, coldReason: null });
  assert.deepEqual(res.subagentStatusesAfterNonTerm, []);
  assert.deepEqual(res.abortsAfterNonTermSave, []);
  assert.deepEqual(res.done2Cold, { coldStart: false, coldReason: null });
  assert.deepEqual(res.abortsAfterPatchDone, ["assistant_permissions"]);
  assert.deepEqual(res.abortsSettled, ["assistant_permissions"]);
  assert.deepEqual(res.nextColdWs, { coldStart: true, coldReason: "assistant_permissions" });
  assert.deepEqual(res.nextColdRoute, { coldStart: true, coldReason: "assistant_permissions" });
  assert.equal(res.nextText, "pong disallowed=no");
}

assert.deepEqual(rs.ordinaryResult, { ordAborts: [], ordNextCold: { coldStart: false, coldReason: null } });

console.log("PASS p8-assistant-task-restart (TS==Rust: patched task_updated clears live task & restarts once; non-terminal task_notification preserves tracked task; ordinary unaffected)");
