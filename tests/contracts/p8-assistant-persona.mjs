// Paired TS-vs-Rust contract for P8 Assistant persona, provider defaults, and permission mode changes:
// 1. Assistant provider defaults (`providers.claude`, `providers.codex` model + effort) appear on Assistant WS
//    `session_state` and drive the live Claude CLI `model` and `output_config.effort`, without affecting ordinary chats.
// 2. Persona (`name`, `address_forms`, `soul`), user `instructions`, and section ordering
//    (`# PPM Assistant` < mode < `## Your persona` < `## The user's own instructions`) match TS identically,
//    and clearing persona/instructions omits those sections cleanly.
// 3. Startup permission modes (`ask` -> `act_on_own` -> `full` -> `ask`) update Edit/Write tool availability and
//    mode instructions identically on fresh Assistant launches.
// 4. Open-session permission changes (`startupPermissionsChanged`):
//    - An already-open idle Assistant chat restarts immediately (`turn_aborted` reason `assistant_permissions` in
//      session trace), and its next turn on the SAME chat reports WS `done.usage` + `/usage`
//      `coldStart: true, coldReason: "assistant_permissions"` and runs under the new permissions (no card in Full).
//    - A non-startup setting save (instructions only) does NOT restart the idle Assistant chat (`coldStart: false`).
//    - A busy Assistant chat (mid-turn waiting on an approval card) DEFERS its restart until the turn ends and
//      returns to idle, then records `turn_aborted` (`assistant_permissions`), and its next turn reports
//      `coldStart: true, coldReason: "assistant_permissions"` and runs under Full mode with no card.
//    - An open ordinary project chat is completely unaffected (0 `turn_aborted`, `coldStart: false`).
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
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

async function resetRequests() {
  const r = await fetch("http://127.0.0.1:8295/reset");
  assert.equal(r.status, 200);
}

async function getRequests() {
  const r = await fetch("http://127.0.0.1:8295/requests");
  assert.equal(r.status, 200);
  return (await r.json()).requests;
}

async function traceAbortReasons(side, sessionId) {
  const r = await call(side, `/api/trace/sessions/${sessionId}`);
  assert.equal(r.status, 200, `${side}: trace read failed: ${JSON.stringify(r.body)}`);
  const events = r.body?.data?.events ?? [];
  return events
    .filter((e) => e.type === "turn_aborted")
    .map((e) => e.payload?.reason ?? null);
}

/** The `priority` of each user message the chat's trace holds, in order: a fresh run's first message has none. */
async function tracePriorities(side, sessionId) {
  const r = await call(side, "/api/trace/sessions/" + sessionId);
  assert.equal(r.status, 200, side + ": trace read failed: " + JSON.stringify(r.body));
  return (r.body?.data?.events ?? []).filter((e) => e.type === "user_message").map((e) => e.payload?.priority ?? null);
}

async function waitForAbortCount(side, sessionId, expected, timeoutMs = 4000) {
  const deadline = Date.now() + timeoutMs;
  let reasons = [];
  while (Date.now() < deadline) {
    reasons = await traceAbortReasons(side, sessionId);
    if (reasons.length >= expected) return reasons;
    await Bun.sleep(50);
  }
  return reasons;
}

async function latestUsageCold(side, project, sessionId) {
  const r = await call(side, `/api/project/${project}/chat/sessions/${sessionId}/usage?limit=1`);
  assert.equal(r.status, 200, `${side}: usage read failed (${project}/${sessionId}): ${JSON.stringify(r.body)}`);
  const u = r.body?.data?.turns?.[0]?.usage ?? null;
  return u ? { coldStart: u.coldStart === true, coldReason: u.coldReason ?? null } : null;
}

async function latestSettingChange(side) {
  const r = await call(side, "/api/assistant/settings-changes?limit=1");
  assert.equal(r.status, 200, `${side}: settings-changes failed: ${JSON.stringify(r.body)}`);
  const c = r.body?.data?.changes?.[0] ?? null;
  return c ? { key: c.key, approval: c.approval, after: c.afterText } : null;
}

function doneCold(doneFrame) {
  const u = doneFrame?.usage ?? null;
  return u ? { coldStart: u.coldStart === true, coldReason: u.coldReason ?? null } : null;
}

function readSessionState(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const timer = setTimeout(() => { ws.close(); reject(new Error(`session_state timeout: ${url}`)); }, 15000);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_state") {
        clearTimeout(timer);
        ws.close();
        resolve({ model: f.model ?? null, effort: f.effort ?? null });
      }
    };
    ws.onerror = () => { clearTimeout(timer); reject(new Error(`ws error: ${url}`)); };
  });
}

async function readWarmSessionState(url) {
  const holder = new WebSocket(url);
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`holder timeout: ${url}`)), 15000);
    holder.onmessage = (e) => {
      if (JSON.parse(e.data).type === "session_state") { clearTimeout(timer); resolve(); }
    };
    holder.onerror = () => { clearTimeout(timer); reject(new Error(`holder ws error: ${url}`)); };
  });
  try {
    return await readSessionState(url);
  } finally {
    holder.close();
  }
}

function openChatSocket(side, project, sessionId, providerId = "claude") {
  const qTok = encodeURIComponent(tokens[side]);
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/${project}/chat/${sessionId}?providerId=${providerId}&token=${qTok}`);
  const waiters = [];
  const cards = [];
  let readyResolve;
  const ready = new Promise((resolve, reject) => {
    readyResolve = resolve;
    const t = setTimeout(() => reject(new Error(`${side}: open timeout (${project}/${sessionId})`)), 15000);
    ws.onerror = () => { clearTimeout(t); reject(new Error(`${side}: ws error (${project}/${sessionId})`)); };
    readyResolve = () => { clearTimeout(t); resolve(); };
  });
  ws.onmessage = (e) => {
    const f = JSON.parse(e.data);
    if (f.type === "session_state" && readyResolve) { const r = readyResolve; readyResolve = null; r(); }
    if (f.type === "approval_request") cards.push(f);
    for (let i = waiters.length - 1; i >= 0; i--) {
      if (waiters[i].pred(f)) {
        const w = waiters.splice(i, 1)[0];
        clearTimeout(w.timer);
        w.resolve(f);
      }
    }
  };
  function waitFor(pred, label, timeoutMs = 45000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${side}: timeout waiting for ${label}`)), timeoutMs);
      waiters.push({ pred, resolve, timer });
    });
  }
  async function runTurn(content) {
    const cardsBefore = cards.length;
    const doneP = waitFor((f) => f.type === "done", `done (${content})`);
    ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() }));
    const done = await doneP;
    return { done, newCards: cards.slice(cardsBefore) };
  }
  return { ready, ws, waitFor, runTurn, cards };
}

function inspectTurnRequest(requests) {
  const req = [...requests].reverse().find((r) => typeof r.system === "string" && r.system.includes("# PPM Assistant"));
  assert.ok(req, `expected main Assistant /v1/messages request; got ${requests.length} requests`);
  const s = req.system;
  const idxBase = s.indexOf("# PPM Assistant");
  const idxPersona = s.indexOf("## Your persona");
  const idxUser = s.indexOf("## The user's own instructions");
  const idxAct = s.indexOf("## Acting on your own");
  const idxFull = s.indexOf("## Full mode");
  const modeIdx = idxFull >= 0 ? idxFull : idxAct;
  return {
    model: req.model,
    effort: req.effort ?? null,
    hasEdit: req.tools.includes("Edit"),
    hasWrite: req.tools.includes("Write"),
    hasBase: idxBase >= 0,
    hasActOnOwn: idxAct >= 0,
    hasFullMode: idxFull >= 0,
    hasPersona: idxPersona >= 0,
    hasPersonaName: s.includes('Your name is "Mi".'),
    hasPersonaForm: s.includes('- Call the user "sếp", and call yourself "em" — "urgent"'),
    hasPersonaSoul: s.includes("> Sharp and clear.\n>\n> Direct on risks."),
    hasUserInstructions: idxUser >= 0 && s.includes("Keep answers short."),
    sectionOrderValid:
      idxBase >= 0
      && (modeIdx < 0 || modeIdx > idxBase)
      && (idxPersona < 0 || (idxPersona > idxBase && (modeIdx < 0 || idxPersona > modeIdx)))
      && (idxUser < 0 || (idxUser > idxBase && (idxPersona < 0 || idxUser > idxPersona))),
  };
}

async function runFreshAssistantTurn(side, title, prompt = "ASSISTANT: projects") {
  const id = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "claude", title,
  })).body.data.id;
  await resetRequests();
  const chat = openChatSocket(side, "__assistant__", id, "claude");
  try {
    await chat.ready;
    await chat.runTurn(prompt);
    return inspectTurnRequest(await getRequests());
  } finally {
    chat.ws.close();
  }
}

async function runSide(side) {
  // 1. Configure Assistant persona, instructions, settings_tools, and provider defaults (ask mode, act_on_own: false).
  const put1 = await call(side, "/api/assistant/settings", "PUT", {
    permission_mode: "ask",
    act_on_own: false,
    settings_tools: true,
    instructions: "Keep answers short.",
    persona: {
      name: "Mi",
      address_forms: [{ user: "sếp", self: "em", when: "urgent" }],
      soul: "Sharp and clear.\n\nDirect on risks.",
    },
    providers: {
      claude: { model: "claude-opus-4-6", effort: "low" },
      codex: { model: "o3", effort: "medium" },
    },
  });
  assert.equal(put1.status, 200, `${side}: PUT assistant settings failed: ${JSON.stringify(put1.body)}`);
  const baseSettings = put1.body.data.settings;

  // 2. Verify Assistant provider defaults apply to Assistant Claude & Codex sessions, not ordinary chats.
  const dir = `/scratch/persona-proj-${side}`;
  mkdirSync(dir, { recursive: true });
  assert.equal((await call(side, "/api/projects", "POST", { name: "personaproj", path: dir })).status, 201);
  const ordinary = (await call(side, "/api/project/personaproj/chat/sessions", "POST", {
    providerId: "claude", title: "Ordinary Chat",
  })).body.data.id;
  const asstClaude = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "claude", title: "Assistant State Claude",
  })).body.data.id;
  const asstCodex = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "codex", title: "Assistant State Codex",
  })).body.data.id;

  const qTok = encodeURIComponent(tokens[side]);
  const ordinaryState = await readWarmSessionState(`ws://127.0.0.1:${PORTS[side]}/ws/project/personaproj/chat/${ordinary}?providerId=claude&token=${qTok}`);
  const asstClaudeState = await readWarmSessionState(`ws://127.0.0.1:${PORTS[side]}/ws/project/__assistant__/chat/${asstClaude}?providerId=claude&token=${qTok}`);
  const asstCodexState = await readWarmSessionState(`ws://127.0.0.1:${PORTS[side]}/ws/project/__assistant__/chat/${asstCodex}?providerId=codex&token=${qTok}`);

  // 3. Startup permission modes across transitions on fresh Assistant launches: ask -> act_on_own -> full -> ask+cleared.
  const tAsk = await runFreshAssistantTurn(side, "Turn Ask");

  assert.equal((await call(side, "/api/assistant/settings", "PUT", { ...baseSettings, act_on_own: true })).status, 200);
  const tActOnOwn = await runFreshAssistantTurn(side, "Turn ActOnOwn");

  assert.equal((await call(side, "/api/assistant/settings", "PUT", { ...baseSettings, act_on_own: true, permission_mode: "full" })).status, 200);
  const tFull = await runFreshAssistantTurn(side, "Turn Full");

  assert.equal((await call(side, "/api/assistant/settings", "PUT", {
    ...baseSettings,
    permission_mode: "ask",
    act_on_own: false,
    instructions: "",
    persona: { name: "", address_forms: [], soul: "" },
  })).status, 200);
  const tCleared = await runFreshAssistantTurn(side, "Turn Cleared");

  // 4. Open-session permission changes: already-open idle Assistant chat + ordinary chat unaffected.
  assert.equal((await call(side, "/api/assistant/settings", "PUT", {
    ...baseSettings, permission_mode: "ask", act_on_own: false, settings_tools: true,
  })).status, 200);

  const idleAsstId = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "claude", title: "Open Idle Assistant",
  })).body.data.id;
  const idleAsst = openChatSocket(side, "__assistant__", idleAsstId, "claude");
  const ordinaryChat = openChatSocket(side, "personaproj", ordinary, "claude");
  let openIdleResult;
  try {
    await Promise.all([idleAsst.ready, ordinaryChat.ready]);
    // Warm up both open chats.
    const idleT1 = await idleAsst.runTurn("ASSISTANT: projects");
    const ordT1 = await ordinaryChat.runTurn("hello ordinary 1");

    // Non-startup setting save (instructions only) must NOT restart the open idle Assistant chat.
    assert.equal((await call(side, "/api/assistant/settings", "PUT", {
      ...baseSettings, permission_mode: "ask", act_on_own: false, settings_tools: true, instructions: "Slightly updated.",
    })).status, 200);
    await Bun.sleep(350);
    const abortsAfterNoopSave = await traceAbortReasons(side, idleAsstId);
    const idleAfterNoop = await idleAsst.runTurn("ASSISTANT: projects");

    // Startup permission flip while idle (ask -> full): restarts idle Assistant immediately, ordinary chat untouched.
    assert.equal((await call(side, "/api/assistant/settings", "PUT", {
      ...baseSettings, permission_mode: "full", act_on_own: true, settings_tools: true,
    })).status, 200);
    const idleAbortsAfterFull = await waitForAbortCount(side, idleAsstId, 1);
    await Bun.sleep(350);
    const ordAbortsAfterFull = await traceAbortReasons(side, ordinary);

    // Next turn on THAT SAME open Assistant chat: coldReason === "assistant_permissions", and settings_set runs with NO card!
    const idleT2 = await idleAsst.runTurn('ASSISTANT: set {"changes":[{"key":"device_name","value":"IdleAfterFull"}]}');
    const idleT2UsageRoute = await latestUsageCold(side, "__assistant__", idleAsstId);
    const deviceAfterIdle = await latestSettingChange(side);

    // Next turn with no further mode flip is warm again (`coldStart: false`).
    const idleT3 = await idleAsst.runTurn("ASSISTANT: projects");

    // Ordinary chat's next turn is still warm (`coldStart: false`, no `coldReason`).
    const ordT2 = await ordinaryChat.runTurn("hello ordinary 2");
    const ordT2UsageRoute = await latestUsageCold(side, "personaproj", ordinary);

    openIdleResult = {
      t1Cold: doneCold(idleT1.done),
      ordT1Cold: doneCold(ordT1.done),
      abortsAfterNoopSave,
      afterNoopCold: doneCold(idleAfterNoop.done),
      idleAbortsAfterFull,
      ordAbortsAfterFull,
      t2ColdWs: doneCold(idleT2.done),
      t2ColdRoute: idleT2UsageRoute,
      t2Cards: idleT2.newCards.length,
      deviceAfterIdle,
      t3ColdWs: doneCold(idleT3.done),
      ordT2ColdWs: doneCold(ordT2.done),
      ordT2ColdRoute: ordT2UsageRoute,
      priorities: await tracePriorities(side, idleAsstId),
    };
  } finally {
    idleAsst.ws.close();
    ordinaryChat.ws.close();
  }

  // 5. Busy Assistant chat: permission flip mid-turn (waiting on approval card) DEFERS restart until turn ends!
  assert.equal((await call(side, "/api/assistant/settings", "PUT", {
    ...baseSettings, permission_mode: "ask", act_on_own: false, settings_tools: true,
  })).status, 200);
  const busyAsstId = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "claude", title: "Open Busy Assistant",
  })).body.data.id;
  const busyAsst = openChatSocket(side, "__assistant__", busyAsstId, "claude");
  let openBusyResult;
  try {
    await busyAsst.ready;
    // Turn 1 warms the session.
    const busyT1 = await busyAsst.runTurn("ASSISTANT: projects");

    // Start Turn 2: in ask mode, settings_set pauses mid-turn on an approval_request card.
    const cardP = busyAsst.waitFor((f) => f.type === "approval_request", "busy approval card");
    const done2P = busyAsst.waitFor((f) => f.type === "done", "busy turn 2 done");
    busyAsst.ws.send(JSON.stringify({
      type: "message",
      content: 'ASSISTANT: set {"changes":[{"key":"device_name","value":"BusyCardApproved"}]}',
      clientMessageId: crypto.randomUUID(),
    }));
    const card = await cardP;

    // Flip to Full mode WHILE busy (mid-turn waiting on the card).
    assert.equal((await call(side, "/api/assistant/settings", "PUT", {
      ...baseSettings, permission_mode: "full", act_on_own: true, settings_tools: true,
    })).status, 200);
    await Bun.sleep(400);
    const abortsWhileBusy = await traceAbortReasons(side, busyAsstId);

    // Approve the card so Turn 2 completes cleanly under the pre-change subprocess.
    busyAsst.ws.send(JSON.stringify({ type: "approval_response", requestId: card.requestId, approved: true }));
    const busyT2Done = await done2P;
    const deviceAfterBusyCard = await latestSettingChange(side);

    // Once Turn 2 finishes and returns to idle, the deferred `assistant_permissions` restart fires!
    const abortsAfterIdle = await waitForAbortCount(side, busyAsstId, 1);

    // Turn 3 on THAT SAME chat: coldReason === "assistant_permissions", and settings_set runs with NO card!
    const busyT3 = await busyAsst.runTurn('ASSISTANT: set {"changes":[{"key":"device_name","value":"BusyAfterFull"}]}');
    const busyT3UsageRoute = await latestUsageCold(side, "__assistant__", busyAsstId);
    const deviceAfterBusyFull = await latestSettingChange(side);

    openBusyResult = {
      t1Cold: doneCold(busyT1.done),
      cardTool: card.tool,
      abortsWhileBusy,
      t2ColdWs: doneCold(busyT2Done),
      deviceAfterBusyCard,
      abortsAfterIdle,
      t3ColdWs: doneCold(busyT3.done),
      t3ColdRoute: busyT3UsageRoute,
      t3Cards: busyT3.newCards.length,
      deviceAfterBusyFull,
      priorities: await tracePriorities(side, busyAsstId),
    };
  } finally {
    busyAsst.ws.close();
  }

  // 6. Background task outstanding after `done` (both on a first cold turn and after an earlier warm turn):
  //    a permission save after `done` while the background task is running must NOT abort early or drop
  //    the pending restart, and must fire exactly one `assistant_permissions` restart/coldReason once truly idle.
  async function runBackgroundCase(label, warmFirst, valueName) {
    assert.equal((await call(side, "/api/assistant/settings", "PUT", {
      ...baseSettings, permission_mode: "ask", act_on_own: false, settings_tools: true,
    })).status, 200);
    const bgId = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
      assistant: true, providerId: "claude", title: `Background ${label}`,
    })).body.data.id;
    const bgChat = openChatSocket(side, "__assistant__", bgId, "claude");
    try {
      await bgChat.ready;
      if (warmFirst) {
        const w = await bgChat.runTurn("ASSISTANT: projects");
        assert.deepEqual(doneCold(w.done), { coldStart: false, coldReason: null });
      }
      const cardP = bgChat.waitFor((f) => f.type === "approval_request" && f.tool === "Bash", `${label} Bash card`);
      const firstDoneP = bgChat.waitFor((f) => f.type === "done", `${label} first done`);
      bgChat.ws.send(JSON.stringify({
        type: "message",
        content: `TOOL: ${JSON.stringify({ name: "Bash", input: { command: "sleep 3 && echo bg-ok", run_in_background: true } })}`,
        clientMessageId: crypto.randomUUID(),
      }));
      const bashCard = await cardP;
      bgChat.ws.send(JSON.stringify({ type: "approval_response", requestId: bashCard.requestId, approved: true }));
      const firstDone = await firstDoneP;

      // Register waiters for background completion + follow-up done BEFORE triggering the save.
      const notifP = bgChat.waitFor((f) => f.type === "subagent_status" && f.status === "completed", `${label} bg completed`);
      const followupDoneP = bgChat.waitFor((f) => f.type === "done", `${label} followup done`);

      // Flip permission mode right after `done` while `sleep 3` is still running in the background.
      assert.equal((await call(side, "/api/assistant/settings", "PUT", {
        ...baseSettings, permission_mode: "full", act_on_own: true, settings_tools: true,
      })).status, 200);
      await Bun.sleep(500);
      const abortsWhileBgRunning = await traceAbortReasons(side, bgId);

      // Wait for background task to finish and its follow-up turn to end cleanly.
      await notifP;
      const followupDone = await followupDoneP;

      const abortsAfterBgIdle = await waitForAbortCount(side, bgId, 1);
      await Bun.sleep(350);
      const abortsSettled = await traceAbortReasons(side, bgId);

      // Next turn on THAT SAME chat: exactly one restart -> coldReason === "assistant_permissions", 0 cards in Full.
      const afterBg = await bgChat.runTurn(`ASSISTANT: set {"changes":[{"key":"device_name","value":"${valueName}"}]}`);
      const afterBgRoute = await latestUsageCold(side, "__assistant__", bgId);
      const deviceAfterBg = await latestSettingChange(side);

      return {
        firstDoneCold: doneCold(firstDone),
        abortsWhileBgRunning,
        followupDoneCold: doneCold(followupDone),
        abortsAfterBgIdle,
        abortsSettled,
        afterBgColdWs: doneCold(afterBg.done),
        afterBgColdRoute: afterBgRoute,
        afterBgCards: afterBg.newCards.length,
        deviceAfterBg,
        priorities: await tracePriorities(side, bgId),
      };
    } finally {
      bgChat.ws.close();
    }
  }

  const openBgColdResult = await runBackgroundCase("cold-first", false, "BgColdAfterFull");
  const openBgWarmResult = await runBackgroundCase("warm-first", true, "BgWarmAfterFull");

  return {
    ordinaryUsesAssistantModel: ordinaryState.model === "claude-opus-4-6",
    ordinaryUsesAssistantEffort: ordinaryState.effort === "low",
    asstClaudeState,
    asstCodexState,
    turns: { tAsk, tActOnOwn, tFull, tCleared },
    openIdleResult,
    openBusyResult,
    openBgColdResult,
    openBgWarmResult,
  };
}

const [ts, rs] = [await runSide("ts"), await runSide("rs")];
assert.deepEqual(rs, ts);

// Provider defaults & ordinary chat isolation
assert.equal(rs.ordinaryUsesAssistantModel, false);
assert.equal(rs.ordinaryUsesAssistantEffort, false);
assert.deepEqual(rs.asstClaudeState, { model: "claude-opus-4-6", effort: "low" });
assert.deepEqual(rs.asstCodexState, { model: "o3", effort: "medium" });

// Persona, instructions & startup mode transitions
assert.equal(rs.turns.tAsk.model, "claude-opus-4-6");
assert.equal(rs.turns.tAsk.effort, "low");
assert.equal(rs.turns.tAsk.hasEdit, false);
assert.equal(rs.turns.tAsk.hasWrite, false);
assert.equal(rs.turns.tAsk.hasActOnOwn, false);
assert.equal(rs.turns.tAsk.hasFullMode, false);
assert.equal(rs.turns.tAsk.hasPersona, true);
assert.equal(rs.turns.tAsk.hasPersonaName, true);
assert.equal(rs.turns.tAsk.hasPersonaForm, true);
assert.equal(rs.turns.tAsk.hasPersonaSoul, true);
assert.equal(rs.turns.tAsk.hasUserInstructions, true);
assert.equal(rs.turns.tAsk.sectionOrderValid, true);

assert.equal(rs.turns.tActOnOwn.hasEdit, true);
assert.equal(rs.turns.tActOnOwn.hasWrite, true);
assert.equal(rs.turns.tActOnOwn.hasActOnOwn, true);
assert.equal(rs.turns.tActOnOwn.hasFullMode, false);
assert.equal(rs.turns.tActOnOwn.sectionOrderValid, true);

assert.equal(rs.turns.tFull.hasEdit, true);
assert.equal(rs.turns.tFull.hasWrite, true);
assert.equal(rs.turns.tFull.hasActOnOwn, false);
assert.equal(rs.turns.tFull.hasFullMode, true);
assert.equal(rs.turns.tFull.sectionOrderValid, true);

assert.equal(rs.turns.tCleared.hasEdit, false);
assert.equal(rs.turns.tCleared.hasWrite, false);
assert.equal(rs.turns.tCleared.hasActOnOwn, false);
assert.equal(rs.turns.tCleared.hasFullMode, false);
assert.equal(rs.turns.tCleared.hasPersona, false);
assert.equal(rs.turns.tCleared.hasUserInstructions, false);
assert.equal(rs.turns.tCleared.sectionOrderValid, true);

// Open idle Assistant chat restart + ordinary chat unaffected
assert.deepEqual(rs.openIdleResult.t1Cold, { coldStart: false, coldReason: null });
assert.deepEqual(rs.openIdleResult.ordT1Cold, { coldStart: false, coldReason: null });
assert.deepEqual(rs.openIdleResult.abortsAfterNoopSave, []);
assert.deepEqual(rs.openIdleResult.afterNoopCold, { coldStart: false, coldReason: null });
assert.deepEqual(rs.openIdleResult.idleAbortsAfterFull, ["assistant_permissions"]);
assert.deepEqual(rs.openIdleResult.ordAbortsAfterFull, []);
assert.deepEqual(rs.openIdleResult.t2ColdWs, { coldStart: true, coldReason: "assistant_permissions" });
assert.deepEqual(rs.openIdleResult.t2ColdRoute, { coldStart: true, coldReason: "assistant_permissions" });
assert.equal(rs.openIdleResult.t2Cards, 0);
assert.deepEqual(rs.openIdleResult.deviceAfterIdle, { key: "device_name", approval: "full", after: "IdleAfterFull" });
assert.deepEqual(rs.openIdleResult.t3ColdWs, { coldStart: false, coldReason: null });
assert.deepEqual(rs.openIdleResult.ordT2ColdWs, { coldStart: false, coldReason: null });
assert.deepEqual(rs.openIdleResult.ordT2ColdRoute, { coldStart: false, coldReason: null });
// The restart ends the trace run: the next message opens a fresh one, with no `priority`.
assert.deepEqual(rs.openIdleResult.priorities, [null, "next", null, "next"]);

// Open busy Assistant chat deferred restart -> idle restart -> next turn coldReason + Full permissions
assert.deepEqual(rs.openBusyResult.t1Cold, { coldStart: false, coldReason: null });
assert.equal(rs.openBusyResult.cardTool, "settings_set");
assert.deepEqual(rs.openBusyResult.abortsWhileBusy, []);
assert.deepEqual(rs.openBusyResult.t2ColdWs, { coldStart: false, coldReason: null });
assert.deepEqual(rs.openBusyResult.deviceAfterBusyCard, { key: "device_name", approval: "card", after: "BusyCardApproved" });
assert.deepEqual(rs.openBusyResult.abortsAfterIdle, ["assistant_permissions"]);
assert.deepEqual(rs.openBusyResult.t3ColdWs, { coldStart: true, coldReason: "assistant_permissions" });
assert.deepEqual(rs.openBusyResult.t3ColdRoute, { coldStart: true, coldReason: "assistant_permissions" });
assert.equal(rs.openBusyResult.t3Cards, 0);
assert.deepEqual(rs.openBusyResult.deviceAfterBusyFull, { key: "device_name", approval: "full", after: "BusyAfterFull" });

// Background task outstanding after `done` (both cold-first and warm-first): no early abort, exactly one restart on true idle
for (const [res, valueName] of [[rs.openBgColdResult, "BgColdAfterFull"], [rs.openBgWarmResult, "BgWarmAfterFull"]]) {
  assert.deepEqual(res.firstDoneCold, { coldStart: false, coldReason: null });
  assert.deepEqual(res.abortsWhileBgRunning, []);
  assert.deepEqual(res.followupDoneCold, { coldStart: false, coldReason: null });
  assert.deepEqual(res.abortsAfterBgIdle, ["assistant_permissions"]);
  assert.deepEqual(res.abortsSettled, ["assistant_permissions"]);
  assert.deepEqual(res.afterBgColdWs, { coldStart: true, coldReason: "assistant_permissions" });
  assert.deepEqual(res.afterBgColdRoute, { coldStart: true, coldReason: "assistant_permissions" });
  assert.equal(res.afterBgCards, 0);
  assert.deepEqual(res.deviceAfterBg, { key: "device_name", approval: "full", after: valueName });
}

console.log("PASS p8-assistant-persona (TS==Rust: persona/defaults, startup modes, open idle, busy card & background-task assistant_permissions restart, ordinary unaffected)");
