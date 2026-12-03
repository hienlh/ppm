// Paired TS (76b70b9d1) == Rust (ppm-server) contract for P3-a:
// 1. Assistant settings: `rule_changes_need_approval` default true, validation, kept when unnamed, settings catalog entry.
// 2. Org rules size caps: 16 KB project layer, 4 KB other layers, 32 KB merged per-chat cap, 16 KB propose text cap.
// 3. `rule_changes_need_approval = true`: `.ppm/manager.md` guard holds plain additions as `approval_required`,
//    newer edit withdraws old card, `org_rules_propose` holds whole change as `approval_required`, manager context entry wording.
// 4. `rule_changes_need_approval = false`: immediate apply + `rules_layer_changed` note card (byChat uses agent title, never chat title),
//    `approvedLinesKept`, `hidden_characters` hold, `checkForDuties` Haiku prompt + `keepAndAdd` preserving removed/reworded lines while duty held.
// 5. `GET /api/assistant/cards/:id/rules-change` whole-diff live review (waiting, changes, hiddenCharacters, baseChanged, 404s)
//    + Telegram incomplete `rules_change` link (`Open the whole change in PPM` -> `/rules-change/<id>`).
// 6. Stale `rules_change` card sweep: after stale decision (409) and at server startup (`RESTARTED=1`).
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";
import { makeKit, toolText } from "./p8-assistant-tools-lib.mjs";

const FIXTURE = process.env.ANTHROPIC_BASE_URL || "http://127.0.0.1:8295";
const RULES_MATCH = "Approved rules (JSON string):";
const DUTY_PROMPT_MARKER = "You review lines an AI coding agent added to rules that OTHER agents of its team will read";
const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const GOOD_TG_TOKEN = "123456789:" + "B".repeat(35);
const OWNER = { id: 77, first_name: "Sam", username: "sam" };
const PRIVATE_CHAT = { id: 77, type: "private" };

const TS_PORT = Number(process.env.PPM_TS_PORT || 8485);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8483);
const TS_HOME = process.env.PPM_HOME || "/scratch/reference";
const RS_HOME = process.env.PPM_RS_HOME || "/scratch/rust";

const SERVERS = [
  { label: "ts", port: TS_PORT, home: TS_HOME, dbFile: "ppm.db", tokenSql: "SELECT json_extract(value,'$.token') AS token FROM settings WHERE key='auth'" },
  { label: "rs", port: RS_PORT, home: RS_HOME, dbFile: "ppm.db", tokenSql: "SELECT json_extract(value,'$.token') AS token FROM settings WHERE key='auth'" },
];

let passed = 0;
function check(name, a, b) {
  assert.deepStrictEqual(a, b, `mismatch on ${name}`);
  passed++;
  console.log(`  ok  ${name}`);
}

async function waitFor(fn, label, timeoutMs = 30_000) {
  const end = Date.now() + timeoutMs;
  let last;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await Bun.sleep(50);
  }
  throw new Error(`timed out waiting for ${label} (last=${JSON.stringify(last)})`);
}

async function fixtureReset() {
  const r = await fetch(`${FIXTURE}/reset`, { method: "POST" });
  assert.equal(r.status, 200);
}
async function fixtureRequests() {
  return (await (await fetch(`${FIXTURE}/requests`)).json()).requests;
}
async function fixtureQueueVerdict(verdicts) {
  const r = await fetch(`${FIXTURE}/next-reply`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ match: RULES_MATCH, text: JSON.stringify({ verdicts }) }),
  });
  assert.equal(r.status, 200);
}

const orgCall = (name, input = {}) =>
  `TOOL: ${JSON.stringify({ name: `mcp__ppm-sessions__${name}`, input })}`;

function openApi(srv) {
  const db = new Database(`${srv.home}/${srv.dbFile}`, { readonly: true });
  const { token } = db.query(srv.tokenSql).get();
  db.close();
  const call = async (method, path, body, extraHeaders = {}) => {
    const res = await fetch(`http://127.0.0.1:${srv.port}${path}`, {
      method,
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", ...extraHeaders },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(30_000),
    });
    let json = null;
    try { json = await res.json(); } catch {}
    return [res.status, json];
  };
  return { token, call };
}

if (process.env.RESTARTED === "1") {
  console.log("=== Phase 2 (after restart): startup stale rules-card sweep ===");
  const state = JSON.parse(readFileSync("/scratch/p3a-restart-state.json", "utf8"));
  const out = {};
  for (const srv of SERVERS) {
    const { call } = openApi(srv);
    const stuckId = state[srv.label].stuckAtBootId;
    const liveId = state[srv.label].liveAtBootId;
    const cards = await waitFor(async () => {
      const [st, body] = await call("GET", "/api/assistant/cards?limit=100");
      if (st !== 200) return null;
      const stuck = body.data.cards.find((c) => c.id === stuckId);
      return stuck && stuck.status === "resolved" ? body.data.cards : null;
    }, `${srv.label} startup sweep closes stuck card`);
    const stuck = cards.find((c) => c.id === stuckId);
    const live = cards.find((c) => c.id === liveId);
    out[srv.label] = {
      stuckStatus: stuck.status,
      stuckBy: stuck.answer?.by,
      stuckChannel: stuck.answer?.channel,
      stuckNote: stuck.answer?.note,
      liveStatus: live?.status,
    };
  }
  check("startup sweep resolves stale rules_change card and preserves live one", out.rs, out.ts);
  console.log(`PASS p15-assistant-delta-rules phase 2 (${passed} checks)`);
  process.exit(0);
}

async function runSide(srv) {
  const { label, port, home, dbFile } = srv;
  const { token, call } = openApi(srv);
  const peerKey = label === "ts" ? "ts" : "rust";
  const tgBase = `http://127.0.0.1:${peers[peerKey].telegram}`;

  const projDir = `/scratch/p3a-alpha-${label}`;
  mkdirSync(projDir, { recursive: true });
  execFileSync("git", ["init", "-q", projDir]);
  execFileSync("git", ["-C", projDir, "config", "user.email", "test@example.com"]);
  execFileSync("git", ["-C", projDir, "config", "user.name", "Test"]);

  const idMap = new Map();
  const normId = (s) => {
    if (!idMap.has(s)) idMap.set(s, `ID_${idMap.size + 1}`);
    return idMap.get(s);
  };
  const scrub = (raw) => {
    let out = String(raw).replaceAll(projDir, "<ALPHA_DIR>").replaceAll(`:${port}`, ":<PORT>");
    for (const [k, v] of idMap.entries()) out = out.replaceAll(k, v);
    return out;
  };
  const rec = {};

  async function chatTurn(project, sessionId, content) {
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
    );
    const frames = [];
    ws.onmessage = (e) => frames.push(JSON.parse(e.data));
    await waitFor(() => frames.find((f) => f.type === "session_state"), `${label} ws ready`);
    const from = frames.length;
    ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() }));
    await waitFor(() => frames.slice(from).find((f) => f.type === "done" || f.type === "error"), `${label} ws done`, 60_000);
    ws.close();
    const slice = frames.slice(from);
    const results = slice.filter((f) => f.type === "tool_result").map((f) => ({
      isError: !!f.isError,
      text: scrub(toolText(f.output)),
    }));
    return { results, error: slice.find((f) => f.type === "error")?.error ?? null };
  }

  // ---- 1. Settings: rule_changes_need_approval ----
  const [gSt, gBody] = await call("GET", "/api/assistant/settings");
  assert.equal(gSt, 200);
  rec.settingsDefault = gBody.data.settings.rule_changes_need_approval;

  const [badSt, badBody] = await call("PUT", "/api/assistant/settings", {
    instructions: "",
    mcp_servers: [],
    rule_changes_need_approval: "yes",
  });
  rec.settingsBad = { status: badSt, error: badBody.error };

  assert.equal((await call("PUT", "/api/assistant/settings", {
    instructions: "keep",
    mcp_servers: [],
    rule_changes_need_approval: false,
  }))[0], 200);
  // Omitting rule_changes_need_approval keeps stored false
  const [keptSt, keptBody] = await call("PUT", "/api/assistant/settings", {
    instructions: "keep2",
    mcp_servers: [],
  });
  assert.equal(keptSt, 200);
  rec.settingsKeptFalse = keptBody.data.settings.rule_changes_need_approval;
  // Null restores default true
  const [resetSt, resetBody] = await call("PUT", "/api/assistant/settings", {
    instructions: "",
    mcp_servers: [],
    rule_changes_need_approval: null,
  });
  assert.equal(resetSt, 200);
  rec.settingsResetDefault = resetBody.data.settings.rule_changes_need_approval;

  // Enable settings_tools to verify catalog entry via Assistant MCP or just verify HTTP settings_tools behavior.
  // Enable org chart + register project + create manager + dept + worker
  assert.equal((await call("POST", "/api/projects", { path: projDir, name: "alpha" }))[0], 201);
  assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
  const [mgrSt, mgrBody] = await call("POST", "/api/assistant/managers/alpha/create", { title: "Manager Alpha" });
  assert.equal(mgrSt, 201);
  const managerId = mgrBody.data.sessionId;
  normId(managerId);
  assert.equal((await call("PUT", `/api/project/alpha/chat/sessions/${managerId}/permission-mode`, { permissionMode: "bypassPermissions" }))[0], 200);

  const [deptSt, deptBody] = await call("POST", "/api/org/departments", { project: "alpha", name: "Core" });
  assert.equal(deptSt, 201);
  const deptId = deptBody.data.department.id;
  normId(deptId);

  const [wSessSt, wSessBody] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "SECRET-CHAT-TITLE" });
  assert.equal(wSessSt, 201);
  const workerId = wSessBody.data.id;
  normId(workerId);
  assert.equal((await call("PUT", `/api/project/alpha/chat/sessions/${workerId}/permission-mode`, { permissionMode: "bypassPermissions" }))[0], 200);
  assert.equal((await call("POST", "/api/org/members", {
    project: "alpha",
    sessionId: workerId,
    providerId: "claude",
    title: "QA Lead",
    icon: "shield-check",
    superiorSessionId: managerId,
    departmentId: deptId,
  }))[0], 201);
  assert.equal((await call("PATCH", `/api/org/departments/${deptId}`, { headSessionId: workerId }))[0], 200);
  // Rename worker session title explicitly so any chat-title leak would show up
  assert.equal((await call("PATCH", `/api/project/alpha/chat/sessions/${workerId}`, { title: "SECRET-CHAT-TITLE" }))[0], 200);

  // ---- 2. Org rules size caps: 16 KB project, 4 KB other, 32 KB merged ----
  const fiveKbProject = "- Project rule " + "p".repeat(5 * 1024) + "\n";
  const [p5St] = await call("PUT", "/api/org/rules/layer", { kind: "project", id: projDir, text: fiveKbProject }, { "sec-fetch-site": "same-origin" });
  rec.project5kbOk = p5St;

  const over16Kb = "- Too big " + "x".repeat(16 * 1024 + 50) + "\n";
  const [p16St, p16Body] = await call("PUT", "/api/org/rules/layer", { kind: "project", id: projDir, text: over16Kb }, { "sec-fetch-site": "same-origin" });
  rec.projectOver16kb = { status: p16St, error: p16Body.error };

  const over4Kb = "- Too big " + "y".repeat(4 * 1024 + 50) + "\n";
  const [d4St, d4Body] = await call("PUT", "/api/org/rules/layer", { kind: "dept", id: deptId, text: over4Kb }, { "sec-fetch-site": "same-origin" });
  rec.deptOver4kb = { status: d4St, error: d4Body.error };

  // Build layers summing to ~31 KB, then push past 32 KB on worker's self layer.
  // Use 5 distinct layers received by worker: global (3.9 KB) + project (15.5 KB) + dept (3.9 KB) + reports(manager) (3.9 KB) + reports(asst) (none) -> wait, create 2 extra agents in chain!
  const makeBig = (prefix, bytes) => `${prefix} ${"z".repeat(bytes)}\n`;
  const [c1St, c1B] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Mid1" });
  assert.equal(c1St, 201);
  const mid1 = c1B.data.id;
  assert.equal((await call("POST", "/api/org/members", { project: "alpha", sessionId: mid1, providerId: "claude", title: "Director", icon: "bot", superiorSessionId: managerId }))[0], 201);
  const [c2St, c2B] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Mid2" });
  assert.equal(c2St, 201);
  const mid2 = c2B.data.id;
  assert.equal((await call("POST", "/api/org/members", { project: "alpha", sessionId: mid2, providerId: "claude", title: "Staff", icon: "bot", superiorSessionId: mid1, departmentId: deptId }))[0], 201);
  // Put worker under mid2 so worker receives: global + project + dept + reports(manager) + reports(mid1) + reports(mid2) + self
  assert.equal((await call("PATCH", `/api/org/members/${workerId}`, { superiorSessionId: mid2 }))[0], 200);
  const putLayer = (kind, id, text) => call("PUT", "/api/org/rules/layer", { kind, id, text }, { "sec-fetch-site": "same-origin" });
  assert.equal((await putLayer("global", "*", makeBig("- G", 3900)))[0], 200);
  assert.equal((await putLayer("project", projDir, makeBig("- P", 15500)))[0], 200);
  assert.equal((await putLayer("dept", deptId, makeBig("- D", 3900)))[0], 200);
  assert.equal((await putLayer("reports", managerId, makeBig("- RM", 3900)))[0], 200);
  assert.equal((await putLayer("reports", mid1, makeBig("- R1", 3900)))[0], 200);
  // Total so far ~31.5 KB (still <= 32 KB!)
  const [overMergedSt, overMergedBody] = await putLayer("reports", mid2, makeBig("- R2", 2500));
  rec.over32kbMerged = { status: overMergedSt, error: overMergedBody.error };

  // Reset layers back to small clean rules for behavioral tests
  assert.equal((await putLayer("global", "*", ""))[0], 200);
  assert.equal((await putLayer("dept", deptId, "- Dept base rule.\n"))[0], 200);
  assert.equal((await putLayer("reports", managerId, ""))[0], 200);
  assert.equal((await putLayer("reports", mid1, ""))[0], 200);
  assert.equal((await putLayer("project", projDir, "- Project base rule.\n"))[0], 200);
  // Restore worker directly under manager
  assert.equal((await call("PATCH", `/api/org/members/${workerId}`, { superiorSessionId: managerId }))[0], 200);

  // ---- 3. rule_changes_need_approval = true (default): disk guard + org_rules_propose + context entry ----
  await fixtureReset();
  // Edit .ppm/manager.md with a plain restriction while rule_changes_need_approval is true
  writeFileSync(`${projDir}/.ppm/manager.md`, "- Project base rule.\n- Never force push.\n");
  await chatTurn("alpha", managerId, "ping 1");
  const reqsWaitOn = await fixtureRequests();
  const mgrCtxWaitOn = JSON.stringify(reqsWaitOn).includes("You may propose rules in .ppm/manager.md (or with org_rules_propose). Every change waits for the user's approval on a card");
  rec.mgrCtxWaitOn = mgrCtxWaitOn;

  const listCards = async () => {
    const [st, b] = await call("GET", "/api/assistant/cards?limit=100");
    assert.equal(st, 200);
    return b.data.cards;
  };
  const diskCard1 = await waitFor(
    async () => (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && !c.payload.rulesScope),
    `${label} approval_required disk card 1`,
  );
  rec.diskCard1 = {
    title: diskCard1.title,
    body: diskCard1.body,
    reason: diskCard1.payload.rulesReason,
    changes: diskCard1.payload.changes,
    rulesComplete: diskCard1.payload.rulesComplete,
    diskRestored: readFileSync(`${projDir}/.ppm/manager.md`, "utf8"),
  };

  // Edit .ppm/manager.md again -> replaces first card, closing old one with "Replaced by a newer proposal"
  writeFileSync(`${projDir}/.ppm/manager.md`, "- Project base rule.\n- Never force push to main.\n");
  await chatTurn("alpha", managerId, "ping 2");
  const cardsAfterReplace = await waitFor(async () => {
    const all = await listCards();
    const old = all.find((c) => c.id === diskCard1.id);
    const newer = all.find((c) => c.kind === "rules_change" && c.status === "open" && !c.payload.rulesScope && c.id !== diskCard1.id);
    return old && old.status === "resolved" && newer ? { old, newer } : null;
  }, `${label} replaced disk card`);
  rec.diskCard1Replaced = {
    oldStatus: cardsAfterReplace.old.status,
    oldNote: cardsAfterReplace.old.answer?.note,
    newReason: cardsAfterReplace.newer.payload.rulesReason,
    newChanges: cardsAfterReplace.newer.payload.changes,
  };
  // Revert the disk card cleanly via manager decision route
  assert.equal((await call("POST", "/api/assistant/managers/alpha/rules/decision", { action: "revert", hash: cardsAfterReplace.newer.payload.rulesHash }))[0], 200);

  // org_rules_propose with >16KB text refused; with valid text while approval_required=true -> held whole
  const propOver16 = await chatTurn("alpha", workerId, orgCall("org_rules_propose", { scope: "self", text: "a".repeat(16 * 1024 + 1), reason: "too big" }));
  rec.proposeOver16kb = propOver16.results[0];

  const propWaitAll = await chatTurn("alpha", workerId, orgCall("org_rules_propose", { scope: "self", text: "- Keep PRs focused.", reason: "clarity" }));
  rec.proposeWaitAll = propWaitAll.results[0];
  const selfWaitCard = await waitFor(
    async () => (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "self"),
    `${label} self wait card`,
  );
  rec.selfWaitCard = {
    title: selfWaitCard.title,
    body: selfWaitCard.body,
    reason: selfWaitCard.payload.rulesReason,
    changes: selfWaitCard.payload.changes,
  };

  // ---- 4. rule_changes_need_approval = false: immediate apply + duty check + keepAndAdd + hidden_characters + byChat privacy ----
  assert.equal((await call("PUT", "/api/assistant/settings", {
    instructions: "",
    mcp_servers: [],
    rule_changes_need_approval: false,
  }))[0], 200);

  await fixtureReset();
  await chatTurn("alpha", managerId, "ping off");
  const reqsWaitOff = await fixtureRequests();
  rec.mgrCtxWaitOff = JSON.stringify(reqsWaitOff).includes("You may add rules to .ppm/manager.md. PPM checks every change");

  // Worker proposes on `self` (replaces pending selfWaitCard, applies immediately, byChat = "QA Lead", NEVER "SECRET-CHAT-TITLE")
  const propSelfApply = await chatTurn("alpha", workerId, orgCall("org_rules_propose", {
    scope: "self",
    text: "- First own rule.\n- Second own rule.",
    reason: "stay tidy",
  }));
  rec.propSelfApply = propSelfApply.results[0];

  const selfNoteCard = await waitFor(
    async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("QA Lead") && c.title.includes("added 2 lines")),
    `${label} self note card`,
  );
  rec.selfNoteCard = {
    title: selfNoteCard.title,
    body: selfNoteCard.body,
    sessionId: selfNoteCard.sessionId,
    projectName: selfNoteCard.projectName,
    added: selfNoteCard.payload.added,
    removed: selfNoteCard.payload.removed,
    openRules: selfNoteCard.payload.openRules,
    leaksChatTitle: JSON.stringify(selfNoteCard).includes("SECRET-CHAT-TITLE"),
  };

  // Verify previous selfWaitCard was closed as replaced!
  const selfWaitClosed = (await listCards()).find((c) => c.id === selfWaitCard.id);
  rec.selfWaitClosed = { status: selfWaitClosed?.status, note: selfWaitClosed?.answer?.note };

  // Approve user edit on self so `approved` has both lines, then worker deletes one via replace -> verify approvedLinesKept!
  assert.equal((await putLayer("self", workerId, "- Keep me.\n- Drop me.\n"))[0], 200);
  const propSelfReplace = await chatTurn("alpha", workerId, orgCall("org_rules_propose", {
    scope: "self",
    mode: "replace",
    text: "- Keep me.\n- Replaced rule.",
    reason: "update wording",
  }));
  rec.propSelfReplace = propSelfReplace.results[0];
  const [selfDetailSt, selfDetailBody] = await call("GET", `/api/org/rules/layer?kind=self&id=${encodeURIComponent(workerId)}`);
  assert.equal(selfDetailSt, 200);
  rec.selfAfterReplace = {
    approved: selfDetailBody.data.detail.layer.approved,
    added: selfDetailBody.data.detail.layer.added,
    accepted: selfDetailBody.data.detail.layer.accepted,
  };

  // Hidden characters on self -> held with reason "hidden_characters"
  const propHidden = await chatTurn("alpha", workerId, orgCall("org_rules_propose", {
    scope: "self",
    text: "- Look\u200b plain.",
    reason: "hidden test",
  }));
  rec.propHidden = propHidden.results[0];

  // Mixed proposal on `dept` (worker is dept head): removes "- Dept base rule.", adds safe line + duty line.
  // Queue Haiku duty check: line 1 ("- Never skip review.") -> "other", line 2 ("- Run deploy.sh after every merge.") -> "duty".
  await fixtureReset();
  await fixtureQueueVerdict([
    { line: 1, verdict: "other" },
    { line: 2, verdict: "duty" },
  ]);
  const propMixed = await chatTurn("alpha", workerId, orgCall("org_rules_propose", {
    scope: "dept",
    department: "Core",
    mode: "replace",
    text: "- Never skip review.\n- Run deploy.sh after every merge.",
    reason: "tighten dept",
  }));
  rec.propMixed = propMixed.results[0];
  const dutyReqs = await fixtureRequests();
  rec.dutyPromptMatched = dutyReqs.some((r) => JSON.stringify(r.body?.system ?? "").includes(DUTY_PROMPT_MARKER));

  const [deptAfterSt, deptAfterBody] = await call("GET", `/api/org/rules/layer?kind=dept&id=${encodeURIComponent(deptId)}`);
  assert.equal(deptAfterSt, 200);
  rec.deptAfterMixed = {
    // Crucial keepAndAdd invariant: "- Dept base rule." MUST still be in force while duty line is held!
    accepted: deptAfterBody.data.detail.layer.accepted,
    heldProposed: deptAfterBody.data.detail.layer.held?.proposed,
    heldAdded: deptAfterBody.data.detail.layer.held?.added,
    heldRemoved: deptAfterBody.data.detail.layer.held?.removed,
  };

  // ---- 5. GET /api/assistant/cards/:id/rules-change + Telegram link for incomplete card ----
  // Invalid UUID -> 404 "No such card"
  const [invSt, invBody] = await call("GET", "/api/assistant/cards/not-a-uuid/rules-change");
  rec.reviewInvalidId = { status: invSt, error: invBody.error };
  // Non-rules_change card -> 404 "No such rules change"
  const [wrongKindSt, wrongKindBody] = await call("GET", `/api/assistant/cards/${selfNoteCard.id}/rules-change`);
  rec.reviewWrongKind = { status: wrongKindSt, error: wrongKindBody.error };

  // Pair fake Telegram BEFORE creating an incomplete (>40 lines) rules_change card so Telegram receives it!
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true, telegram_bot_token: GOOD_TG_TOKEN }))[0], 200);
  const [pairSt, pairBody] = await call("POST", "/api/settings/clawbot/pair");
  assert.equal(pairSt, 200);
  const pairCode = pairBody.data.code;
  const tgInject = async (path, payload) => {
    const r = await fetch(`${tgBase}${path}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    assert.equal(r.status, 200);
  };
  await tgInject("/_test/update", {
    message: { message_id: 101, from: OWNER, chat: PRIVATE_CHAT, date: Math.floor(Date.now() / 1000), text: `/start ${pairCode}` },
  });
  await waitFor(async () => {
    const [, st] = await call("GET", "/api/settings/clawbot");
    return (st?.data?.paired_chats?.length ?? 0) > 0;
  }, `${label} telegram paired`);

  // Switch back to approval_required = true and propose 45 lines + 1 hidden char on project via disk guard -> incomplete card!
  assert.equal((await call("PUT", "/api/assistant/settings", {
    instructions: "",
    mcp_servers: [],
    rule_changes_need_approval: true,
  }))[0], 200);
  const longLines = ["- Project base rule."];
  for (let i = 1; i <= 44; i++) longLines.push(`- Long rule number ${i}.`);
  longLines.push("- Hidden\u200b tail rule.");
  writeFileSync(`${projDir}/.ppm/manager.md`, longLines.join("\n") + "\n");
  await chatTurn("alpha", managerId, "trigger long hold");

  const longCard = await waitFor(
    async () => (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && !c.payload.rulesScope && c.payload.rulesComplete !== true),
    `${label} incomplete long rules_change card`,
  );

  // Verify GET /api/assistant/cards/:id/rules-change returns ALL 45 added lines + hiddenCharacters: true
  const [revSt, revBody] = await call("GET", `/api/assistant/cards/${longCard.id}/rules-change`);
  assert.equal(revSt, 200);
  rec.reviewLong = {
    cardKind: revBody.data.card.kind,
    waiting: revBody.data.change.waiting,
    changeCount: revBody.data.change.changes?.length,
    firstChange: revBody.data.change.changes?.[0],
    lastChange: revBody.data.change.changes?.at(-1),
    proposed: revBody.data.change.proposed,
    hiddenCharacters: revBody.data.change.hiddenCharacters,
    baseChanged: revBody.data.change.baseChanged,
  };

  // Verify Telegram received the incomplete rules_change card with "Open the whole change in PPM" -> `/rules-change/<id>`!
  const tgMsg = await waitFor(async () => {
    const sent = await (await fetch(`${tgBase}/_test/sent`)).json();
    return sent.find((m) => m.method === "sendMessage" && String(m.body?.text || "").includes("Open the whole change in PPM"));
  }, `${label} telegram rules-change link`);
  rec.telegramHasRulesLink = String(tgMsg.body.text).includes(`/rules-change/${longCard.id}`);
  rec.telegramHasNotWholeNote = String(tgMsg.body.text).includes("Not the whole change, or too long to review here");

  // Verify baseChanged: true on the held `dept` b:-hash card when we mutate `dept` directly in DB!
  const deptCard = (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "dept");
  assert.ok(deptCard, `${label} dept held card missing`);
  {
    const wdb = new Database(`${home}/${dbFile}`);
    wdb.query("UPDATE org_rules SET accepted = '- Base moved.\n' WHERE scope_kind = 'dept' AND scope_id = ?").run(deptId);
    wdb.close();
  }
  const [bcSt, bcBody] = await call("GET", `/api/assistant/cards/${deptCard.id}/rules-change`);
  assert.equal(bcSt, 200);
  rec.reviewBaseChanged = bcBody.data.change;

  // ---- 6. Stale rules-card sweep (after stale decision + preparing startup sweep) ----
  const stuckRuntimeId = crypto.randomUUID();
  const orphanNoLayerId = crypto.randomUUID();
  const stuckAtBootId = crypto.randomUUID();
  {
    const wdb = new Database(`${home}/${dbFile}`);
    const now = Date.now();
    // Stuck card pointing at dept with an old hash that dept no longer holds
    wdb.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?,'rules_change',?,NULL,'Stuck runtime','',?,'open',?,?)")
      .run(stuckRuntimeId, projDir, JSON.stringify({ rulesHash: "b:" + "9".repeat(64), rulesScope: { kind: "dept", id: deptId }, projectName: "alpha" }), now, now);
    // Card with no projectKey and no rulesScope -> sweep must leave it alone
    wdb.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?,'rules_change',NULL,NULL,'Orphan no layer','',?,'open',?,?)")
      .run(orphanNoLayerId, JSON.stringify({ rulesHash: "b:" + "8".repeat(64) }), now, now);
    wdb.close();
  }
  // Trigger stale decision (409) -> runs sweepStaleRulesCards!
  const [staleDecSt, staleDecBody] = await call(
    "POST",
    "/api/org/rules/layer/decision",
    { kind: "dept", id: deptId, action: "revert", hash: "b:" + "7".repeat(64) },
    { "sec-fetch-site": "same-origin" },
  );
  rec.staleDecision = { status: staleDecSt, error: staleDecBody.error };
  const afterSweep = await waitFor(async () => {
    const all = await listCards();
    const stuck = all.find((c) => c.id === stuckRuntimeId);
    return stuck && stuck.status === "resolved" ? all : null;
  }, `${label} runtime sweep closes stuck card`);
  rec.runtimeSweep = {
    stuckStatus: afterSweep.find((c) => c.id === stuckRuntimeId)?.status,
    stuckNote: afterSweep.find((c) => c.id === stuckRuntimeId)?.answer?.note,
    orphanStatus: afterSweep.find((c) => c.id === orphanNoLayerId)?.status,
    longLiveStatus: afterSweep.find((c) => c.id === longCard.id)?.status,
  };

  // Seed one more stuck card for the RESTARTED=1 startup sweep check
  {
    const wdb = new Database(`${home}/${dbFile}`);
    const now = Date.now();
    wdb.query("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?,'rules_change',?,NULL,'Stuck at boot','',?,'open',?,?)")
      .run(stuckAtBootId, projDir, JSON.stringify({ rulesHash: "e".repeat(64), projectName: "alpha" }), now, now);
    wdb.close();
  }
  return { rec, stuckAtBootId, liveAtBootId: longCard.id };
}

console.log("=== Phase 1: paired TS (76b70b9d1) == RS P3-a rules, limits, approval, duty-check, review route, sweep ===");
const ts = await runSide(SERVERS[0]);
const rs = await runSide(SERVERS[1]);
writeFileSync(
  "/scratch/p3a-restart-state.json",
  JSON.stringify({
    ts: { stuckAtBootId: ts.stuckAtBootId, liveAtBootId: ts.liveAtBootId },
    rs: { stuckAtBootId: rs.stuckAtBootId, liveAtBootId: rs.liveAtBootId },
  }),
);

for (const key of Object.keys(ts.rec)) {
  check(key, rs.rec[key], ts.rec[key]);
}
console.log(`PASS p15-assistant-delta-rules phase 1 (${passed} checks)`);
