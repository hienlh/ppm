// Paired TS==Rust contract for `/team` on Telegram:
// org-chart gating (/help, setMyCommands refresh on toggle, TEAM_OFF_TEXT, mid-deck turn-off),
// chart ordering (manager, departments, nested reportsTo, none-dept last, archived hidden),
// redact-before-truncate, per-project telegram_detail (full vs title), 10-row paging,
// position toast, stale button refusal, project filter chips, member detail card with Rules +
// Open in PPM, Back / Refresh, missing-member fallback, and case-insensitive `/team <project>`.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync, readFileSync } from "node:fs";

const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const good = "123456789:" + "A".repeat(35);
const servers = [
  ["ts", Number(process.env.PPM_REF_PORT), process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  ["rust", Number(process.env.PPM_RS_PORT), process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];

const norm = (value) => JSON.parse(
  JSON.stringify(value)
    .replace(/"callback_data":"a:[A-Za-z0-9_-]+"/g, '"callback_data":"a:CODE"')
    .replace(/start=[A-Za-z0-9_-]{16,}/g, "start=TOKEN")
    .replace(/http:\/\/localhost:\d+/g, "http://localhost:PORT")
    .replace(/openChat=(claude|codex)(?:%2F|\/)[A-Za-z0-9_.-]+/g, "openChat=$1%2FSID")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "UUID")
    .replace(/"message_id":\d+/g, '"message_id":"MID"'),
);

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
  const quiet = async (ms = 350) => {
    await sleep(ms);
    assert.equal((await outgoing()).length, seenCalls, "nothing more was sent");
  };

  const owner = { id: 7, first_name: "Ann", username: "ann" };
  const privateChat = { id: 7, type: "private" };

  // 1. Start the Telegram bridge while agent org chart is OFF.
  assert.equal((await call("PUT", "/api/settings/clawbot/telegram", { bot_token: good }))[0], 200);
  seenCalls = (await outgoing()).length;
  assert.equal((await call("PUT", "/api/settings/clawbot", { enabled: true, debounce_ms: 50 }))[0], 200);
  await waitFor(async () => (await call("GET", "/api/assistant/telegram"))[1].data.running === true, "bridge running");
  const initMenu = await next(1, "initial setMyCommands (org off)");
  assert.ok(!initMenu[0][1].commands.some((c) => c.command === "team"), "team omitted when org off");
  rec("initial setMyCommands org off", initMenu);

  // Connect chat 7.
  const [cs, started] = await call("POST", "/api/settings/clawbot/telegram/connect");
  assert.equal(cs, 200);
  const linkToken = /start=([A-Za-z0-9_-]+)/.exec(started.data.url)[1];
  await push({ chat: privateChat, from: owner, text: "/start " + linkToken });
  await next(1, "connect reply");

  // 2. While org is off: /help hides /team; /team (with or without args) says not available.
  await push({ chat: privateChat, from: owner, text: "/help" });
  const helpOff = await next(1, "/help org off");
  assert.ok(!helpOff[0][1].text.includes("/team"));
  rec("help org off", helpOff);

  await push({ chat: privateChat, from: owner, text: "/team" });
  rec("team while org off", await next(1, "/team off"));

  await push({ chat: privateChat, from: owner, text: "/team alpha" });
  rec("team arg while org off", await next(1, "/team alpha off"));

  // 3. Turn org ON -> setMyCommands refreshes with /team right after /cards; /help includes /team.
  assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
  const menuOn = await next(1, "setMyCommands after org on");
  const cmdNames = menuOn[0][1].commands.map((c) => c.command);
  assert.equal(cmdNames[cmdNames.indexOf("cards") + 1], "team");
  rec("setMyCommands org on", menuOn);

  await push({ chat: privateChat, from: owner, text: "/help" });
  const helpOn = await next(1, "/help org on");
  assert.ok(helpOn[0][1].text.includes("/team"));
  rec("help org on", helpOn);

  // 4. /team before any projects have members.
  await push({ chat: privateChat, from: owner, text: "/team" });
  rec("team empty", await next(1, "/team empty"));

  // 5. Seed two projects: alpha (full detail, 2 depts, nested reporting, secret in chatTitle, rules, task)
  // and beta (title-only detail, manager + member + archived member) -> 12 active rows total (2 pages).
  const alphaPath = "/scratch/tg-team-alpha-" + label;
  const betaPath = "/scratch/tg-team-beta-" + label;
  for (const [name, p] of [["alpha", alphaPath], ["beta", betaPath]]) {
    mkdirSync(p, { recursive: true });
    assert.equal((await call("POST", "/api/projects", { name, path: p }))[0], 201);
  }
  const newChat = async (project, title, providerId = "claude") => {
    const [st, res] = await call("POST", `/api/project/${project}/chat/sessions`, { providerId, title });
    assert.ok(st === 200 || st === 201, JSON.stringify({ st, res }));
    const db = new Database(home + "/" + file);
    db.query("INSERT INTO session_titles(session_id, title) VALUES(?, ?) ON CONFLICT(session_id) DO UPDATE SET title = excluded.title").run(res.data.id, title);
    db.close();
    return res.data.id;
  };

  const secret = "sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyzABCD";
  const alphaMgr = await newChat("alpha", `Alpha lead key ${secret} tail`);
  assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: alphaMgr }))[0], 200);
  const betaMgr = await newChat("beta", "Secret beta manager title");
  assert.equal((await call("PUT", "/api/assistant/managers/beta", { sessionId: betaMgr }))[0], 200);

  // Set telegram_detail: alpha=full, beta=title.
  const seed = new Database(home + "/" + file);
  seed.query("UPDATE manager_chats SET telegram_detail='full' WHERE project_key=?").run(alphaPath);
  seed.query("UPDATE manager_chats SET telegram_detail='title' WHERE project_key=?").run(betaPath);
  seed.close();

  // Departments on alpha: create Ops first, API second -> alphabetical sort puts API before Ops, none last.
  const [, opsDept] = await call("POST", "/api/org/departments", { project: "alpha", name: "Ops" });
  await Bun.sleep(5); // departments list by created_at in ms, then random id: a tie comes back in either order
  const [, apiDept] = await call("POST", "/api/org/departments", { project: "alpha", name: "API" });
  const opsId = opsDept.data.department.id;
  const apiId = apiDept.data.department.id;

  // Global rule layer: 2 lines (external API edit emits one rules_note card on both TS and Rust).
  assert.equal((await call("PUT", "/api/org/rules/layer", { kind: "global", id: "*", text: "Keep logs clean\nNever leak secrets" }))[0], 200);
  await next(1, "rules_note card for global rules edit");

  // Alpha members: 1 no-dept, 1 Ops, 1 API Dev, 1 API Junior (reports to API Dev), + 5 more Ops workers = 9 active + 1 archived.
  const addMember = async (project, title, chatTitle, extra = {}) => {
    await sleep(5);
    const sid = await newChat(project, chatTitle);
    const [st, res] = await call("POST", "/api/org/members", { project, sessionId: sid, title, ...extra });
    assert.equal(st, 201, JSON.stringify({ st, res }));
    return sid;
  };
  await addMember("alpha", "Floater", "Loose ends");
  await addMember("alpha", "Ops Lead", "Nightly deploy", { departmentId: opsId });
  const apiDev = await addMember("alpha", "API Dev", "Billing routes", { departmentId: apiId });
  await addMember("alpha", "API Junior", "Schema tests", { departmentId: apiId, superiorSessionId: apiDev });
  for (let i = 1; i <= 5; i++) {
    await addMember("alpha", `Ops Worker ${i}`, `Worker task ${i}`, { departmentId: opsId });
  }
  const alphaArch = await addMember("alpha", "Archived Alpha", "Should not show");
  assert.equal((await call("POST", `/api/org/members/${alphaArch}/archive`, {}))[0], 200);

  // Assign a live working task to apiDev on alpha so detail card shows "Working on:".
  const [tsA, alphaTaskSettings] = await call("PUT", "/api/tasks/projects/alpha/settings", { enabled: true });
  assert.equal(tsA, 200);
  const inProgress = alphaTaskSettings.data.statuses.find((s) => s.name === "In progress").id;
  const [, taskRes] = await call("POST", "/api/tasks", {
    project: "alpha",
    title: "Fix <webhook> & retry",
    statusId: inProgress,
    urgency: "now",
    importance: "must",
  });
  const taskId = taskRes.data.task.id;
  const tdb = new Database(home + "/" + file);
  tdb.query("UPDATE tasks SET working_session_id=? WHERE id=?").run(apiDev, taskId);
  tdb.close();

  // Beta members: 1 active (title-only hides chatTitle) + 1 archived.
  const betaHelper = await addMember("beta", "Beta Helper", "Hidden beta chat title");
  const betaArch = await addMember("beta", "Archived Beta", "Hidden archived");
  assert.equal((await call("POST", `/api/org/members/${betaArch}/archive`, {}))[0], 200);

  // 6. /team unknown project.
  await push({ chat: privateChat, from: owner, text: "/team nope" });
  rec("team unknown project", await next(1, "/team nope"));

  // 7. /team -> page 1 of 2 (12 active rows total: 10 in alpha + 2 in beta).
  await push({ chat: privateChat, from: owner, text: "/team" });
  const [deckMsgCall] = await nextRaw(1, "/team page 1");
  const deckMsg = deckMsgCall.body;
  const deckMsgId = deckMsgCall.response?.message_id ?? 101;
  assert.ok(!deckMsg.text.includes("sk-ant"), "secret must be redacted before truncating: " + deckMsg.text);
  assert.ok(deckMsg.text.includes("[REDACTED]"), "redaction marker present: " + deckMsg.text);
  assert.ok(!deckMsg.text.includes("Archived Alpha"));
  assert.ok(deckMsg.text.includes("\u00a0\u00a0└ 3."), "depth 2 NBSP indent: " + deckMsg.text);
  rec("team page 1", [deckMsgCall.method, deckMsg]);

  // 8. Press Next (›) -> edits in place to page 2 of 2; beta titles hidden.
  const nextBtn = findButton(deckMsg, (b) => b.text === "›");
  await press({ id: "cb-next", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: nextBtn.callback_data });
  const nextOut = await nextRaw(2, "next page");
  const page2Msg = nextOut.find((c) => c.method === "editMessageText").body;
  assert.ok(!page2Msg.text.includes("Secret beta manager title"));
  assert.ok(!page2Msg.text.includes("Hidden beta chat title"));
  assert.ok(!page2Msg.text.includes("Archived Beta"));
  rec("press next page 2", nextOut.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 9. Press position button ("2 / 2") -> toast only, no edit.
  const posBtn = findButton(page2Msg, (b) => b.text === "2 / 2");
  await press({ id: "cb-pos", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: posBtn.callback_data });
  rec("press position", await next(1, "position toast"));
  await quiet();

  // 10. Press stale button from page 1 -> "This button is no longer valid."
  await press({ id: "cb-stale", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: nextBtn.callback_data });
  rec("press stale button", await next(1, "stale toast"));
  await quiet();

  // 11. Filter to beta via project chip.
  const betaChip = findButton(page2Msg, (b) => b.text === "beta");
  await press({ id: "cb-beta", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: betaChip.callback_data });
  const betaOut = await nextRaw(2, "filter beta");
  const betaMsg = betaOut.find((c) => c.method === "editMessageText").body;
  rec("filter beta", betaOut.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 12. Open Beta Helper (title-only detail card: hides chatTitle/Working on/Schedules, keeps Rules + link).
  const openBetaBtn = findButton(betaMsg, (b) => b.text.includes("Beta Helper"));
  await press({ id: "cb-open-beta", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: openBetaBtn.callback_data });
  const betaDetailOut = await nextRaw(2, "open beta helper");
  const betaDetailMsg = betaDetailOut.find((c) => c.method === "editMessageText").body;
  assert.ok(!betaDetailMsg.text.includes("Hidden beta chat title"));
  assert.ok(!betaDetailMsg.text.includes("Working on:"));
  assert.ok(!betaDetailMsg.text.includes("Schedules:"));
  assert.ok(/Rules: [1-9]\d* lines?/.test(betaDetailMsg.text), betaDetailMsg.text);
  rec("detail beta title-only", betaDetailOut.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 13. Archive Beta Helper while detail card is open, then press Refresh -> falls back to list with note.
  assert.equal((await call("POST", `/api/org/members/${betaHelper}/archive`, {}))[0], 200);
  const refreshGoneBtn = findButton(betaDetailMsg, (b) => b.text.includes("Refresh"));
  await press({ id: "cb-refresh-gone", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: refreshGoneBtn.callback_data });
  const goneOut = await nextRaw(2, "refresh missing member");
  const goneMsg = goneOut.find((c) => c.method === "editMessageText").body;
  assert.ok(goneMsg.text.includes("<i>That agent is no longer on the team.</i>"));
  rec("refresh after member archived", goneOut.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 14. Switch filter back to All, open API Dev (full detail card: Working on, Department, Rules, Open in PPM).
  const allChip = findButton(goneMsg, (b) => b.text === "All");
  await press({ id: "cb-all", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: allChip.callback_data });
  const allOut = await nextRaw(2, "filter all");
  const allMsg = allOut.find((c) => c.method === "editMessageText").body;
  const openApiBtn = findButton(allMsg, (b) => b.text.includes("API Dev"));
  await press({ id: "cb-open-api", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: openApiBtn.callback_data });
  const apiDetailOut = await nextRaw(2, "open api dev");
  const apiDetailMsg = apiDetailOut.find((c) => c.method === "editMessageText").body;
  assert.ok(apiDetailMsg.text.includes("Department: API"));
  assert.ok(apiDetailMsg.text.includes("Working on: alpha/1 Fix &lt;webhook&gt; &amp; retry"));
  assert.ok(apiDetailMsg.text.includes("Schedules: 0"));
  assert.ok(/Rules: [1-9]\d* lines?/.test(apiDetailMsg.text), apiDetailMsg.text);
  rec("detail alpha full", apiDetailOut.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 15. Press Back from detail card -> back to list.
  const backBtn = findButton(apiDetailMsg, (b) => b.text.includes("Back"));
  await press({ id: "cb-back", from: owner, message: { message_id: deckMsgId, chat: privateChat }, data: backBtn.callback_data });
  const backOut = await nextRaw(2, "back to list");
  rec("back to list", backOut.map((c) => [c.method, c.body]).sort((a, b) => a[0].localeCompare(b[0])));

  // 16. Case-insensitive `/team ALPHA` -> new deck filtered to alpha.
  await push({ chat: privateChat, from: owner, text: "/team ALPHA" });
  const [alphaDeckCall] = await nextRaw(1, "/team ALPHA");
  const alphaDeckMsg = alphaDeckCall.body;
  const alphaDeckId = alphaDeckCall.response?.message_id ?? 102;
  rec("team case-insensitive project", [alphaDeckCall.method, alphaDeckMsg]);

  // 17. Turn org OFF -> setMyCommands drops /team; pressing Refresh on open deck drops it; /team says off.
  assert.equal((await call("PUT", "/api/org/settings", { enabled: false }))[0], 200);
  const menuOff = await next(1, "setMyCommands after org off");
  assert.ok(!menuOff[0][1].commands.some((c) => c.command === "team"));
  rec("setMyCommands org off again", menuOff);

  const refreshOffBtn = findButton(alphaDeckMsg, (b) => b.text.includes("Refresh"));
  await press({ id: "cb-off", from: owner, message: { message_id: alphaDeckId, chat: privateChat }, data: refreshOffBtn.callback_data });
  rec("press refresh after org off", await next(1, "org off toast"));
  await quiet();

  await push({ chat: privateChat, from: owner, text: "/team" });
  rec("team off again", await next(1, "/team off again"));

  return log;
}

const logs = {};
for (const [label, port, home, file, sql] of servers) {
  const db = new Database(home + "/" + file, { readonly: true });
  const token = db.query(sql).get().token;
  db.close();
  logs[label] = await scenario(label, port, token, peers[label], home, file);
}

for (let i = 0; i < Math.max(logs.ts.length, logs.rust.length); i++) {
  const a = logs.ts[i];
  const b = logs.rust[i];
  assert.deepEqual(b, a, `step ${i} (${a?.[0]} vs ${b?.[0]})`);
}
console.log(`p8-telegram-team: PASS (${logs.rust.length} steps, TS == Rust)`);
