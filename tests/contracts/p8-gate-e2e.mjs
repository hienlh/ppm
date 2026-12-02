// Paired TS-vs-Rust Phase-Gate E2E contract (`p8-gate-e2e`): exercises the cross-subsystem P8
// integration flows end-to-end on both the pinned TypeScript server and `ppm-server`, recording
// every observable HTTP, WebSocket, DB, and synthetic-API step and asserting exact TS == Rust parity.
//
// Scenarios covered:
//  1. `userWroteToManager` wake-budget lift (isolated across projects):
//     - a real user WS message to a project's manager chat lifts that project's pause & pair count
//       while leaving another project's pause untouched;
//     - an Assistant card reply (`POST /api/assistant/cards/:id/reply`) forwarded to a project's
//       manager chat lifts that project's pause & pair count too.
//  2. Journal live updates observed by a second `/ws/global` client:
//     - HTTP PUT + undo deliver `journal:changed` to both clients;
//     - a live Claude chat calling `journal_append` and `journal_write_section` via `ppm-tabs`
//       delivers `journal:changed` to the second client and updates the day's page identically.
//  3. Assistant + Task handoff + Decision + Manager wake E2E:
//     - manager assignment, task creation, `start-chat` handoff, `decide` delivery to working chat,
//       `tasks:changed` on the second client, and `POST /api/tasks/notify-manager` exact wake text.
//  4. Group reply observed live by a second `/ws/project/:name/group/:id` client:
//     - two simultaneous group sockets both receive the user message, speaker-routed `group_message`
//       replies, and `group_done` frame identically.
//  5. Timed 6-field script schedule (`*/5 * * * * *`) firing on the real clock and delivering
//     `notifications:feed_changed` + notification feed entry to the second `/ws/global` client.
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

const TS_PORT = Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8305);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function toolText(out) {
  if (typeof out === "string") return out;
  if (Array.isArray(out)) return out.map((c) => c?.text ?? "").join("");
  return JSON.stringify(out);
}

async function openGlobal(port, token) {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/global?token=${encodeURIComponent(token)}`);
  const events = [];
  ws.onmessage = (e) => {
    try {
      events.push(JSON.parse(e.data));
    } catch {}
  };
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`global ws open timeout on ${port}`)), 10000);
    ws.onopen = () => {
      clearTimeout(t);
      resolve();
    };
    ws.onerror = () => {
      clearTimeout(t);
      reject(new Error(`global ws open error on ${port}`));
    };
  });
  return {
    ws,
    mark: () => events.length,
    async waitFrom(cursor, pred, label, timeoutMs = 15000) {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        for (let i = cursor; i < events.length; i++) {
          if (pred(events[i])) return events[i];
        }
        await sleep(25);
      }
      throw new Error(`timeout waiting for ${label} on ${port}; saw ${JSON.stringify(events.slice(cursor))}`);
    },
    close: () => ws.close(),
  };
}

async function openGroup(port, project, groupId, token) {
  const ws = new WebSocket(
    `ws://127.0.0.1:${port}/ws/project/${project}/group/${groupId}?token=${encodeURIComponent(token)}`,
  );
  const frames = [];
  ws.onmessage = (e) => frames.push(JSON.parse(e.data));
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`group ws open timeout on ${port}`)), 10000);
    ws.onopen = () => {
      clearTimeout(t);
      resolve();
    };
    ws.onerror = () => {
      clearTimeout(t);
      reject(new Error(`group ws open error on ${port}`));
    };
  });
  return {
    ws,
    async next(timeoutMs = 30000) {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline && ws.readyState !== WebSocket.CLOSED) {
        if (frames.length) return frames.shift();
        await sleep(15);
      }
      throw new Error(`missing group socket frame on ${port}`);
    },
    close: () => ws.close(),
  };
}

async function runClaudeTurn(port, token, project, sessionId, content) {
  const ws = new WebSocket(
    `ws://127.0.0.1:${port}/ws/project/${project}/chat/${sessionId}?providerId=claude&token=${encodeURIComponent(token)}`,
  );
  const results = [];
  const errors = [];
  let sent = false;
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`chat turn timeout (${project}/${sessionId}) on ${port}`)), 60000);
      ws.onerror = () => {
        clearTimeout(timer);
        reject(new Error(`chat ws error (${project}/${sessionId}) on ${port}`));
      };
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(
            JSON.stringify({
              type: "message",
              content,
              permissionMode: "bypassPermissions",
              clientMessageId: crypto.randomUUID(),
            }),
          );
        }
        if (f.type === "tool_result") {
          results.push(toolText(f.output));
          errors.push(f.isError === true);
        }
        if (f.type === "done") {
          clearTimeout(timer);
          resolve();
        }
      };
    });
  } finally {
    ws.close();
  }
  return { results, errors };
}

async function drive(side, port, home, file, tokenSql, budgetTable) {
  assert.ok(home?.startsWith("/scratch/"), `${side}: home must be under /scratch`);
  const db = new Database(`${home}/${file}`);
  db.exec("PRAGMA busy_timeout=5000");
  const { token } = db.query(tokenSql).get();
  const headers = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };

  const call = async (method, path, body) => {
    const res = await fetch(`http://127.0.0.1:${port}/api/${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await res.text();
    let json = null;
    try {
      json = JSON.parse(text);
    } catch {
      throw new Error(`${side} non-JSON ${res.status} on ${method} ${path}: ${text.slice(0, 200)}`);
    }
    return [res.status, json];
  };

  const idMap = new Map();
  const labelId = (id, label) => {
    if (id) idMap.set(id, label);
    return id;
  };
  const scrub = (val) => {
    let s = JSON.stringify(val);
    for (const [raw, lbl] of idMap.entries()) {
      s = s.replaceAll(raw, lbl);
    }
    s = s.replaceAll(`-${port}`, "-<port>");
    return JSON.parse(s);
  };
  const steps = [];
  const rec = (name, val) => {
    steps.push([name, scrub(val)]);
  };

  const folderOf = (name) => `/scratch/e2e-${name}-${port}`;
  const register = async (name) => {
    const dir = folderOf(name);
    mkdirSync(dir, { recursive: true });
    const res = await call("POST", "projects", { name, path: dir });
    assert.equal(res[0], 201, `${side} register ${name}: ${JSON.stringify(res)}`);
    return dir;
  };

  const readBudget = () => {
    const row = db.query(`SELECT value FROM ${budgetTable} WHERE key='ppm_tasks_wake_budget_state'`).get();
    return row ? JSON.parse(row.value) : null;
  };
  const writeBudget = (obj) => {
    db.query(
      `INSERT INTO ${budgetTable}(key,value) VALUES('ppm_tasks_wake_budget_state',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`,
    ).run(JSON.stringify(obj));
  };

  const clientA = await openGlobal(port, token);
  const clientB = await openGlobal(port, token);

  try {
    // -------------------------------------------------------------------------
    // 1. `userWroteToManager` wake-budget lift (WS message + Assistant card reply)
    //    Seeded before any wake or manager user message so TS's lazy in-memory
    //    guard loads the exact same initial paused state as Rust's SQLite store.
    // -------------------------------------------------------------------------
    const folderWs = await register("budget-ws");
    const folderCard = await register("budget-card");
    const mWs = labelId(
      (await call("POST", "project/budget-ws/chat/sessions", { providerId: "claude", title: "Budget WS Mgr" }))[1].data.id,
      "<m-ws>",
    );
    const mCard = labelId(
      (await call("POST", "project/budget-card/chat/sessions", { providerId: "claude", title: "Budget Card Mgr" }))[1].data.id,
      "<m-card>",
    );
    assert.equal((await call("PUT", "assistant/managers/budget-ws", { sessionId: mWs }))[0], 200);
    assert.equal((await call("PUT", "assistant/managers/budget-card", { sessionId: mCard }))[0], 200);

    writeBudget({
      version: 1,
      sends: {},
      paused: [`ppm-tasks:${folderWs}`, `ppm-tasks:${folderCard}`],
      pairs: {
        [`ppm-tasks:${folderWs} ${mWs}`]: 5,
        [`ppm-tasks:${folderCard} ${mCard}`]: 5,
      },
    });

    await runClaudeTurn(port, token, "budget-ws", mWs, "Wake budget WS lift check");
    const afterWsBudget = readBudget();
    assert.deepEqual(afterWsBudget.paused, [`ppm-tasks:${folderCard}`], `${side}: WS user message must lift only budget-ws`);
    assert.deepEqual(afterWsBudget.pairs, { [`ppm-tasks:${folderCard} ${mCard}`]: 5 });
    rec("wake-budget lifted by WS message", afterWsBudget);

    const cardId = "00000000-0000-4000-8000-00000000e2e1";
    db.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at) VALUES(?,'needs_decision',?,?,'Gate decision','open',?,?,?)",
    ).run(cardId, folderCard, mCard, JSON.stringify({ projectName: "budget-card" }), Date.now(), Date.now());
    const cardReply = await call("POST", `assistant/cards/${cardId}/reply`, { text: "Proceed with gate check" });
    assert.equal(cardReply[0], 200, `${side} card reply: ${JSON.stringify(cardReply)}`);
    assert.equal(cardReply[1].data.to, "manager");
    assert.equal(cardReply[1].data.projectName, "budget-card");
    const afterCardBudget = readBudget();
    assert.deepEqual(afterCardBudget.paused, [], `${side}: forwarded card reply must lift budget-card pause`);
    assert.deepEqual(afterCardBudget.pairs, {});
    rec("wake-budget lifted by card reply", {
      to: cardReply[1].data.to,
      projectName: cardReply[1].data.projectName,
      budget: afterCardBudget,
    });

    // -------------------------------------------------------------------------
    // 2. Journal live updates observed by second client (HTTP + undo + AI tab tools)
    // -------------------------------------------------------------------------
    await register("gate-journal");
    assert.equal(
      (await call("PUT", "settings/ai", { ppm_tools: { journal_append: true, journal_read: true, journal_write_section: true } }))[0],
      200,
    );
    const today = (await call("GET", "journal/today"))[1].data.day;
    const jPath = `journal/day/${today}?project=gate-journal`;

    const curA1 = clientA.mark();
    const curB1 = clientB.mark();
    const [putSt, putRes] = await call("PUT", jPath, { body: "Initial gate note", revision: 0 });
    assert.equal(putSt, 200, `${side} journal PUT: ${JSON.stringify(putRes)}`);
    const evA1 = await clientA.waitFrom(curA1, (f) => f.type === "journal:changed" && f.project === "gate-journal", "clientA journal PUT");
    const evB1 = await clientB.waitFrom(curB1, (f) => f.type === "journal:changed" && f.project === "gate-journal", "clientB journal PUT");
    assert.equal(evA1.day, today);
    assert.equal(evB1.day, today);

    const histItems = (await call("GET", `journal/day/${today}/history?project=gate-journal`))[1].data.items;
    const curB2 = clientB.mark();
    const [undoSt, undoRes] = await call("POST", `journal/history/${histItems[0].id}/undo`);
    assert.equal(undoSt, 200, `${side} journal undo: ${JSON.stringify(undoRes)}`);
    assert.equal(undoRes.data.body, "");
    await clientB.waitFrom(curB2, (f) => f.type === "journal:changed" && f.project === "gate-journal", "clientB journal undo");

    const jChat = labelId(
      (await call("POST", "project/gate-journal/chat/sessions", { providerId: "claude", title: "Journal Writer" }))[1].data.id,
      "<j-chat>",
    );
    // Checkpoint 1: `journal_append` must emit its own `journal:changed` to clientB and persist immediately.
    const curBAppend = clientB.mark();
    const appendTurn = await runClaudeTurn(
      port,
      token,
      "gate-journal",
      jChat,
      `TABTOOL: ${JSON.stringify([["journal_append", { kind: "done", text: "Gate E2E journal append verified" }]])}`,
    );
    assert.equal(appendTurn.results.length, 1, `${side} journal_append result: ${JSON.stringify(appendTurn)}`);
    assert.deepEqual(appendTurn.errors, [false], `${side} journal_append error: ${JSON.stringify(appendTurn)}`);
    const evBAppend = await clientB.waitFrom(
      curBAppend,
      (f) => f.type === "journal:changed" && f.project === "gate-journal" && f.day === today,
      "clientB journal_append",
    );
    assert.equal(evBAppend.day, today);
    const pageAfterAppend = (await call("GET", jPath))[1].data.page;
    assert.ok(
      pageAfterAppend.body.includes("Gate E2E journal append verified"),
      `${side} missing appended line after checkpoint 1: ${pageAfterAppend.body}`,
    );
    assert.ok(
      !pageAfterAppend.body.includes("## Gate Notes"),
      `${side} section must not exist before checkpoint 2: ${pageAfterAppend.body}`,
    );

    // Checkpoint 2: `journal_write_section` must emit a separate `journal:changed` to clientB and add the section.
    const curBSection = clientB.mark();
    const sectionTurn = await runClaudeTurn(
      port,
      token,
      "gate-journal",
      jChat,
      `TABTOOL: ${JSON.stringify([
        ["journal_write_section", { section: "Gate Notes", text: "- Second client saw live AI section write" }],
      ])}`,
    );
    assert.equal(sectionTurn.results.length, 1, `${side} journal_write_section result: ${JSON.stringify(sectionTurn)}`);
    assert.deepEqual(sectionTurn.errors, [false], `${side} journal_write_section error: ${JSON.stringify(sectionTurn)}`);
    const evBSection = await clientB.waitFrom(
      curBSection,
      (f) => f.type === "journal:changed" && f.project === "gate-journal" && f.day === today,
      "clientB journal_write_section",
    );
    assert.equal(evBSection.day, today);
    const jPage = (await call("GET", jPath))[1].data.page;
    assert.ok(jPage.revision > pageAfterAppend.revision, `${side} revision must advance after journal_write_section`);
    assert.ok(jPage.body.includes("Gate E2E journal append verified"), `${side} missing appended line: ${jPage.body}`);
    assert.ok(jPage.body.includes("## Gate Notes"), `${side} missing section heading: ${jPage.body}`);
    assert.ok(jPage.body.includes("- Second client saw live AI section write"), `${side} missing section body: ${jPage.body}`);
    rec("journal second-client HTTP + undo + AI tab tools", {
      putRevision: putRes.data.revision,
      undoRevision: undoRes.data.revision,
      appendRevision: pageAfterAppend.revision,
      appendSawOnlyLog:
        pageAfterAppend.body.includes("Gate E2E journal append verified") &&
        !pageAfterAppend.body.includes("## Gate Notes"),
      sectionRevision: jPage.revision,
      sectionHasBoth:
        jPage.body.includes("Gate E2E journal append verified") &&
        jPage.body.includes("## Gate Notes") &&
        jPage.body.includes("- Second client saw live AI section write"),
    });

    // -------------------------------------------------------------------------
    // 3. Assistant + Task handoff + Decision + Manager wake E2E
    // -------------------------------------------------------------------------
    await register("gate-tasks");
    const mgr = labelId(
      (await call("POST", "project/gate-tasks/chat/sessions", { providerId: "claude", title: "Tasks Manager" }))[1].data.id,
      "<task-mgr>",
    );
    assert.equal((await call("PUT", "assistant/managers/gate-tasks", { sessionId: mgr }))[0], 200);

    const curBT1 = clientB.mark();
    const [tCreateSt, tCreateRes] = await call("POST", "tasks", {
      project: "gate-tasks",
      title: "Ship gate release",
      decision: { options: ["Approve", "Hold"] },
    });
    assert.equal(tCreateSt, 200, `${side} task create: ${JSON.stringify(tCreateRes)}`);
    const taskId = labelId(tCreateRes.data.task.id, "<task-1>");
    const evBT1 = await clientB.waitFrom(curBT1, (f) => f.type === "tasks:changed" && f.project === "gate-tasks", "clientB task create");
    assert.ok(evBT1.taskIds.includes(taskId));

    const curBT2 = clientB.mark();
    const [handoffSt, handoffRes] = await call("POST", `tasks/${taskId}/start-chat`, { revision: 1 });
    assert.equal(handoffSt, 200, `${side} start-chat: ${JSON.stringify(handoffRes)}`);
    const workSid = labelId(handoffRes.data.sessionId, "<work-chat>");
    assert.equal(handoffRes.data.task.workingSessionId, workSid);
    assert.equal(handoffRes.data.task.workingSession.kind, "session");
    assert.equal(handoffRes.data.task.workingSession.session.title, "Ship gate release");
    await clientB.waitFrom(curBT2, (f) => f.type === "tasks:changed" && f.project === "gate-tasks", "clientB task handoff");

    const promptsBeforeDecide = (await (await fetch("http://127.0.0.1:8295/prompts")).json()).prompts.length;
    const curBT3 = clientB.mark();
    const [decideSt, decideRes] = await call("POST", `tasks/${taskId}/decide`, { revision: 2, optionId: "a" });
    assert.equal(decideSt, 200, `${side} decide: ${JSON.stringify(decideRes)}`);
    assert.equal(decideRes.data.task.decision.chosen.optionId, "a");
    assert.equal(decideRes.data.delivered, "started", `${side} decide delivered: ${JSON.stringify(decideRes)}`);
    await clientB.waitFrom(curBT3, (f) => f.type === "tasks:changed" && f.project === "gate-tasks", "clientB task decide");

    let decisionDelivered = false;
    let seenAfterDecide = [];
    for (let i = 0; i < 150 && !decisionDelivered; i++) {
      seenAfterDecide = (await (await fetch("http://127.0.0.1:8295/prompts")).json()).prompts.slice(promptsBeforeDecide);
      decisionDelivered = seenAfterDecide.some((p) => p.includes('Decision on gate-tasks/1 "Ship gate release": A — Approve'));
      if (!decisionDelivered) await sleep(100);
    }
    assert.ok(decisionDelivered, `${side}: decision turn was not delivered to working chat; saw=${JSON.stringify(seenAfterDecide)}`);

    const wakesBefore = (await (await fetch("http://127.0.0.1:8295")).json()).wakes.length;
    const [wakeSt, wakeRes] = await call("POST", "tasks/notify-manager", { project: "gate-tasks" });
    assert.equal(wakeSt, 200, `${side} notify-manager: ${JSON.stringify(wakeRes)}`);
    assert.equal(wakeRes.data.sent, true);
    assert.equal(wakeRes.data.sessionId, mgr);
    let newWakes = [];
    for (let i = 0; i < 150 && newWakes.length === 0; i++) {
      newWakes = (await (await fetch("http://127.0.0.1:8295")).json()).wakes.slice(wakesBefore);
      if (newWakes.length === 0) await sleep(100);
    }
    assert.equal(newWakes.length, 1, `${side}: manager wake must arrive once`);
    assert.ok(newWakes[0].startsWith("PPM Tasks — You asked PPM to tell you now about changes in gate-tasks:"), newWakes[0]);
    assert.ok(newWakes[0].includes('gate-tasks/1 "Ship gate release"'), newWakes[0]);
    rec("assistant + task handoff + decide + manager wake", {
      workingSessionKind: handoffRes.data.task.workingSession.kind,
      workingSessionTitle: handoffRes.data.task.workingSession.session.title,
      chosenOption: decideRes.data.task.decision.chosen.optionId,
      decisionDelivered,
      wakeSession: wakeRes.data.sessionId,
      wakeText: newWakes[0],
    });

    // -------------------------------------------------------------------------
    // 4. Group reply observed live by a second group WebSocket client
    // -------------------------------------------------------------------------
    const groupDir = await register("gate-group");
    const [grpSt, grpRes] = await call("POST", "group-chat", {
      projectPath: groupDir,
      projectName: "gate-group",
      name: "Gate Sync",
      members: [
        { role: "leader", name: "Lead" },
        { role: "member", name: "Helper" },
      ],
    });
    assert.equal(grpSt, 200, `${side} group create: ${JSON.stringify(grpRes)}`);
    const groupId = grpRes.data.id;
    assert.equal((await call("PATCH", `group-chat/${groupId}`, { maxTurns: 2 }))[0], 200);

    const g1 = await openGroup(port, "gate-group", groupId, token);
    const g2 = await openGroup(port, "gate-group", groupId, token);
    try {
      const s1 = await g1.next();
      const s2 = await g2.next();
      assert.equal(s1.type, "group_state");
      assert.equal(s2.type, "group_state");

      g1.ws.send(JSON.stringify({ type: "message", content: "@Lead @Helper coordinate gate check" }));

      const collectUntilDone = async (sock) => {
        const live = [];
        const replies = [];
        for (;;) {
          const frame = await sock.next();
          assert.notEqual(frame.type, "error", `${side} group error: ${JSON.stringify(frame)}`);
          if (frame.type === "group_message") {
            const m = frame.message;
            const item = {
              fromMember: m.fromMember,
              turnIndex: m.turnIndex,
              kind: m.kind,
              summary: typeof m.summary === "string" ? m.summary : "",
              full: typeof m.data?.full === "string" ? m.data.full : null,
            };
            live.push(item);
            if (m.fromMember !== "user") {
              replies.push(item);
            }
          }
          if (frame.type === "group_done") {
            const byTurn = [...replies].sort((a, b) => a.turnIndex - b.turnIndex);
            return { live, byTurn, turns: frame.turns, reason: frame.reason };
          }
        }
      };

      const [obs1, obs2] = await Promise.all([collectUntilDone(g1), collectUntilDone(g2)]);
      assert.deepEqual(obs2, obs1, `${side}: second group client must observe identical live messages and payloads`);
      assert.equal(obs1.live[0].fromMember, "user");
      assert.equal(obs1.live[0].summary, "@Lead @Helper coordinate gate check");
      assert.deepEqual(
        obs1.byTurn.map((r) => r.fromMember),
        ["Lead", "Helper"],
      );
      for (const reply of obs1.byTurn) {
        assert.ok(reply.summary.trim().length > 0, `${side} empty group summary: ${JSON.stringify(reply)}`);
        assert.ok(reply.full && reply.full.trim().length > 0, `${side} empty group full text: ${JSON.stringify(reply)}`);
      }
      assert.equal(obs1.turns, 2);
      assert.equal(obs1.reason, "cap_reached");
      rec("group reply observed by second client", {
        userSummary: obs1.live[0].summary,
        byTurn: obs1.byTurn,
        turns: obs1.turns,
        reason: obs1.reason,
      });
    } finally {
      g1.close();
      g2.close();
    }

    // -------------------------------------------------------------------------
    // 5. Timed 6-field script schedule + notification feed event on second client
    // -------------------------------------------------------------------------
    assert.equal((await call("PUT", "notifications/settings", { delay_seconds: 0 }))[0], 200);
    const curBF = clientB.mark();
    const [scSt, scRes] = await call("POST", "schedules", {
      kind: "script",
      mode: "tick",
      name: "Gate Timed Script",
      cron_expr: "*/5 * * * * *",
      project_path: folderOf("gate-journal"),
      provider_id: "claude",
      script:
        "export default async function (ctx) { ctx.log('gate-tick'); await ctx.notify({ title: 'Gate timed tick', body: 'observed on second client' }); }\n",
      enabled: true,
    });
    assert.equal(scSt, 201, `${side} schedule create: ${JSON.stringify(scRes)}`);
    const schedId = scRes.data.id;

    let doneRun = null;
    for (const end = Date.now() + 20000; Date.now() < end && !doneRun; await sleep(200)) {
      const runs = (await call("GET", `schedules/${schedId}/runs`))[1].data ?? [];
      doneRun = runs.find((r) => r.status !== "running") ?? null;
    }
    assert.ok(doneRun, `${side}: 6-field timed script schedule did not finish`);
    assert.equal(doneRun.status, "done", `${side}: run status ${JSON.stringify(doneRun)}`);

    await clientB.waitFrom(curBF, (f) => f.type === "notifications:feed_changed", "clientB notifications:feed_changed");
    const feedRows = (await call("GET", "notifications/feed?limit=50"))[1].data.rows ?? [];
    const hit = feedRows.find((r) => r.title === "Gate timed tick");
    assert.ok(hit, `${side}: Gate timed tick missing from notification feed`);
    rec("timed script schedule + second-client feed event", {
      runStatus: doneRun.status,
      notice: {
        kind: hit.kind,
        title: hit.title,
        body: hit.body,
        project: hit.project,
        hasScheduleId: hit.scheduleId != null,
      },
    });
    assert.equal((await call("DELETE", `schedules/${schedId}`))[0], 200);
  } finally {
    clientA.close();
    clientB.close();
    db.close();
  }
  console.log(`PASS p8-gate-e2e ${side} (${port}) — ${steps.length} scenarios`);
  return steps;
}

const tsSteps = await drive(
  "ts",
  TS_PORT,
  process.env.PPM_HOME,
  "ppm.db",
  "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'",
  "config",
);
const rsSteps = await drive(
  "rs",
  RS_PORT,
  process.env.PPM_RS_HOME,
  "ppm-rs.db",
  "SELECT token FROM auth",
  "settings",
);
assert.deepEqual(rsSteps, tsSteps);
console.log(`PASS p8-gate-e2e matched TS == Rust across ${tsSteps.length} end-to-end scenarios`);
