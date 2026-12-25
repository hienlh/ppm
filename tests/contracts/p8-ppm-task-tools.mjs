// Paired TS == Rust contract for all 10 `ppm_task_*` tools on `/api/sessions-mcp`
// (p8-ppm-task-tools: ppm_task_list, ppm_task_get, ppm_task_project, ppm_task_create,
// ppm_task_update, ppm_task_close, ppm_task_reorder, ppm_task_undo,
// ppm_task_project_update, ppm_task_notify_manager).
// Verifies roles (assistant, manager, ordinary chat), propose_close, stale revision checks,
// history rows, result attribution, partial-apply project updates, notify_manager wakes,
// and Settings → Tools per-tool switches head-to-head TS == Rust.
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { call, check, finish, PORTS, tokens } from "./basic-lib.mjs";

const UUID_RE = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi;
const TS_RE = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}Z/g;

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

function openChatWs(side, project, sessionId) {
  const url = `ws://127.0.0.1:${PORTS[side]}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(tokens[side])}`;
  const ws = new WebSocket(url);
  const frames = [];
  ws.onmessage = (e) => frames.push(JSON.parse(e.data));
  return {
    ws,
    frames,
    async ready() {
      await waitFor(() => frames.find((f) => f.type === "session_state"), `${side} ${project}/${sessionId} session_state`);
    },
    async callTools(label, calls, { permissionMode = "bypassPermissions" } = {}) {
      const startIdx = frames.length;
      const content = calls.map(([name, input]) => `VAULTTOOL: ${JSON.stringify({ name, input })}`).join("\n");
      ws.send(JSON.stringify({ type: "message", content, permissionMode, clientMessageId: crypto.randomUUID() }));
      await waitFor(
        () => frames.slice(startIdx).find((f) => f.type === "done"),
        `${side} done(${label})`,
        30_000,
      );
      const turnFrames = frames.slice(startIdx);
      const results = turnFrames
        .filter((f) => f.type === "tool_result")
        .map((f) => ({
          isError: f.isError === true,
          text: typeof f.output === "string" ? f.output : JSON.stringify(f.output),
        }));
      const approvals = turnFrames.filter((f) => f.type === "approval_request").map((f) => f.tool);
      return { results, approvals };
    },
    close() {
      try { ws.close(); } catch {}
    },
  };
}

function canonicalizeJson(v) {
  if (Array.isArray(v)) return v.map(canonicalizeJson);
  if (v && typeof v === "object") {
    const out = {};
    for (const k of Object.keys(v).sort()) out[k] = canonicalizeJson(v[k]);
    return out;
  }
  return v;
}

const SCHEMA_HINT_PREFIX = "\n\nThis tool's input schema was not in your prompt when you called it. The input schema is: ";

function scrub(text, ids = {}) {
  // TS still names how often handed-off work is checked; ppm-rs has no such setting (docs/deviations.md).
  let out = String(text ?? "")
    .replace(/; handed-off work checked every \d+ min/, "")
    .replace(", how often handed-off work is checked)", ")");
  const hintIdx = out.indexOf(SCHEMA_HINT_PREFIX);
  if (hintIdx !== -1) {
    const tail = out.slice(hintIdx + SCHEMA_HINT_PREFIX.length);
    const jsonEnd = tail.lastIndexOf("}");
    if (jsonEnd !== -1) {
      try {
        const schema = JSON.parse(tail.slice(0, jsonEnd + 1));
        delete schema.properties?.check_interval_min;
        const canonical = JSON.stringify(canonicalizeJson(schema));
        out = out.slice(0, hintIdx) + SCHEMA_HINT_PREFIX + canonical + tail.slice(jsonEnd + 1);
      } catch {}
    }
  }
  for (const [val, tag] of Object.entries(ids)) {
    if (val) out = out.replaceAll(val, tag);
  }
  return out.replace(UUID_RE, "<uuid>").replace(TS_RE, "<ts>");
}

function scrubResults(results, ids) {
  return results.map((r) => ({ isError: r.isError, text: scrub(r.text, ids) }));
}

function scrubHistory(rows, ids) {
  return rows.map((h) => ({
    kind: h.kind,
    actorKind: h.actor?.kind,
    actorLabel: h.actor?.label,
    via: h.via,
    unattended: h.unattended === true,
    reason: h.reason ?? null,
    hasUndoOf: h.undoOf != null,
    hasUndoneBy: h.undoneBy != null,
    fields: (h.changes ?? []).map((c) => c.field),
    closeProposalAfter: (h.changes ?? []).find((c) => c.field === "closeProposal")?.after ?? null,
    resultByAfter: (h.changes ?? []).find((c) => c.field === "result")?.after?.by ?? null,
  })).map((r) => JSON.parse(scrub(JSON.stringify(r), ids)));
}

async function resetFixture() {
  await fetch("http://127.0.0.1:8295/reset", { method: "POST" });
}

async function fixturePrompts() {
  const res = await fetch("http://127.0.0.1:8295/prompts");
  return (await res.json()).prompts ?? [];
}

async function runSide(side) {
  await resetFixture();

  const alphaDir = `/scratch/tasktools-alpha-${side}`;
  const betaDir = `/scratch/tasktools-beta-${side}`;
  const gammaDir = `/scratch/tasktools-gamma-${side}`;
  mkdirSync(alphaDir, { recursive: true });
  mkdirSync(betaDir, { recursive: true });
  mkdirSync(gammaDir, { recursive: true });

  assert.equal((await call(side, "/api/projects", "POST", { name: "alpha", path: alphaDir })).status, 201);
  assert.equal((await call(side, "/api/projects", "POST", { name: "beta", path: betaDir })).status, 201);
  assert.equal((await call(side, "/api/projects", "POST", { name: "gamma", path: gammaDir })).status, 201);
  assert.equal((await call(side, "/api/tasks/projects/alpha/settings", "PUT", { enabled: true })).status, 200);
  assert.equal((await call(side, "/api/tasks/projects/beta/settings", "PUT", { enabled: true })).status, 200);

  const mkChat = async (project, title, extra = {}) => {
    const r = await call(side, `/api/project/${encodeURIComponent(project)}/chat/sessions`, "POST", {
      providerId: "claude",
      title,
      ...extra,
    });
    assert.equal(r.status, 201, JSON.stringify(r));
    return r.body.data.id;
  };

  const mgrAlphaId = await mkChat("alpha", "AlphaMgr");
  assert.equal((await call(side, "/api/assistant/managers/alpha", "PUT", { sessionId: mgrAlphaId })).status, 200);
  const workerAlphaId = await mkChat("alpha", "WorkerA");
  const otherAlphaId = await mkChat("alpha", "BystanderA");
  const workerBetaId = await mkChat("beta", "WorkerB");
  const asstId = await mkChat("__assistant__", "AsstTasks", { assistant: true });

  const ids = {
    [mgrAlphaId]: "<mgrAlpha>",
    [workerAlphaId]: "<workerAlpha>",
    [otherAlphaId]: "<otherAlpha>",
    [workerBetaId]: "<workerBeta>",
    [asstId]: "<asst>",
  };

  const mgrWs = openChatWs(side, "alpha", mgrAlphaId);
  const workerWs = openChatWs(side, "alpha", workerAlphaId);
  const otherWs = openChatWs(side, "alpha", otherAlphaId);
  const betaWs = openChatWs(side, "beta", workerBetaId);
  const asstWs = openChatWs(side, "__assistant__", asstId);
  await Promise.all([mgrWs.ready(), workerWs.ready(), otherWs.ready(), betaWs.ready(), asstWs.ready()]);

  const out = {};

  // ---- Scenario 1: ppm_task_project + ppm_task_project_update (manager, ordinary refusal, partial apply, assistant) ----
  const s1MgrInitial = await mgrWs.callTools("s1-proj-read", [["ppm_task_project", {}]]);
  const s1WorkerRefused = await workerWs.callTools("s1-worker-proj-upd", [
    ["ppm_task_project_update", { add_members: [{ name: "Eve" }], reason: "nope" }],
  ]);
  const s1MgrUpd = await mgrWs.callTools("s1-mgr-proj-upd", [
    [
      "ppm_task_project_update",
      {
        reason: "Configure board",
        add_members: [{ name: "Alice", github_login: "alice" }],
        add_statuses: [{ name: "In review", group: "active" }],
        upsert_fields: [{ key: "priority", label: "Priority", type: "select", options: ["P0", "P1"] }],
      },
    ],
    ["ppm_task_project", {}],
  ]);
  const s1PartialFail = await mgrWs.callTools("s1-partial-fail", [
    [
      "ppm_task_project_update",
      {
        update_members: [{ member: "Alice", slack_user_id: "U1" }],
        delete_fields: ["no_such_field"],
      },
    ],
  ]);
  const s1AsstProj = await asstWs.callTools(
    "s1-asst-proj-upd",
    [
      ["ppm_task_project_update", { delete_fields: ["priority"] }],
      ["ppm_task_project_update", { project: "alpha", delete_fields: ["priority"] }],
      ["ppm_task_project", { project: "alpha" }],
    ],
    { permissionMode: "default" },
  );

  const alphaSettings = (await call(side, "/api/tasks/projects/alpha/settings")).body.data;
  out.scenario1_projectAndConfig = {
    mgrInitial: scrubResults(s1MgrInitial.results, ids),
    workerRefused: scrubResults(s1WorkerRefused.results, ids),
    mgrUpd: scrubResults(s1MgrUpd.results, ids),
    partialFail: scrubResults(s1PartialFail.results, ids),
    asstProj: scrubResults(s1AsstProj.results, ids),
    memberNames: alphaSettings.members.map((m) => ({ name: m.name, gh: m.githubLogin, slack: m.slackUserId })),
    statusNames: alphaSettings.statuses.map((s) => `${s.name}:${s.baseGroup}`),
    fieldKeys: alphaSettings.fieldDefs.map((f) => f.key),
  };

  // ---- Scenario 2: ppm_task_create, ppm_task_list (filters + snooze + scope), ppm_task_get ----
  const s2Create = await mgrWs.callTools("s2-create", [
    [
      "ppm_task_create",
      {
        title: "Fix login",
        urgency: "now",
        importance: "must",
        assignee: "Alice",
        working_session: workerAlphaId,
        tags: ["auth"],
        links: [{ kind: "pr", ref: "org/repo#12", label: "Login PR" }],
        reason: "Urgent bug",
      },
    ],
    [
      "ppm_task_create",
      {
        title: "Ship docs",
        urgency: "now",
        importance: "must",
        tags: ["docs"],
        reason: "Docs release",
      },
    ],
    [
      "ppm_task_create",
      {
        title: "Child item",
        urgency: "later",
        importance: "nice",
        parent: "alpha/1",
        snoozed_until: "2027-06-01",
        reason: "Follow-up",
      },
    ],
  ]);
  const s2ListAndGet = await mgrWs.callTools("s2-list-get", [
    ["ppm_task_list", {}],
    ["ppm_task_list", { include_snoozed: true }],
    ["ppm_task_list", { person: "Alice", tag: "auth", query: "login", urgency: "now", limit: 1 }],
    ["ppm_task_list", { project: "beta" }],
    ["ppm_task_get", { task: "alpha/1" }],
  ]);
  const s2AsstList = await asstWs.callTools(
    "s2-asst-list",
    [
      ["ppm_task_list", {}],
      ["ppm_task_list", { project: "gamma" }],
    ],
    { permissionMode: "default" },
  );

  // Normalize history #ids in ppm_task_get text (project settings rows before task rows may vary slightly in numbering if any)
  const scrubHistoryIds = (txt) => txt.replace(/^  #\d+ /gm, "  #<hid> ");
  out.scenario2_listAndGet = {
    create: scrubResults(s2Create.results, ids),
    listDefault: scrubResults([s2ListAndGet.results[0]], ids),
    listWithSnoozed: scrubResults([s2ListAndGet.results[1]], ids),
    listFiltered: scrubResults([s2ListAndGet.results[2]], ids),
    listCrossProjectRefused: scrubResults([s2ListAndGet.results[3]], ids),
    getDetail: scrubResults(
      [{ isError: s2ListAndGet.results[4].isError, text: scrubHistoryIds(s2ListAndGet.results[4].text) }],
      ids,
    ),
    asstList: scrubResults(s2AsstList.results, ids),
  };

  // Fetch alpha/1 id + history id of manager's `created` row via HTTP for deterministic undo tests.
  const tasksRes = (await call(side, "/api/tasks?project=alpha&snoozed=1")).body.data.tasks;
  const task1 = tasksRes.find((t) => t.number === 1);
  const task2 = tasksRes.find((t) => t.number === 2);
  assert.ok(task1 && task2, "alpha/1 and alpha/2 must exist");
  const task1HistInit = (await call(side, `/api/tasks/${task1.id}/history`)).body.data;
  const mgrCreatedHistId = task1HistInit.find((h) => h.kind === "created").id;

  // ---- Scenario 3: Ordinary chat role boundaries (update, propose_close, close, reorder, undo) ----
  const s3Bystander = await otherWs.callTools("s3-bystander", [
    ["ppm_task_update", { task: "alpha/1", revision: 1, reason: "hijack", notes: "nope" }],
    ["ppm_task_close", { task: "alpha/1", revision: 1, reason: "hijack" }],
  ]);
  const s3WorkerRefusals = await workerWs.callTools("s3-worker-refusals", [
    ["ppm_task_update", { task: "alpha/1", revision: 1, reason: "change prio", urgency: "later" }],
    ["ppm_task_update", { task: "alpha/1", revision: 1, reason: "skip active", status: "Waiting" }],
    ["ppm_task_update", { task: "alpha/1", revision: 1, reason: "try close", status: "Done" }],
    ["ppm_task_close", { task: "alpha/1", revision: 1, reason: "try close tool" }],
    ["ppm_task_reorder", { task: "alpha/1", revision: 1, reason: "try reorder", after: "alpha/2" }],
    ["ppm_task_update", { task: "alpha/1", revision: 999, reason: "stale rev", notes: "stale" }],
  ]);
  const s3WorkerAllowed = await workerWs.callTools("s3-worker-allowed", [
    [
      "ppm_task_update",
      {
        task: "alpha/1",
        revision: 1,
        reason: "Start work",
        title: "Fix login", // repeated unchanged field must be permitted
        status: "In progress",
        next_step: "Run tests",
        notes: "Investigating",
        waiting_on: "me",
        add_links: [{ kind: "url", ref: "https://example.com/1", label: "Spec" }],
      },
    ],
    [
      "ppm_task_update",
      {
        task: "alpha/1",
        revision: 2,
        reason: "Wait review",
        status: "Waiting",
      },
    ],
    [
      "ppm_task_update",
      {
        task: "alpha/1",
        revision: 3,
        reason: "All tests pass",
        result: "Fixed login race",
        propose_close: "done",
      },
    ],
  ]);

  // Wait briefly for any quiet proposal wake to settle, then inspect task1 + history.
  await Bun.sleep(400);
  const task1AfterProposal = (await call(side, `/api/tasks/${task1.id}`)).body.data.task;
  const task1HistAfterProposal = (await call(side, `/api/tasks/${task1.id}/history`)).body.data;
  const workerResultHistId = task1HistAfterProposal.find((h) => h.kind === "result").id;

  const s3WorkerUndo = await workerWs.callTools("s3-worker-undo", [
    ["ppm_task_undo", { history_id: mgrCreatedHistId, reason: "not mine" }],
    ["ppm_task_undo", { history_id: workerResultHistId, reason: "revert result" }],
  ]);
  const task1AfterWorkerUndo = (await call(side, `/api/tasks/${task1.id}`)).body.data.task;

  // No-manager project proposal wording (beta/1)
  const s3BetaProposal = await betaWs.callTools("s3-beta-proposal", [
    ["ppm_task_create", { title: "Beta work", working_session: "self", reason: "Start beta" }],
    ["ppm_task_update", { task: "beta/1", revision: 1, reason: "No longer needed", propose_close: "dropped" }],
  ]);

  // Normalize manager-told vs next-turn line in propose_close (depends on whether manager chat was idle/running at that instant)
  const normalizeProposalWakeLine = (txt) =>
    txt.replace(/The alpha manager chat (was told now|reads it at its next turn)\./g, "The alpha manager chat <notified>.");
  out.scenario3_ordinaryChatRoles = {
    bystander: scrubResults(s3Bystander.results, ids),
    workerRefusals: scrubResults(s3WorkerRefusals.results, ids),
    workerAllowed: scrubResults(
      s3WorkerAllowed.results.map((r) => ({ ...r, text: normalizeProposalWakeLine(r.text) })),
      ids,
    ),
    afterProposalState: {
      baseGroup: task1AfterProposal.baseGroup,
      revision: task1AfterProposal.revision,
      resultText: task1AfterProposal.result?.text ?? null,
      resultBy: task1AfterProposal.result?.by ?? null,
      linkRefs: task1AfterProposal.links.map((l) => `${l.kind}:${l.ref}`),
    },
    historyAfterProposal: scrubHistory(task1HistAfterProposal, ids),
    workerUndo: scrubResults(s3WorkerUndo.results, ids),
    afterWorkerUndo: {
      revision: task1AfterWorkerUndo.revision,
      result: task1AfterWorkerUndo.result,
    },
    betaProposal: scrubResults(s3BetaProposal.results, ids),
  };

  // ---- Scenario 4: Manager & Assistant full writes (propose_close refusal, unchanged, reorder, close, undo, notify_manager) ----
  const rev1Now = task1AfterWorkerUndo.revision; // 5
  const s4MgrOps = await mgrWs.callTools("s4-mgr-ops", [
    ["ppm_task_update", { task: "alpha/1", revision: rev1Now, reason: "mgr propose", propose_close: "done" }],
    ["ppm_task_update", { task: "alpha/2", revision: 1, reason: "noop", title: "Ship docs" }],
    ["ppm_task_reorder", { task: "alpha/2", revision: 1, reason: "Docs first", before: "alpha/1" }],
    ["ppm_task_list", {}],
    ["ppm_task_close", { task: "alpha/1", revision: rev1Now, reason: "Verified fix", as: "done" }],
  ]);
  const task1HistAfterClose = (await call(side, `/api/tasks/${task1.id}/history`)).body.data;
  const closeHistId = task1HistAfterClose.find((h) => h.kind === "closed").id;

  const s4MgrUndoAndDrop = await mgrWs.callTools("s4-mgr-undo-drop", [
    ["ppm_task_undo", { history_id: closeHistId, reason: "Reopen to recheck" }],
    ["ppm_task_close", { task: "alpha/1", revision: rev1Now + 2, reason: "Superseded", status: "Dropped" }],
    ["ppm_task_notify_manager", { project: "alpha" }],
  ]);
  const task1Final = (await call(side, `/api/tasks/${task1.id}`)).body.data.task;

  // Assistant update + notify_manager (no manager on beta, wake on alpha, then nothing left to tell)
  const promptsBeforeWake = (await fixturePrompts()).length;
  const s4AsstNotify = await asstWs.callTools(
    "s4-asst-notify",
    [
      ["ppm_task_update", { project: "alpha", task: "alpha/2", revision: 2, reason: "Adjust priority", urgency: "today" }],
      ["ppm_task_notify_manager", { project: "beta" }],
      ["ppm_task_notify_manager", { project: "alpha" }],
      ["ppm_task_notify_manager", { project: "alpha" }],
    ],
    { permissionMode: "default" },
  );
  // Wait for the wake turn to reach the synthetic Anthropic API.
  const wakePrompt = await waitFor(async () => {
    const prompts = (await fixturePrompts()).slice(promptsBeforeWake);
    return prompts.find((p) => p.includes("PPM Tasks — Assistant asked PPM to tell you now about changes in alpha:"));
  }, `${side} manager wake prompt`, 15_000);

  const normalizeDelivery = (txt) => txt.replace(/\((started|queued|inserted)\)\./g, "(<delivered>).");
  out.scenario4_managerAndAssistant = {
    mgrOps: scrubResults(s4MgrOps.results, ids),
    mgrUndoAndDrop: scrubResults(
      s4MgrUndoAndDrop.results.map((r) => ({ ...r, text: r.text.replace(/Undid #\d+ on:/g, "Undid #<hid> on:") })),
      ids,
    ),
    task1Final: {
      baseGroup: task1Final.baseGroup,
      closedAs: task1Final.closedAs,
      revision: task1Final.revision,
    },
    asstNotify: scrubResults(
      s4AsstNotify.results.map((r) => ({ ...r, text: normalizeDelivery(r.text) })),
      ids,
    ),
    wakeHasHeader: wakePrompt.includes("PPM Tasks — Assistant asked PPM to tell you now about changes in alpha:"),
    wakeMentionsAlpha2: wakePrompt.includes('alpha/2 "Ship docs": urgency changed by Assistant — Adjust priority'),
  };

  // ---- Scenario 5: Settings → Tools per-tool switch disables ppm_task_close while ppm_task_list stays on ----
  assert.equal(
    (await call(side, "/api/settings/ai", "PUT", { ppm_tools: { ppm_task_close: false } })).status,
    200,
  );
  // Open a fresh chat after the toggle so both TS and Rust fetch tools/list post-toggle.
  const freshToggleId = await mkChat("alpha", "FreshToggle");
  ids[freshToggleId] = "<freshToggle>";
  const freshToggleWs = openChatWs(side, "alpha", freshToggleId);
  await freshToggleWs.ready();
  const s5Toggle = await freshToggleWs.callTools("s5-toggle", [
    ["ppm_task_close", { task: "alpha/2", revision: 3, reason: "should be off" }],
    ["ppm_task_list", {}],
  ]);
  freshToggleWs.close();
  out.scenario5_toolToggle = {
    results: scrubResults(s5Toggle.results, ids),
  };

  // ---- Scenario 6: Unattended Assistant watch turn writes task + project settings and posts turn-end card ----
  // Re-enable ppm_task_close (clean slate) and open a fresh Assistant session to watch workerAlphaId.
  assert.equal(
    (await call(side, "/api/settings/ai", "PUT", { ppm_tools: { ppm_task_close: true } })).status,
    200,
  );
  const watchAsstId = await mkChat("__assistant__", "AsstWatch", { assistant: true });
  ids[watchAsstId] = "<watchAsst>";
  const watchAsstWs = openChatWs(side, "__assistant__", watchAsstId);
  await watchAsstWs.ready();

  // Arm watch on workerAlphaId during an attended Assistant turn.
  const s6ArmStart = watchAsstWs.frames.length;
  watchAsstWs.ws.send(
    JSON.stringify({
      type: "message",
      content: `ASSISTANT: tool chat_watch ${JSON.stringify({ project: "alpha", sessionId: workerAlphaId, providerId: "claude" })}`,
      permissionMode: "default",
      clientMessageId: crypto.randomUUID(),
    }),
  );
  await waitFor(
    () => watchAsstWs.frames.slice(s6ArmStart).find((f) => f.type === "done"),
    `${side} done(s6-arm-watch)`,
    30_000,
  );
  const armResults = watchAsstWs.frames
    .slice(s6ArmStart)
    .filter((f) => f.type === "tool_result")
    .map((f) => ({ isError: f.isError === true, text: typeof f.output === "string" ? f.output : JSON.stringify(f.output) }));
  assert.equal(armResults.length, 1, `expected 1 chat_watch result: ${JSON.stringify(armResults)}`);
  assert.equal(armResults[0].isError, false, `chat_watch failed: ${JSON.stringify(armResults)}`);

  // Register script for the upcoming real unattended watch turn on watchAsstId.
  const watchScript = [
    `VAULTTOOL: ${JSON.stringify({ name: "ppm_task_update", input: { project: "alpha", task: "alpha/2", revision: 3, reason: "Unattended watch update", notes: "Updated while away" } })}`,
    `VAULTTOOL: ${JSON.stringify({ name: "ppm_task_project_update", input: { project: "alpha", add_members: [{ name: "Bob" }] } })}`,
  ].join("\n");
  await fetch("http://127.0.0.1:8295/script-rule", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      match: "[PPM] News about a chat you asked me to watch",
      script: watchScript,
    }),
  });

  // Trigger the watch by completing a normal turn on workerAlphaId.
  const s6WatchStart = watchAsstWs.frames.length;
  const wStart = workerWs.frames.length;
  workerWs.ws.send(
    JSON.stringify({
      type: "message",
      content: "ECHO: worker finished for watch",
      permissionMode: "bypassPermissions",
      clientMessageId: crypto.randomUUID(),
    }),
  );
  await waitFor(
    () => workerWs.frames.slice(wStart).find((f) => f.type === "done"),
    `${side} done(s6-worker-trigger)`,
    30_000,
  );
  // Wait for the real unattended watch turn on watchAsstWs to finish.
  await waitFor(
    () => watchAsstWs.frames.slice(s6WatchStart).find((f) => f.type === "done"),
    `${side} done(s6-unattended-watch-turn)`,
    30_000,
  );
  const s6WatchToolResults = watchAsstWs.frames
    .slice(s6WatchStart)
    .filter((f) => f.type === "tool_result")
    .map((f) => ({ isError: f.isError === true, text: typeof f.output === "string" ? f.output : JSON.stringify(f.output) }));

  // Give TS's async dynamic-import liveSink a brief tick if needed, then fetch visible cards.
  const awayCard = await waitFor(async () => {
    const cardsResp = await call(side, "/api/assistant/cards");
    assert.equal(cardsResp.status, 200);
    const list = cardsResp.body.data?.cards ?? cardsResp.body.data ?? [];
    return list.find((c) => typeof c.title === "string" && c.title.includes("while you were away")) ?? null;
  }, `${side} unattended away card`, 5_000).catch(() => null);

  const task2HistAfterAway = (await call(side, `/api/tasks/${task2.id}/history`)).body.data;
  const alphaSettingsAfterAway = (await call(side, "/api/tasks/projects/alpha/settings")).body.data;
  watchAsstWs.close();

  const scrubAwayCard = (c) => {
    if (!c) return null;
    return {
      kind: c.kind,
      status: c.status,
      projectName: c.projectName ?? null,
      sessionId: c.sessionId ?? null,
      provenance: c.provenance ?? null,
      title: c.title,
      body: scrub(c.body, { [alphaDir]: "<alphaDir>" }).replace(/undo #\d+/g, "undo #<hid>"),
      byAssistant: c.payload?.byAssistant ?? null,
      taskChangesMore: c.payload?.taskChangesMore ?? null,
      taskChanges: (c.payload?.taskChanges ?? []).map((ch) => ({
        hasHistoryId: ch.historyId !== null && Number.isInteger(ch.historyId),
        hasTaskId: typeof ch.taskId === "string" && ch.taskId.length > 0,
        ref: ch.ref ?? null,
        summary: ch.summary,
        projectKey: ch.projectKey === alphaDir ? "<alphaDir>" : ch.projectKey,
      })),
    };
  };

  out.scenario6_unattendedCard = {
    watchToolResults: scrubResults(s6WatchToolResults, ids),
    awayCard: scrubAwayCard(awayCard),
    task2LatestHistory: scrubHistory(task2HistAfterAway.slice(0, 1), ids),
    memberNames: alphaSettingsAfterAway.members.map((m) => m.name),
  };

  mgrWs.close();
  workerWs.close();
  otherWs.close();
  betaWs.close();
  asstWs.close();
  return out;
}

const tsOut = await runSide("ts");
const rsOut = await runSide("rs");

for (const key of [
  "scenario1_projectAndConfig",
  "scenario2_listAndGet",
  "scenario3_ordinaryChatRoles",
  "scenario4_managerAndAssistant",
  "scenario5_toolToggle",
  "scenario6_unattendedCard",
]) {
  check(`p8-ppm-task-tools ${key} TS==Rust`, JSON.stringify(tsOut[key]) === JSON.stringify(rsOut[key]), {
    ts: tsOut[key],
    rs: rsOut[key],
  });
}

// Explicit absolute invariants (prevent matching on a shared error).
check(
  "TS+Rust all 9 new tools executed successfully",
  !tsOut.scenario1_projectAndConfig.mgrInitial[0].isError &&
    !rsOut.scenario1_projectAndConfig.mgrInitial[0].isError &&
    !rsOut.scenario1_projectAndConfig.mgrUpd[0].isError &&
    !rsOut.scenario2_listAndGet.listDefault[0].isError &&
    !rsOut.scenario2_listAndGet.getDetail[0].isError &&
    rsOut.scenario3_ordinaryChatRoles.afterProposalState.baseGroup === "waiting" &&
    rsOut.scenario3_ordinaryChatRoles.afterProposalState.resultBy === "WorkerA" &&
    rsOut.scenario4_managerAndAssistant.task1Final.closedAs === "dropped" &&
    rsOut.scenario4_managerAndAssistant.wakeHasHeader &&
    rsOut.scenario4_managerAndAssistant.wakeMentionsAlpha2 &&
    rsOut.scenario5_toolToggle.results[0].isError &&
    !rsOut.scenario5_toolToggle.results[1].isError &&
    tsOut.scenario6_unattendedCard.awayCard !== null &&
    rsOut.scenario6_unattendedCard.awayCard !== null &&
    rsOut.scenario6_unattendedCard.awayCard.title === "PPM Assistant made 2 task changes while you were away" &&
    rsOut.scenario6_unattendedCard.awayCard.taskChanges.length === 2,
  { ts: tsOut.scenario6_unattendedCard, rs: rsOut.scenario6_unattendedCard },
);

finish("p8-ppm-task-tools");
