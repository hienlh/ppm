// Paired contract for PPM Tasks on Telegram: `/tasks [project]`, deck ordering and detail levels,
// paging, project filters, snoozed count, status change + open children + Next turn + Undo + auto-advance,
// conflict redraw + stale button refusal, Ask manager / Message about this task + Cancel + forwarded refusal,
// and Assistant task-changes cards (per-project detail hiding, Open chat links, Undo #<id> press).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync, readFileSync } from "node:fs";

const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const good = "123456789:" + "A".repeat(35);
const servers = [
  ["ts", Number(process.env.PPM_REF_PORT), process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust", Number(process.env.PPM_RS_PORT), process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];

const norm = (value) => JSON.parse(JSON.stringify(value)
  .replace(/"callback_data":"a:[A-Za-z0-9_-]+"/g, '"callback_data":"a:CODE"')
  .replace(/start=[A-Za-z0-9_-]{16,}/g, "start=TOKEN")
  .replace(/http:\/\/localhost:\d+/g, "http://localhost:PORT")
  .replace(/openChat=(claude|codex)\/[A-Za-z0-9_.-]+/g, "openChat=$1/SID")
  .replace(/By you from Telegram, \d{2}:\d{2}/g, "By you from Telegram, HH:MM")
  .replace(/undo #\d+/g, "undo #HID")
  .replace(/Undo #\d+/g, "Undo #HID")
  .replace(/Undone #\d+/g, "Undone #HID")
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "UUID")
  .replace(/"message_id":\d+/g, '"message_id":"MID"'));

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(check, what, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return;
    await sleep(50);
  }
  throw Error("timed out waiting for " + what);
}

function findButton(msg, predicate) {
  const rows = msg?.reply_markup?.inline_keyboard ?? [];
  for (const row of rows) {
    for (const btn of row) {
      if (predicate(btn)) return btn;
    }
  }
  throw Error("button not found in " + JSON.stringify(rows));
}

async function scenario(label, port, token, peer, home, file) {
  const log = [];
  const base = "http://127.0.0.1:" + port;
  const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
  const call = async (method, path, body) => {
    const response = await fetch(base + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    let json = null;
    try { json = await response.json(); } catch {}
    return [response.status, json];
  };
  const rec = (name, value) => log.push([name, norm(value)]);
  const api = "http://127.0.0.1:" + peer.telegram;
  const requests = async () => (await (await fetch(api + "/__requests")).json());
  const outgoing = async () => (await requests()).filter((r) => r.method !== "getUpdates");
  const push = (message) => fetch(api + "/__push", { method: "POST", body: JSON.stringify(message) }).then((r) => r.json());
  const press = (data) => fetch(api + "/__push_callback", { method: "POST", body: JSON.stringify(data) }).then((r) => r.json());
  let seenCalls = 0;

  const nextRaw = async (count, what) => {
    await waitFor(async () => (await outgoing()).length >= seenCalls + count, what);
    await sleep(150);
    const all = await outgoing();
    assert.equal(all.length, seenCalls + count, what + ": " + JSON.stringify(all.slice(seenCalls)));
    const got = all.slice(seenCalls);
    seenCalls = all.length;
    return got;
  };
  const next = async (count, what) => {
    const got = await nextRaw(count, what);
    return got.map((c) => JSON.stringify([c.method, c.body])).sort().map((s) => JSON.parse(s));
  };
  const quiet = async (ms = 400) => {
    await sleep(ms);
    assert.equal((await outgoing()).length, seenCalls, "nothing more was sent");
  };

  const owner = { id: 7, first_name: "Ann", username: "ann" };
  const privateChat = { id: 7, type: "private" };

  // Start the Telegram bridge and connect chat 7.
  assert.equal((await call("PUT", "/api/settings/clawbot/telegram", { bot_token: good }))[0], 200);
  seenCalls = (await outgoing()).length;
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true, debounce_ms: 50 }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === true, "bridge running");
  await next(1, "setMyCommands");
  const [cs, started] = await call("POST", "/api/settings/clawbot/telegram/connect");
  assert.equal(cs, 200);
  const linkToken = /start=([A-Za-z0-9_-]+)/.exec(started.data.url)[1];
  await push({ chat: privateChat, from: owner, text: "/start " + linkToken });
  await next(1, "connect reply");

  // 1. /tasks with no enabled projects.
  await push({ chat: privateChat, from: owner, text: "/tasks" });
  rec("tasks with no enabled projects", await next(1, "/tasks empty"));

  // Seed 3 projects: alpha (full + manager chat), beta (explicit title-only), gamma (unset -> default title-only, no manager).
  const alphaPath = "/scratch/tg-tasks-alpha-" + label;
  const betaPath = "/scratch/tg-tasks-beta-" + label;
  const gammaPath = "/scratch/tg-tasks-gamma-" + label;
  for (const [name, p] of [["alpha", alphaPath], ["beta", betaPath], ["gamma", gammaPath]]) {
    mkdirSync(p, { recursive: true });
    assert.equal((await call("POST", "/api/projects", { name, path: p }))[0], 201);
  }
  const [mgrStatus, mgrRes] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Alpha Manager" });
  assert.ok(mgrStatus === 200 || mgrStatus === 201, JSON.stringify(mgrRes));
  const mgrId = mgrRes.data.id;
  assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: mgrId }))[0], 200);
  const [as, alphaSettings] = await call("PUT", "/api/tasks/projects/alpha/settings", { enabled: true });
  assert.equal(as, 200);
  const [bs, betaSettings] = await call("PUT", "/api/tasks/projects/beta/settings", { enabled: true });
  assert.equal(bs, 200);
  const [gs] = await call("PUT", "/api/tasks/projects/gamma/settings", { enabled: true });
  assert.equal(gs, 200);

  const seed = new Database(home + "/" + file);
  seed.query("UPDATE manager_chats SET telegram_detail='full' WHERE project_key=?").run(alphaPath);
  seed.query("INSERT INTO manager_project_settings(project_key,telegram_detail) VALUES(?,'title')").run(betaPath);
  seed.close();

  // 2. /tasks with an unknown project name.
  await push({ chat: privateChat, from: owner, text: "/tasks nope" });
  rec("tasks unknown project", await next(1, "/tasks nope"));

  // Create tasks across all 3 projects.
  const statusId = (settings, name) => settings.data.statuses.find((s) => s.name === name).id;
  const alphaInProgress = statusId(alphaSettings, "In progress");
  const betaInProgress = statusId(betaSettings, "In progress");

  const tomorrow = new Date(Date.now() + 86_400_000).toISOString().slice(0, 10);
  const [, tA1Res] = await call("POST", "/api/tasks", {
    project: "alpha",
    title: "Fix <pay> & log",
    statusId: alphaInProgress,
    urgency: "now",
    importance: "must",
    dueDate: tomorrow,
    nextStep: "rotate ghp_abcdefghijklmnopqrstuvwxyz0123456789 soon",
  });
  const tA1 = tA1Res.data.task;
  assert.ok(tA1?.id, JSON.stringify(tA1Res));

  const [, tA2Res] = await call("POST", "/api/tasks", {
    project: "alpha",
    title: "Child work",
    parentId: tA1.id,
    urgency: "week",
    importance: "nice",
  });
  assert.ok(tA2Res.data.task?.id);

  const [, tA3Res] = await call("POST", "/api/tasks", {
    project: "alpha",
    title: "Snoozed item",
    urgency: "later",
    importance: "nice",
  });
  assert.ok(tA3Res.data?.task?.id, JSON.stringify(tA3Res));
  const nextMonth = new Date(Date.now() + 30 * 86_400_000).toISOString().slice(0, 10);
  assert.equal((await call("PATCH", "/api/tasks/" + tA3Res.data.task.id, {
    revision: 1,
    snoozedUntil: nextMonth,
  }))[0], 200);

  const [, tB1Res] = await call("POST", "/api/tasks", {
    project: "beta",
    title: "Secret beta work",
    statusId: betaInProgress,
    urgency: "now",
    importance: "should",
    nextStep: "ACME secret details",
  });
  const tB1 = tB1Res.data.task;
  assert.ok(tB1?.id);

  const [, tG1Res] = await call("POST", "/api/tasks", {
    project: "gamma",
    title: "Gamma check",
    urgency: "today",
    importance: "must",
    nextStep: "Hidden gamma step",
  });
  assert.ok(tG1Res.data.task?.id);
  // Ordinary PPM POST /api/tasks must never send a Created Task Card on Telegram.
  await quiet(300);

  // 3. /tasks deck: ordering, detail levels, secret redaction, snoozed count, paging, position toast, filter.
  await push({ chat: privateChat, from: owner, text: "/tasks" });
  const deck1Raw = await nextRaw(1, "/tasks deck");
  const deck1Msg = deck1Raw[0].body;
  rec("deck card 1 (alpha full)", deck1Raw.map((c) => [c.method, c.body]));
  assert.ok(deck1Msg.text.includes("secret-looking value hidden"), "redacted token");
  assert.ok(!deck1Msg.text.includes("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
  assert.ok(deck1Msg.text.includes("1 snoozed"));

  // Position button toast (no edit).
  const posBtn = findButton(deck1Msg, (b) => b.text === "1 / 4");
  await press({ from: owner, data: posBtn.callback_data, message: { message_id: 600, chat: privateChat } });
  rec("position toast", await next(1, "position toast"));
  await quiet(250);

  // Page next -> beta/1 (explicit title-only).
  const nextBtn1 = findButton(deck1Msg, (b) => b.text === "›");
  await press({ from: owner, data: nextBtn1.callback_data, message: { message_id: 600, chat: privateChat } });
  const page2Raw = await nextRaw(2, "page to card 2");
  const deck2Edit = page2Raw.find((c) => c.method === "editMessageText").body;
  const deckMsgId = deck2Edit.message_id;
  assert.ok(!deck2Edit.text.includes("ACME"), "title-only hides nextStep");
  rec("deck card 2 (beta title-only)", page2Raw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Page next -> gamma/1 (unset detail -> default title-only, no manager -> Message about this task).
  const nextBtn2 = findButton(deck2Edit, (b) => b.text === "›");
  await press({ from: owner, data: nextBtn2.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const page3Raw = await nextRaw(2, "page to card 3");
  const deck3Edit = page3Raw.find((c) => c.method === "editMessageText").body;
  assert.ok(!deck3Edit.text.includes("Hidden gamma step"), "unset detail defaults to title-only");
  const gammaAboutBtn = findButton(deck3Edit, (b) => b.text.includes("Message about this task"));
  rec("deck card 3 (gamma default title-only)", page3Raw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Pressing "Message about this task" on gamma/1 (no manager, no working chat) returns toast only.
  await press({ from: owner, data: gammaAboutBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  rec("gamma about without manager toast", await next(1, "gamma about toast"));

  // Filter to gamma (1 of 1, no paging, no snoozed line).
  const gammaFilterBtn = findButton(deck3Edit, (b) => b.text === "gamma");
  await press({ from: owner, data: gammaFilterBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const gammaFilteredRaw = await nextRaw(2, "filter gamma");
  const gammaFilteredEdit = gammaFilteredRaw.find((c) => c.method === "editMessageText").body;
  assert.ok(!gammaFilteredEdit.text.includes("snoozed"));
  rec("filtered to gamma", gammaFilteredRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Filter back to All (back to alpha/1).
  const allFilterBtn = findButton(gammaFilteredEdit, (b) => b.text === "All");
  await press({ from: owner, data: allFilterBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const allFilteredRaw = await nextRaw(2, "filter all");
  const alphaCardEdit = allFilteredRaw.find((c) => c.method === "editMessageText").body;
  rec("filtered back to all", allFilteredRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 4. Mark alpha/1 Done -> result view with open children + Tell manager now / Next turn + Undo.
  const doneBtn = findButton(alphaCardEdit, (b) => b.text === "Done");
  const staleStatusCode = doneBtn.callback_data;
  await press({ from: owner, data: doneBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const doneRaw = await nextRaw(2, "mark done");
  const resultEdit = doneRaw.find((c) => c.method === "editMessageText").body;
  assert.ok(resultEdit.text.includes("<s>Fix &lt;pay&gt; &amp; log</s>"));
  assert.ok(resultEdit.text.includes("Status: In progress → <b>Done</b>"));
  assert.ok(resultEdit.text.includes("1 child task is still open."));
  rec("status changed to Done", doneRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Show open children -> Back.
  const childrenBtn = findButton(resultEdit, (b) => b.text === "Show open children (1)");
  await press({ from: owner, data: childrenBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const childrenRaw = await nextRaw(2, "show children");
  const childrenEdit = childrenRaw.find((c) => c.method === "editMessageText").body;
  assert.ok(childrenEdit.text.includes("Child work"));
  rec("open children view", childrenRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  const backBtn = findButton(childrenEdit, (b) => b.text === "‹ Back");
  await press({ from: owner, data: backBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const backRaw = await nextRaw(2, "back to result");
  const backEdit = backRaw.find((c) => c.method === "editMessageText").body;
  rec("back to result view", backRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Press Undo on result view -> restores alpha/1 to In progress with via='telegram' and reason='Undo from Telegram'.
  const undoBtn = findButton(backEdit, (b) => b.text === "↶ Undo");
  await press({ from: owner, data: undoBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const undoRaw = await nextRaw(2, "undo status");
  const restoredEdit = undoRaw.find((c) => c.method === "editMessageText").body;
  rec("undo restored card", undoRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  const verifyUndoDb = new Database(home + "/" + file, { readonly: true });
  const lastHist = verifyUndoDb.query("SELECT via, reason, kind FROM task_history WHERE task_id=? ORDER BY id DESC LIMIT 1").get(tA1.id);
  verifyUndoDb.close();
  rec("undo history row", lastHist);

  // Stale button from before redraw is refused.
  await press({ from: owner, data: staleStatusCode, message: { message_id: deckMsgId, chat: privateChat } });
  rec("stale deck button refused", await next(1, "stale deck button"));

  // 5. Conflict redraw: bump revision via PATCH /api/tasks/:id, then press a status button from the deck.
  const [ps, patched] = await call("PATCH", "/api/tasks/" + tA1.id, {
    revision: 3,
    title: "Fix <pay> & log v2",
  });
  assert.equal(ps, 200, JSON.stringify(patched));
  const conflictDoneBtn = findButton(restoredEdit, (b) => b.text === "Done");
  await press({ from: owner, data: conflictDoneBtn.callback_data, message: { message_id: deckMsgId, chat: privateChat } });
  const conflictRaw = await nextRaw(2, "conflict redraw");
  const conflictEdit = conflictRaw.find((c) => c.method === "editMessageText").body;
  assert.ok(conflictEdit.text.includes("Changed elsewhere — here is the current state."));
  assert.ok(conflictEdit.text.includes("Fix &lt;pay&gt; &amp; log v2"));
  rec("conflict redraw", conflictRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 6. Fresh deck on alpha -> Mark Done -> Next turn -> wait for auto-advance (2s).
  await push({ chat: privateChat, from: owner, text: "/tasks alpha" });
  const alphaDeckRaw = await nextRaw(1, "/tasks alpha");
  const alphaDeckMsg = alphaDeckRaw[0].body;
  const done2Btn = findButton(alphaDeckMsg, (b) => b.text === "Done");
  await press({ from: owner, data: done2Btn.callback_data, message: { message_id: 650, chat: privateChat } });
  const done2Raw = await nextRaw(2, "mark done on alpha deck");
  const done2Edit = done2Raw.find((c) => c.method === "editMessageText").body;
  const nextTurnBtn = findButton(done2Edit, (b) => b.text === "Next turn");
  await press({ from: owner, data: nextTurnBtn.callback_data, message: { message_id: done2Edit.message_id, chat: privateChat } });
  const nextTurnRaw = await nextRaw(2, "next turn result");
  rec("next turn pressed", nextTurnRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));
  // Wait for auto-advance (2s) to move to Child work (alpha/2).
  const advancedRaw = await nextRaw(1, "auto-advance after Next turn");
  rec("auto-advanced card", advancedRaw.map((c) => [c.method, c.body]));

  // 7. Ask manager -> armed prompt -> forwarded message refused -> Cancel.
  const advancedEdit = advancedRaw[0].body;
  const askMgrBtn = findButton(advancedEdit, (b) => b.text.includes("Ask manager"));
  await press({ from: owner, data: askMgrBtn.callback_data, message: { message_id: advancedEdit.message_id, chat: privateChat } });
  const armedRaw = await nextRaw(2, "ask manager armed");
  const armedMsg = armedRaw.find((c) => c.method === "sendMessage").body;
  rec("ask manager armed", armedRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Forwarded message while armed is refused.
  await push({
    chat: privateChat,
    from: owner,
    text: "someone else said do this",
    forward_origin: { type: "user", sender_user: { first_name: "Eve" } },
  });
  rec("forwarded refused while armed", await next(1, "forwarded refused"));

  // Cancel button disarms and edits the prompt.
  const cancelBtn = findButton(armedMsg, (b) => b.text === "Cancel");
  await press({ from: owner, data: cancelBtn.callback_data, message: { message_id: 680, chat: privateChat } });
  const cancelRaw = await nextRaw(2, "cancel task message");
  rec("ask manager cancelled", cancelRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 8. Assistant task-changes card: per-project detail hiding, Open chat inline link, and Undo #<id> press.
  const nowMs = Date.now();
  const cardId = "00000000-0000-4000-8000-000000000901";
  const withdrawn = JSON.stringify({ by: "manager", withdrawn: { reason: "recheck" }, at: 100 });
  const db2 = new Database(home + "/" + file);
  const hAlpha = db2.query(
    "INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_label,via,unattended,kind,changes_json) VALUES(?,?,?,'assistant','PPM Assistant','ppm',1,'updated',?)"
  ).run(tA1.id, alphaPath, nowMs, JSON.stringify([{ field: "urgency", before: "today", after: "now" }])).lastInsertRowid;
  const hBeta = db2.query(
    "INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_label,via,unattended,kind,changes_json) VALUES(?,?,?,'assistant','PPM Assistant','ppm',1,'updated',?)"
  ).run(tB1.id, betaPath, nowMs, JSON.stringify([{ field: "notes", before: null, after: "ACME secret" }])).lastInsertRowid;
  db2.query(
    "INSERT INTO assistant_cards(id,kind,project_key,title,body,status,payload_json,answer_json,created_at,updated_at) VALUES(?,?,?,?,?,'dismissed',?,?,?,?)"
  ).run(
    cardId,
    "done",
    null,
    "Made 2 task changes while you were away",
    "hub fallback body",
    JSON.stringify({
      byAssistant: true,
      taskChanges: [
        { historyId: Number(hAlpha), taskId: tA1.id, ref: "alpha/1", summary: 'alpha/1 "Fix <pay> & log v2": urgency changed', projectKey: alphaPath },
        { historyId: Number(hBeta), taskId: tB1.id, ref: "beta/1", summary: 'beta/1 "Secret beta work": notes changed to ACME secret', projectKey: betaPath },
        { historyId: null, taskId: null, ref: null, summary: "beta settings: statuses changed", projectKey: betaPath },
      ],
      taskChangesMore: 2,
    }),
    withdrawn,
    nowMs,
    nowMs,
  );
  db2.close();

  assert.equal((await call("POST", "/api/assistant/cards/" + cardId + "/restore"))[0], 200);
  const awayRaw = await nextRaw(1, "task changes card restored");
  const awayMsg = awayRaw[0].body;
  assert.ok(awayMsg.text.includes("alpha/1"), "alpha change shown");
  assert.ok(!awayMsg.text.includes("ACME"), "beta title-only hides ACME");
  assert.ok(awayMsg.text.includes("A settings change in beta (details in PPM)"));
  assert.ok(awayMsg.text.includes("Open chat · alpha/1"));
  rec("task changes card", awayRaw.map((c) => [c.method, c.body]));

  // Only alpha's Undo button exists (beta's detail is title-only so its undo #id is not shown).
  const awayRows = awayMsg.reply_markup?.inline_keyboard ?? [];
  const undoButtons = awayRows.flat().filter((b) => b.text.includes("Undo #"));
  assert.equal(undoButtons.length, 1, JSON.stringify(awayRows));
  await press({
    from: owner,
    data: undoButtons[0].callback_data,
    message: { message_id: 720, chat: privateChat, reply_markup: awayMsg.reply_markup },
  });
  const awayUndoRaw = await nextRaw(2, "task changes undo pressed");
  rec("task changes undo pressed", awayUndoRaw.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // Verify alpha/1 urgency was reverted to "today" in SQLite!
  const db3 = new Database(home + "/" + file, { readonly: true });
  const afterUndo = db3.query("SELECT urgency FROM tasks WHERE id=?").get(tA1.id);
  db3.close();
  rec("alpha/1 urgency after card undo", afterUndo);

  // Stop bridge cleanly.
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: false }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === false, "bridge stopped");
  return log;
}

const logs = [];
for (const [label, port, home, file, query] of servers) {
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(query).get();
  db.close();
  logs.push(await scenario(label, port, token, peers[label], home, file));
}
const [reference, rust] = logs;
assert.equal(rust.length, reference.length);
for (let i = 0; i < reference.length; i++) {
  assert.deepEqual(rust[i], reference[i], "step " + reference[i][0]);
}
console.log("PASS Assistant Telegram tasks", rust.length, "steps");
