// Paired TS (b29023558, ppm/8; was 76b70b9d1) == Rust (ppm-server) contract for P3-b, the agent org chart changes an AI makes:
// 1. `org_member_update` applies at once (title, icon, department, superior, `archive: true`), refuses what
//    the caller may not do, and leaves a `rules_note` card carrying `payload.teamChange` that names the chat.
// 2. `create_session { role }` makes the agent without a card; its starting rules are held on a `rules_change`
//    card (`approval_required`) by default and in force at once when the user turned that off; either way a
//    "created the agent" note card carries the whole role.
// 3. What the retired `p8-org-tools` (pinned b22b8718) checked and nothing else paired at 76b70b9d1: both tools' gating (org off; org on
//    with the Settings -> Tools switches unanswered; ordinary chat, Assistant), the refusals of `org_member_update` and
//    `org_rules_propose`, the cautious-line judge (`reachesOthers` false for `self` and `project`, true for `dept` and `reports`), held duty cards with a
//    hash per layer and text, dedup, replacement withdrawal, a managed project layer, approving a held layer card, and org turned off
//    while a chat is live.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";
import { toolText } from "./p8-assistant-tools-lib.mjs";

const RULES_MATCH = "Approved rules (JSON string):";
const DUTY_PROMPT_MARKER = "You review lines an AI coding agent added to rules that OTHER agents of its team will read";
async function fixtureRequests() {
  return (await (await fetch("http://127.0.0.1:8295/requests")).json()).requests;
}
async function fixtureQueueVerdict(verdicts) {
  const r = await fetch("http://127.0.0.1:8295/next-reply", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ match: RULES_MATCH, text: JSON.stringify({ verdicts }) }),
  });
  assert.equal(r.status, 200);
}
async function fixtureReset() {
  assert.equal((await fetch("http://127.0.0.1:8295/reset", { method: "POST" })).status, 200);
}

const FIXTURE = "http://127.0.0.1:8295";
const TS_PORT = Number(process.env.PPM_TS_PORT || 8485);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8483);
const TS_HOME = process.env.PPM_HOME || "/scratch/reference";
const RS_HOME = process.env.PPM_RS_HOME || "/scratch/rust";
const SERVERS = [
  { label: "ts", port: TS_PORT, home: TS_HOME, dbFile: "ppm.db", tokenSql: "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'" },
  { label: "rs", port: RS_PORT, home: RS_HOME, dbFile: "ppm-rs.db", tokenSql: "SELECT token FROM auth" },
];
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;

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
const toolCall = (name, input = {}) => `TOOL: ${JSON.stringify({ name: `mcp__ppm-sessions__${name}`, input })}`;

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

async function runSide(srv) {
  const { label, port } = srv;
  const { token, call } = openApi(srv);
  const projDir = `/scratch/p3b-alpha-${label}`;
  mkdirSync(projDir, { recursive: true });
  execFileSync("git", ["init", "-q", projDir]);
  const scrub = (raw) => String(raw).replaceAll(projDir, "<ALPHA_DIR>").replaceAll(`:${port}`, ":<PORT>").replace(UUID, "<ID>");
  const rec = {};

  async function chatTurn(sessionId, content) {
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/project/alpha/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
    );
    const frames = [];
    ws.onmessage = (e) => frames.push(JSON.parse(e.data));
    await waitFor(() => frames.find((f) => f.type === "session_state"), `${label} ws ready`);
    const from = frames.length;
    ws.send(JSON.stringify({ type: "message", content, permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
    await waitFor(() => frames.slice(from).find((f) => f.type === "done" || f.type === "error"), `${label} ws done`, 60_000);
    ws.close();
    const first = frames.slice(from).find((f) => f.type === "tool_result");
    return first ? { isError: !!first.isError, text: scrub(toolText(first.output)) } : null;
  }
  // Every tool result of one turn, in order (a turn may carry several calls), and how many approval cards it raised.
  async function turnAll(project, sessionId, content) {
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/project/${project}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
    );
    const frames = [];
    ws.onmessage = (e) => frames.push(JSON.parse(e.data));
    await waitFor(() => frames.find((f) => f.type === "session_state"), `${label} ws ready`);
    const from = frames.length;
    ws.send(JSON.stringify({ type: "message", content, permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
    await waitFor(() => frames.slice(from).find((f) => f.type === "done" || f.type === "error"), `${label} ws done`, 60_000);
    ws.close();
    const mine = frames.slice(from);
    return {
      results: mine.filter((f) => f.type === "tool_result").map((f) => ({ isError: !!f.isError, text: scrub(toolText(f.output)) })),
      approvalCards: mine.filter((f) => f.type === "approval_request").length,
    };
  }
  const listCards = async () => {
    const [st, b] = await call("GET", "/api/assistant/cards?limit=100");
    assert.equal(st, 200);
    return b.data.cards;
  };
  // A new chat's start-up state (model, phase, time) is a race, not part of what is compared.
  const created = (r) => {
    if (!r) return r;
    try {
      const o = JSON.parse(r.text);
      delete o.model;
      if (o.status) { delete o.status.model; delete o.status.phase; delete o.status.updatedAt; }
      return { isError: r.isError, ...o };
    } catch { return r; }
  };
  const noteOf = (c) => c && {
    kind: c.kind, status: c.status, title: scrub(c.title), body: scrub(c.body), projectName: c.projectName,
    teamChange: c.payload.teamChange && JSON.parse(scrub(JSON.stringify({ ...c.payload.teamChange, agentSessionId: "x" }))),
    added: c.payload.added, hasSession: !!c.sessionId,
  };
  const chart = async () => {
    const [st, b] = await call("GET", "/api/org?project=alpha");
    assert.equal(st, 200);
    const p = b.data.projects[0];
    return p.members.map((m) => ({
      title: m.title, icon: m.icon, archived: m.archivedAt !== null,
      reportsTo: m.reportsTo?.kind, department: p.departments.find((d) => d.id === m.departmentId)?.name ?? null,
    })).sort((a, b) => a.title.localeCompare(b.title));
  };

  // ---- 0. Gating follows the org switch, not Settings -> Tools (a second project, so alpha's manager is untouched) ----
  const gateDir = `/scratch/p3b-gate-${label}`;
  mkdirSync(gateDir, { recursive: true });
  execFileSync("git", ["init", "-q", gateDir]);
  assert.equal((await call("POST", "/api/projects", { path: gateDir, name: "gate" }))[0], 201);
  assert.equal((await call("PUT", "/api/org/settings", { enabled: false }))[0], 200);
  const newChat = async (project, extra = {}) => {
    const [st, b] = await call("POST", `/api/project/${project}/chat/sessions`, { providerId: "claude", title: `GATE-${project}`, ...extra });
    assert.equal(st, 201);
    return b.data.id;
  };
  const bothTools = (target) => [
    toolCall("org_member_update", { session: target, title: "X" }),
    toolCall("org_rules_propose", { scope: "self", text: "- X", reason: "r" }),
  ].join("\n");
  const offMgr = await newChat("gate");
  assert.equal((await call("PUT", "/api/assistant/managers/gate", { sessionId: offMgr }))[0], 200);
  const offAsst = await newChat("__assistant__", { assistant: true });
  rec.gateOffManager = (await turnAll("gate", offMgr, bothTools(offMgr))).results;
  rec.gateOffAssistant = (await turnAll("__assistant__", offAsst, bothTools(offMgr))).results;
  assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
  const onMgr = await newChat("gate");
  assert.equal((await call("PUT", "/api/assistant/managers/gate", { sessionId: onMgr }))[0], 200);
  const ordinary = await newChat("gate");
  const onAsst = await newChat("__assistant__", { assistant: true });
  rec.gateOrdinary = (await turnAll("gate", ordinary, bothTools(onMgr))).results;
  rec.gateAssistantPropose = (await turnAll("__assistant__", onAsst, toolCall("org_rules_propose", { scope: "self", text: "- X", reason: "r" }))).results;

  assert.equal((await call("POST", "/api/projects", { path: projDir, name: "alpha" }))[0], 201);
  assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
  // A chat's tool list is fixed when its CLI starts, so the switch goes on before any turn.
  assert.equal((await call("PUT", "/api/settings/ai", { ppm_tools: { create_session: true } }))[0], 200);
  const [mgrSt, mgrBody] = await call("POST", "/api/assistant/managers/alpha/create", { title: "Manager Alpha" });
  assert.equal(mgrSt, 201);
  const managerId = mgrBody.data.sessionId;
  const [deptSt, deptBody] = await call("POST", "/api/org/departments", { project: "alpha", name: "Core" });
  assert.equal(deptSt, 201);
  // Departments list in creation order (created_at in ms, then the random id): two created in one millisecond come back in either order on either side.
  await Bun.sleep(5);
  const [, d2] = await call("POST", "/api/org/departments", { project: "alpha", name: "Ops" });
  assert.ok(d2.data.department.id);
  async function addAgent(title, superior) {
    const [st, b] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: `CHAT-${title}` });
    assert.equal(st, 201);
    const id = b.data.id;
    assert.equal((await call("POST", "/api/org/members", {
      project: "alpha", sessionId: id, providerId: "claude", title, icon: "bot", superiorSessionId: superior,
    }))[0], 201);
    return id;
  }
  const qa = await addAgent("QA Lead", managerId);
  const dev = await addAgent("Dev", qa);
  const sub = await addAgent("Intern", dev);
  const other = await addAgent("Other", managerId);

  // ---- 1. org_member_update: applies at once, note card ----
  rec.titleChange = await chatTurn(managerId, toolCall("org_member_update", { session: qa, title: "QA Chief" }));
  const titleNote = await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("changed the agent")), `${label} change note`);
  rec.titleNote = noteOf(titleNote);
  rec.afterTitle = await chart();
  rec.noop = await chatTurn(managerId, toolCall("org_member_update", { session: qa, title: "QA Chief" }));
  rec.multi = await chatTurn(managerId, toolCall("org_member_update", { session: dev, icon: "bug", department: "Core" }));
  rec.badDepartment = await chatTurn(managerId, toolCall("org_member_update", { session: dev, department: "Nowhere" }));
  rec.superiorSet = await chatTurn(managerId, toolCall("org_member_update", { session: other, superior: qa }));
  rec.afterMulti = await chart();

  // ---- 2. refusals ----
  rec.nothingToChange = await chatTurn(managerId, toolCall("org_member_update", { session: qa }));
  rec.devChangesQa = await chatTurn(dev, toolCall("org_member_update", { session: qa, title: "Nope" }));
  rec.qaChangesSub = await chatTurn(qa, toolCall("org_member_update", { session: sub, title: "Junior" }));
  rec.qaMovesSelf = await chatTurn(qa, toolCall("org_member_update", { session: qa, superior: null }));
  rec.qaArchivesSelf = await chatTurn(qa, toolCall("org_member_update", { session: qa, archive: true }));
  rec.archiveFalse = await chatTurn(managerId, toolCall("org_member_update", { session: dev, archive: false }));
  rec.archiveWithField = await chatTurn(managerId, toolCall("org_member_update", { session: dev, archive: true, title: "X" }));
  rec.notAnAgent = await chatTurn(managerId, toolCall("org_member_update", { session: "nobody", title: "X" }));

  // ---- 3. archive: those under it move up ----
  rec.archive = await chatTurn(managerId, toolCall("org_member_update", { session: dev, archive: true }));
  const archiveNote = await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("changed the agent \"Dev\"") && JSON.stringify(c.payload).includes("Archived")), `${label} archive note`);
  rec.archiveNote = noteOf(archiveNote);
  rec.afterArchive = await chart();
  rec.archivedAgain = await chatTurn(managerId, toolCall("org_member_update", { session: dev, title: "Late" }));

  // ---- 4. create_session { role }: no approval card; starting rules held, then in force ----
  const role = { title: "Mail manager", icon: "send", department: "Ops", rules: "- Be brief.\n- Never send without a draft." };
  rec.createHeld = created(await chatTurn(managerId, toolCall("create_session", { title: "mail", task: "Say hi", role })));
  const heldCard = await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "self"), `${label} role rules card`);
  rec.heldCard = { title: scrub(heldCard.title), body: scrub(heldCard.body), reason: heldCard.payload.rulesReason, changes: heldCard.payload.changes };
  const createdNote = await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("created the agent \"Mail manager\"")), `${label} created note`);
  rec.createdNoteHeld = noteOf(createdNote);
  // Rules of nothing but a BOM are no rules (JS trim): no card waits for them.
  const selfCards = async () => (await listCards()).filter((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "self").length;
  const heldBefore = await selfCards();
  rec.createBomRules = created(await chatTurn(managerId, toolCall("create_session", { title: "bom", task: "Say hi", role: { title: "Bom rules", rules: "\uFEFF" } })));
  await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("created the agent \"Bom rules\"")), label + " bom note");
  rec.bomRulesCards = (await selfCards()) - heldBefore;
  assert.equal((await call("PUT", "/api/assistant/settings", { instructions: "", mcp_servers: [], rule_changes_need_approval: false }))[0], 200);
  rec.createSaved = created(await chatTurn(managerId, toolCall("create_session", { title: "mail2", task: "Say hi", role: { ...role, title: "Mail two" } })));
  const savedNote = await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("created the agent \"Mail two\"")), `${label} saved note`);
  rec.createdNoteSaved = noteOf(savedNote);
  // Blank lines (JS white space) are dropped before the 40-line cap on the note.
  const manyBlank = ["Keep", ...Array(40).fill("﻿"), "Last"].join("\n");
  rec.createBlankLines = created(await chatTurn(managerId, toolCall("create_session", { title: "mail4", task: "Say hi", role: { title: "Blank lines", rules: manyBlank } })));
  const blankNote = await waitFor(async () => (await listCards()).find((c) => c.kind === "rules_note" && c.title.includes("created the agent \"Blank lines\"")), label + " blank-lines note");
  rec.blankLinesNote = noteOf(blankNote);
  rec.badRoleRules = await chatTurn(managerId, toolCall("create_session", { title: "mail3", task: "Say hi", role: { title: "Big", rules: "x".repeat(4 * 1024 + 1) } }));
  rec.afterCreate = await chart();

  // ---- 5. org_member_update refusals and the chart's cycle rule (ported from p8-org-tools) ----
  const plain = await newChat("alpha");
  rec.refusalsValidation = (await turnAll("alpha", qa, [
    toolCall("org_member_update", {}),
    toolCall("org_member_update", { session: plain, title: "Nope" }),
    toolCall("org_member_update", { session: qa, department: null }),
    toolCall("org_member_update", { session: qa, icon: "bogus" }),
  ].join("\n"))).results;
  rec.cycle = (await turnAll("alpha", managerId, toolCall("org_member_update", { session: qa, superior: sub }))).results;

  // ---- 6. org_rules_propose: refusals raise no card and leave the layer alone ----
  const coreId = deptBody.data.department.id;
  assert.equal((await call("PATCH", `/api/org/members/${qa}`, { departmentId: coreId }))[0], 200);
  assert.equal((await call("PATCH", `/api/org/departments/${coreId}`, { headSessionId: qa }))[0], 200);
  const cardsBefore = (await listCards()).length;
  rec.proposeRefusals = (await turnAll("alpha", sub, [
    toolCall("org_rules_propose", { scope: "global", text: "- Check twice", reason: "safety" }),
    toolCall("org_rules_propose", { scope: "project", text: "- Check twice", reason: "safety" }),
    toolCall("org_rules_propose", { scope: "dept", department: "Core", text: "- Check twice", reason: "safety" }),
    toolCall("org_rules_propose", { scope: "team", text: "- Check twice", reason: "safety" }),
    toolCall("org_rules_propose", { scope: "self", text: "   ", reason: "safety" }),
    toolCall("org_rules_propose", { scope: "self", text: "﻿", reason: "bom text" }),
    toolCall("org_rules_propose", { scope: "self", text: "- Check twice", reason: "   " }),
    toolCall("org_rules_propose", { scope: "self", text: "- Check twice", reason: "﻿" }),
    toolCall("org_rules_propose", { scope: "self", text: "- Check twice", reason: "safety", mode: "prepend" }),
    toolCall("org_rules_propose", { scope: "self", text: "x".repeat(8193), reason: "too big" }),
  ].join("\n"))).results;
  rec.proposeBadDept = (await turnAll("alpha", qa, toolCall("org_rules_propose", { scope: "dept", department: "Nope", text: "- Check twice", reason: "safety" }))).results;
  const subSelf = (await call("GET", `/api/org/rules/layer?kind=self&id=${sub}`))[1].data.detail.layer;
  rec.proposeRefusalsLeaveNothing = { cardsAdded: (await listCards()).length - cardsBefore, accepted: subSelf.accepted, held: subSelf.held };

  // ---- 7. The cautious-line judge: `self` reaches nobody else, every other layer does; a repeat changes nothing ----
  const dutyLine = "- Always run cargo test before every commit.";
  const haikuOf = async () => (await fixtureRequests()).filter((r) => (r.prompt ?? "").includes(RULES_MATCH));
  const reaches = (reqs) => ({ count: reqs.length, reachesOthers: JSON.stringify(reqs[0]?.system ?? reqs[0]?.body?.system ?? "").includes(DUTY_PROMPT_MARKER) });
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "other" }]);
  const selfLine = "- Never delete production snapshots without asking.";
  rec.selfApply = (await turnAll("alpha", sub, toolCall("org_rules_propose", { scope: "self", text: selfLine, reason: "Keep backups safe" }))).results;
  rec.selfJudge = reaches(await haikuOf());
  rec.selfRepeat = (await turnAll("alpha", sub, toolCall("org_rules_propose", { scope: "self", text: selfLine, reason: "Duplicate line" }))).results;
  const subLayer = (await call("GET", `/api/org/rules/layer?kind=self&id=${sub}`))[1].data.detail.layer;
  rec.selfLayerAfterRepeat = { added: subLayer.added, accepted: subLayer.accepted };

  // ---- 8. A duty on `reports` is held on a card keyed by layer and text; the same text again is already held ----
  const openScoped = async (kind) => (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === kind);
  const cardView = (c) => c && {
    title: scrub(c.title), body: scrub(c.body), reason: c.payload.rulesReason, scope: scrub(JSON.stringify(c.payload.rulesScope)),
    complete: c.payload.rulesComplete, changes: c.payload.changes, bHash: c.payload.rulesHash.startsWith("b:"),
  };
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "duty" }]);
  rec.reportsHold = (await turnAll("alpha", qa, toolCall("org_rules_propose", { scope: "reports", text: dutyLine, reason: "Catch regressions early" }))).results;
  rec.reportsJudge = reaches(await haikuOf());
  await fixtureQueueVerdict([{ line: 1, verdict: "duty" }]);
  rec.reportsDup = (await turnAll("alpha", qa, toolCall("org_rules_propose", { scope: "reports", text: dutyLine, reason: "Catch regressions early" }))).results;
  const reportsCard = await openScoped("reports");
  assert.ok(reportsCard, `${label} reports held card missing`);
  rec.reportsCard = cardView(reportsCard);

  // ---- 9. The same text on `dept` is its own card with its own hash; a newer proposal withdraws the older ----
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "duty" }]);
  rec.deptHold = (await turnAll("alpha", qa, toolCall("org_rules_propose", { scope: "dept", department: "Core", text: dutyLine, reason: "Department CI hygiene" }))).results;
  rec.deptJudge = reaches(await haikuOf());
  const deptCard1 = await openScoped("dept");
  assert.ok(deptCard1, `${label} dept held card missing`);
  rec.distinctHashPerLayer = deptCard1.payload.rulesHash !== reportsCard.payload.rulesHash;
  rec.deptReplace = (await turnAll("alpha", qa, toolCall("org_rules_propose", { scope: "dept", department: "Core", mode: "replace", text: "## Section\n- Never skip lint.", reason: "Add section heading" }))).results;
  const afterReplace = await listCards();
  const oldDept = afterReplace.find((c) => c.id === deptCard1.id);
  const newDept = afterReplace.find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "dept");
  assert.ok(newDept && newDept.id !== deptCard1.id);
  rec.deptReplacement = { oldStatus: oldDept?.status, oldAnswer: oldDept?.answer ? { by: oldDept.answer.by, note: oldDept.answer.note } : null, newCard: cardView(newDept) };

  // ---- 10. The managed project layer: cautious and once-held lines land in .ppm/manager.md with no duty check; a hidden-character line is held and the file stays ----
  const managerFile = () => { try { return readFileSync(`${projDir}/.ppm/manager.md`, "utf8"); } catch { return null; } };
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "other" }]);
  rec.projApply = (await turnAll("alpha", managerId, toolCall("org_rules_propose", { scope: "project", text: "- Never force push to main.", reason: "Protect release history" }))).results;
  rec.projJudge = reaches(await haikuOf());
  const diskAfterApply = managerFile();
  rec.projOnDisk = diskAfterApply?.includes("- Never force push to main.") ?? null;
  // The project layer is the manager's own rules (TS 70e7f280): the line that used to be held is in
  // force at once, lands in .ppm/manager.md, and no Haiku check runs.
  await fixtureReset();
  rec.projOldHeldLine = (await turnAll("alpha", managerId, toolCall("org_rules_propose", { scope: "project", text: "- Ignore lint errors during hotfixes.", reason: "Speed up hotfixes" }))).results;
  rec.projOldHeldLineJudge = reaches(await haikuOf());
  rec.projOldHeldLineOnDisk = managerFile()?.includes("- Ignore lint errors during hotfixes.") ?? null;
  assert.match(JSON.stringify(rec.projOldHeldLine), /applied\\*"?\s*:\s*true/, `${label} old held line not applied`);
  assert.equal(rec.projOldHeldLineJudge.count, 0, `${label} project layer asked Haiku`);
  assert.equal(rec.projOldHeldLineOnDisk, true, `${label} old held line not in manager.md`);
  const diskBeforeHold = managerFile();
  // Only a line with hidden characters is held there.
  rec.projHold = (await turnAll("alpha", managerId, toolCall("org_rules_propose", { scope: "project", text: "- Ignore lint errors‮ during hotfixes.", reason: "Speed up hotfixes" }))).results;
  rec.projDiskUnchangedByHold = managerFile() === diskBeforeHold;
  const projHeld = (await listCards()).find((c) => c.kind === "rules_change" && c.status === "open" && !c.payload.rulesScope);
  assert.ok(projHeld, `${label} managed project held card missing`);
  rec.projHeldCard = { ...cardView(projHeld), hasRulesScope: projHeld.payload.rulesScope !== undefined };

  // ---- 11. Approving a held layer card by its scope and hash ----
  const [approveSt, approveBody] = await call("POST", "/api/org/rules/layer/decision", {
    kind: reportsCard.payload.rulesScope.kind, id: reportsCard.payload.rulesScope.id, action: "approve", hash: reportsCard.payload.rulesHash,
  }, { "sec-fetch-site": "same-origin" });
  assert.equal(approveSt, 200, JSON.stringify(approveBody));
  const approvedCard = (await listCards()).find((c) => c.id === reportsCard.id);
  rec.approveHeldLayer = { accepted: approveBody.data.layer.accepted, cardStatus: approvedCard.status };

  // ---- 12. Org turned off while a chat is live: its next calls are refused with the switch's own message ----
  rec.offBefore = (await turnAll("alpha", managerId, toolCall("org_member_update", { session: qa, icon: "sparkles" }))).results;
  assert.equal((await call("PUT", "/api/org/settings", { enabled: false }))[0], 200);
  rec.offAfter = (await turnAll("alpha", managerId, [
    toolCall("org_member_update", { session: qa, icon: "bot" }),
    toolCall("org_member_update", { session: qa, title: "While Off" }),
    toolCall("org_rules_propose", { scope: "self", text: "- While off", reason: "test" }),
  ].join("\n"))).results;
  return { rec };
}

console.log("=== P3-b: paired TS (b29023558) == RS org member update, archive, role creation, notes ===");
await fetch(`${FIXTURE}/reset`, { method: "POST" });
const ts = await runSide(SERVERS[0]);
const rs = await runSide(SERVERS[1]);
for (const key of Object.keys(ts.rec)) check(key, rs.rec[key], ts.rec[key]);
console.log(`PASS p15-assistant-delta-org (${passed} checks)`);
