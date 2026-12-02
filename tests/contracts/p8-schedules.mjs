// Paired contract for prompt schedules (/api/schedules) on the reference (8305) and Rust (8303).
// Both servers are driven concurrently with identical requests; every step is recorded and the two
// records must match after the fields that legitimately differ (clock stamps, uuids, library text)
// are scrubbed. Script and session schedules are not part of it (docs/p8-schedules.md).
import assert from "node:assert/strict";
import {Database} from "bun:sqlite";
import {mkdirSync} from "node:fs";

const SERVERS = [
  [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const sleep = ms => new Promise(r => setTimeout(r, ms));
const STAMPS = new Set(["created_at", "updated_at", "last_run_at", "started_at", "ended_at", "since", "restartAt"]);
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ISO_MINUTE = /^\d{4}-\d\d-\d\dT\d\d:\d\d:00\.000Z$/;
const ISO_SECOND = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.000Z$/;
const isSixFieldCron = expr => typeof expr === "string" && expr.trim().split(/\s+/).length === 6;

// What a record keeps of a value: clock stamps and generated ids are checked for shape, not value.
function scrub(v, key = "", cronExpr = null) {
  if (Array.isArray(v)) return v.map(x => scrub(x, key, cronExpr));
  if (v && typeof v === "object") {
    const nextCron = typeof v.cron_expr === "string" ? v.cron_expr : cronExpr;
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, scrub(x, k, nextCron)]));
  }
  if (key === "pid" && typeof v === "number") return "<pid>";
  if (typeof v === "string") {
    if (STAMPS.has(key)) return "<stamp>";
    if (UUID.test(v)) return "<uuid>";
    // Decide <second> vs <minute> by cron shape so a 6-field cron whose next fire lands on :00 stays "<second>".
    if (key === "next_fire_at") {
      if (isSixFieldCron(cronExpr)) return ISO_SECOND.test(v) ? "<second>" : v;
      return ISO_MINUTE.test(v) ? "<minute>" : ISO_SECOND.test(v) ? "<second>" : v;
    }
    return v.replace(/(sched|missing)-(8303|8305)/g, "$1-<port>").replace(/Invalid cron expression: .*/g, "Invalid cron expression: <library text>").replace(/failed:\d+/, "failed:<run>");
  }
  return v;
}

async function drive(port, home, file, query) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file);
  db.exec("PRAGMA busy_timeout = 10000");
  const {token} = db.query(query).get();
  const headers = {Authorization: "Bearer " + token, "Content-Type": "application/json"};
  const call = async (method, path, body, raw) => {
    const response = await fetch("http://127.0.0.1:" + port + "/api" + path, {method, headers, body: raw ?? (body === undefined ? undefined : JSON.stringify(body))});
    return [response.status, await response.json().catch(() => null)];
  };
  const record = [];
  const note = (label, value) => record.push([label, scrub(value)]);
  const project = "/scratch/sched-" + port;
  const frames = [];
  const open = async () => {
    const ws = new WebSocket("ws://127.0.0.1:" + port + "/ws/global?token=" + encodeURIComponent(token));
    await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
    ws.onmessage = ({data}) => frames.push(JSON.parse(data));
    return ws;
  };
  const heard = () => frames.filter(f => f.type === "schedules:changed").length;
  const changed = async (what, action) => {
    const before = heard();
    const result = await action();
    for (let i = 0; i < 40 && heard() === before; i++) await sleep(50);
    assert(heard() > before, port + " sent no schedules:changed after " + what);
    return result;
  };
  const runsOf = async id => (await call("GET", "/schedules/" + id + "/runs"))[1].data;
  const waitRun = async (id, runId, ms = 60000) => {
    for (const end = Date.now() + ms; Date.now() < end; await sleep(250)) {
      const run = (await runsOf(id)).find(r => r.id === runId);
      if (run && run.status !== "running") return run;
    }
    throw Error(port + " run " + runId + " did not finish");
  };
  const valid = {name: "Daily report", cron_expr: "0 0 1 1 *", prompt: "write the report", project_path: project};
  const stable = async id => (await call("GET", "/schedules/" + id))[1].data;

  if (process.env.RESTARTED) {
    let [, listed] = await call("GET", "/schedules");
    // A session schedule that came due while the server was off is delivered once; its chat is hollow, so it pauses.
    for (const end = Date.now() + 20000; Date.now() < end && !listed.data.find(s => s.name === "Overdue one-shot")?.paused_reason; await sleep(300)) listed = (await call("GET", "/schedules"))[1];
    const byName = Object.fromEntries(listed.data.map(s => [s.name, s]));
    assert(byName["Overdue one-shot"]?.paused_reason, port + " did not deliver the schedule that came due while it was off");
    const far = byName["Seeded future"];
    assert(far, port + " lost its schedules across a restart");
    const next = new Date(new Date().getFullYear() + 1, 0, 1).toISOString();
    assert.equal(far.next_fire_at, next, port + " next fire not recomputed from now");
    assert.deepEqual(far.next_fires.slice(0, 1), [next]);
    const runs = (await call("GET", "/schedules/" + far.id + "/runs?limit=50"))[1].data;
    assert.equal(runs.filter(r => r.error === "orphaned: server restart").length, 1, port + " stale running run not orphaned");
    assert.equal(runs.filter(r => r.status === "running").length, 1, port + " recent running run was touched");
    assert.equal(runs.length, 2, port + " 31-day-old run kept");
    assert.equal(byName["Disabled stays off"].enabled, 0);
    assert.notEqual(byName["Timed tick"].last_run_at, null, port + " lost the timed run's last_run_at");
    note("restart-list", listed.data.map(s => ({name: s.name, enabled: s.enabled, status: s.status, mode: s.mode, kind: s.kind, ...(s.kind === "session" ? {paused: s.paused_reason, pending: !!s.pending_since, enabled: s.enabled} : {}), next: s.name === "Timed tick" ? typeof s.next_fire_at : s.cron_expr.trim().split(/\s+/).length > 5 ? "<second cron: " + typeof s.next_fire_at + ">" : s.next_fire_at})));
    db.close();
    return record;
  }

  mkdirSync(project);
  assert.equal((await call("POST", "/projects", {name: "sched", path: project}))[0], 201);
  mkdirSync(project + "-other");
  assert.equal((await call("POST", "/projects", {name: "sched-other", path: project + "-other"}))[0], 201);
  const ws = await open();

  // Auth.
  note("no token", (await fetch("http://127.0.0.1:" + port + "/api/schedules")).status);
  note("empty list", await call("GET", "/schedules"));

  // Creation is refused with every problem listed.
  const refusals = [
    ["array body", null, "[1]"], ["not json", null, "{"], ["empty", {}],
    ["blank name", {...valid, name: "  "}], ["long name", {...valid, name: "x".repeat(101)}], ["number name", {...valid, name: 5}],
    ["long description", {...valid, description: "d".repeat(2001)}], ["no project", {...valid, project_path: undefined}], ["empty project", {...valid, project_path: ""}],
    ["no cron", {...valid, cron_expr: undefined}], ["blank cron", {...valid, cron_expr: "  "}], ["six fields", {...valid, cron_expr: "0 0 0 1 1 *"}],
    ["bad cron", {...valid, cron_expr: "61 * * * *"}], ["never fires", {...valid, cron_expr: "0 0 30 2 *"}], ["four fields", {...valid, cron_expr: "* * * *"}],
    ["padded cron", {...valid, cron_expr: " 0 0 1 1 *"}], ["double space", {...valid, cron_expr: "0  0 1 1 *"}], ["plus", {...valid, cron_expr: "0 0 1 * +1"}],
    ["no prompt", {...valid, prompt: undefined}], ["blank prompt", {...valid, prompt: " \n"}], ["huge prompt", {...valid, prompt: "p".repeat(100001)}],
    ["script", {...valid, script: "x"}], ["inputs", {...valid, inputs: [{key: "a", label: "A", type: "text"}]}], ["empty inputs ok", {...valid, name: "Empty inputs", inputs: []}, null, true],
    ["always-on", {...valid, mode: "always-on"}], ["bad mode", {...valid, mode: "sometimes"}], ["bad kind", {...valid, kind: "other"}],
    ["timeout low", {...valid, timeout_ms: 9999}], ["timeout high", {...valid, timeout_ms: 21600001}], ["timeout float", {...valid, timeout_ms: 10000.5}], ["timeout null", {...valid, timeout_ms: null}],
    ["turns zero", {...valid, max_turns: 0}], ["turns float", {...valid, max_turns: 1.5}], ["turns string", {...valid, max_turns: "3"}],
    ["bad mode value", {...valid, permission_mode: "root"}], ["null permission", {...valid, permission_mode: null}],
    ["zone valid", {...valid, timezone: "Europe/London"}], ["zone invalid", {...valid, timezone: "Mars/Base"}], ["zone empty ok", {...valid, name: "Empty zone", timezone: ""}, null, true],
    ["input values", {...valid, inputValues: {a: 1}}], ["secrets", {...valid, secrets: {a: "x"}}], ["input values array", {...valid, inputValues: []}],
    ["bad owner", {...valid, created_by_session_id: "short"}], ["several", {name: "", cron_expr: "x", prompt: "", project_path: ""}],
  ];
  const kept = [];
  for (const [label, body, raw, creates] of refusals) {
    const out = await call("POST", "/schedules", body ?? undefined, raw);
    note("create " + label, [out[0], creates ? out[1].ok : out[1]]);
    if (creates && out[1].ok) kept.push(out[1].data.id);
  }
  for (const id of kept) assert.equal((await call("DELETE", "/schedules/" + id))[0], 200);

  // A created schedule: its overview, its fires, and the event a second device hears.
  const [created, made] = await changed("create", () => call("POST", "/schedules", {...valid, description: "  kept  "}));
  assert.equal(created, 201);
  const id = made.data.id;
  assert.equal(made.data.next_fire_at, made.data.next_fires[0]);
  assert.equal(made.data.next_fires.length, 3);
  assert.equal(made.data.permission_mode, "bypassPermissions");
  assert.equal(made.data.timeout_ms, 1800000);
  assert.equal(made.data.max_turns, null);
  assert.equal(made.data.project_name, "sched");
  assert.equal(made.data.provider_id, "claude");
  note("created", made);
  note("get", await call("GET", "/schedules/" + id));
  note("get /schedules/999", (await call("GET", "/schedules/999"))[0]);
  // An id that is not all digits is no schedule route: a GET gets the app shell, anything else the plain 404.
  for (const method of ["GET", "POST", "PATCH", "DELETE"]) {
    for (const path of ["/schedules/abc", "/schedules/12x", "/schedules/abc/run-now", "/schedules/abc/runs", "/schedules/abc/dismiss", "/schedules/abc/owner"]) {
      const response = await fetch("http://127.0.0.1:" + port + "/api" + path, {method, headers, body: method === "GET" ? undefined : "{}"});
      note("non-numeric " + method + " " + path, [response.status, (response.headers.get("content-type") ?? "").toLowerCase(), (await response.text()).slice(0, 15).toLowerCase()]);
    }
  }
  note("session filter bad", await call("GET", "/schedules?session=x"));
  note("task filter bad", await call("GET", "/schedules?task=nope"));
  note("task filter empty", await call("GET", "/schedules?task=" + crypto.randomUUID()));
  note("enabledOnly", (await call("GET", "/schedules?enabledOnly=true"))[1].data.length);

  // Editing.
  const patch = (body, raw) => call("PATCH", "/schedules/" + id, body, raw);
  note("patch array body", await patch(undefined, "[]"));
  note("patch missing", await call("PATCH", "/schedules/999", {name: "x"}));
  for (const [label, body] of [
    ["empty name", {name: ""}], ["kind change", {kind: "script"}], ["kind same", {kind: "prompt"}], ["blank project", {project_path: ""}],
    ["bad cron", {cron_expr: "nope"}], ["blank prompt", {prompt: ""}], ["always-on", {mode: "always-on"}], ["inputs", {inputs: [{key: "a", label: "A", type: "text"}]}],
    ["timeout", {timeout_ms: 5}], ["turns", {max_turns: -1}], ["permission", {permission_mode: "x"}], ["script", {script: "x"}], ["several", {name: 1, cron_expr: "x", prompt: 3}],
  ]) note("patch " + label, await patch(body));
  const before = await stable(id);
  const noChange = await patch({});
  assert.equal(noChange[1].data.updated_at, before.updated_at);
  note("patch empty", noChange);
  note("patch name", await changed("patch", () => patch({name: "  Renamed  ", description: "d2"})));
  const recron = (await patch({cron_expr: "30 4 * * *", max_turns: 3, timeout_ms: 20000, permission_mode: "plan"}))[1].data;
  assert.equal(recron.next_fires.length, 3);
  assert(recron.next_fires.every(t => new Date(t).getHours() === 4 && new Date(t).getMinutes() === 30), "fires at 04:30 local time");
  note("patch cron", recron);
  const off = (await patch({enabled: false}))[1].data;
  assert.deepEqual(off.next_fires, []);
  note("disable", off);
  note("enable", await patch({enabled: true}));
  note("falsy string enable", (await patch({enabled: ""}))[1].data.enabled);
  note("truthy string enable", (await patch({enabled: "no"}))[1].data.enabled);
  note("clear turns", (await patch({max_turns: null}))[1].data.max_turns);
  await patch({cron_expr: valid.cron_expr, permission_mode: "bypassPermissions", timeout_ms: 1800000});

  // Runs: a prompt through the CLI against the fixture API, its chat, and the history that records it.
  const first = (await changed("run-now", () => call("POST", "/schedules/" + id + "/run-now")))[1].data;
  note("run-now", first.wasRunning);
  assert.equal(typeof first.runId, "number");
  const done = await waitRun(id, first.runId);
  assert.equal(done.status, "done", JSON.stringify(done));
  assert.equal(done.output_truncated, "Reply to: write the report");
  assert.equal(done.error, null);
  assert(done.ended_at && done.started_at);
  const afterFirst = await stable(id);
  assert(UUID.test(afterFirst.session_id), "the schedule keeps a chat");
  assert.equal(done.session_id, afterFirst.session_id);
  assert(afterFirst.last_run_at);
  assert.equal(afterFirst.last_run.id, first.runId);
  assert.equal(afterFirst.last_run.status, "done");
  assert.equal(afterFirst.last_run.session_id, afterFirst.session_id);
  assert.equal(afterFirst.status.state, "idle");
  note("after first run", afterFirst);
  note("first run row", done);
  const sessions = (await call("GET", "/project/sched/chat/sessions"))[1].data.sessions;
  assert.equal(sessions.filter(s => s.id === afterFirst.session_id && s.title === "Schedule: Renamed").length, 1, port + " schedule chat not listed");
  const second = (await call("POST", "/schedules/" + id + "/run-now"))[1].data;
  const secondDone = await waitRun(id, second.runId);
  assert.equal(secondDone.session_id, afterFirst.session_id, "the second run resumes the same chat");
  assert.equal(secondDone.status, "done", JSON.stringify(secondDone));
  const runs = await runsOf(id);
  assert.deepEqual(runs.map(r => r.id), [second.runId, first.runId]);
  note("runs limit 1", (await call("GET", "/schedules/" + id + "/runs?limit=1"))[1].data.map(r => r.id === second.runId));
  note("runs limit abc", (await call("GET", "/schedules/" + id + "/runs?limit=abc"))[1].data.length);
  note("runs limit 0", (await call("GET", "/schedules/" + id + "/runs?limit=0"))[1].data.length);
  note("runs limit -1", (await call("GET", "/schedules/" + id + "/runs?limit=-1"))[1].data.length);
  note("runs limit 999", (await call("GET", "/schedules/" + id + "/runs?limit=999"))[1].data.length);
  note("runs missing", (await call("GET", "/schedules/999/runs"))[0]);
  note("run-now missing", (await call("POST", "/schedules/999/run-now"))[0]);

  // A slow prompt is seen running, from the list and from the schedule.
  const slow = (await call("POST", "/schedules", {...valid, name: "Slow one", prompt: "be slow please"}))[1].data;
  const slowRun = (await call("POST", "/schedules/" + slow.id + "/run-now"))[1].data;
  let seenRunning = false;
  for (let i = 0; i < 40 && !seenRunning; i++) {
    seenRunning = (await stable(slow.id)).status.state === "running";
    if (!seenRunning) await sleep(100);
  }
  assert(seenRunning, port + " never reported the slow run as running");
  const listedRunning = (await call("GET", "/schedules"))[1].data.find(s => s.id === slow.id);
  assert.equal(listedRunning.last_run.status, "running");
  const slowDone = await waitRun(slow.id, slowRun.runId, 90000);
  assert.equal(slowDone.status, "done");
  assert.equal((await stable(slow.id)).status.state, "idle");
  note("slow run", [seenRunning, slowDone.output_truncated.startsWith("Working through it slowly")]);

  // A failed run (seeded: the fixture API cannot fail one) raises the red dot, and its key can be dismissed.
  const broken = (await call("POST", "/schedules", {...valid, name: "Broken folder", project_path: "/scratch/missing-" + port}))[1].data;
  note("missing folder project name", broken.project_name);
  const brokenRun = {runId: Number(db.query("INSERT INTO schedule_runs(schedule_id,status,error,ended_at) VALUES(?,'error','boom',datetime('now')) RETURNING id").get(broken.id).id)};
  const failed = (await runsOf(broken.id)).find(r => r.id === brokenRun.runId);
  assert.equal(failed.status, "error");
  note("failed run", failed);
  note("failed schedule", await stable(broken.id));
  const key = "failed:" + brokenRun.runId;
  const dismissPath = "/schedules/" + broken.id + "/dismiss";
  note("dismiss missing", (await call("POST", "/schedules/999/dismiss", {key}))[0]);
  note("dismiss no body", await call("POST", dismissPath, undefined, "[]"));
  note("dismiss no key", await call("POST", dismissPath, {}));
  note("dismiss number", await call("POST", dismissPath, {key: 5}));
  note("dismiss stale", await call("POST", dismissPath, {key: "failed:999"}));
  const dismissed = await changed("dismiss", () => call("POST", dismissPath, {key}));
  assert.equal(dismissed[1].data.attention_dismissed, key);
  note("dismissed", [dismissed[0], dismissed[1].data.attention_dismissed]);
  assert.equal((await call("POST", dismissPath, {key: null}))[1].data.attention_dismissed, null);
  note("dismiss healthy", (await call("POST", "/schedules/" + id + "/dismiss", {key: "failed:1"}))[0]);

  // Owners.
  // Cron spellings croner reads its own way: `?` is the moment the pattern is read, a weekday then `L` is the weekday.
  for (const [what, cron, zone] of [["question day", "0 0 ? * *"], ["question weekday", "0 0 * * ?", "Asia/Tokyo"], ["weekday L", "0 0 1 * 5L"], ["weekday range L", "0 0 * * 1-5L"],
    ["nth L", "0 0 * * 5#L"], ["bare L weekday", "0 0 * * L"], ["W day", "0 0 15W * *"], ["tab between fields", "0\t0 * * *"]]) {
    const r = await call("POST", "/schedules", {...valid, name: "Cron " + what, cron_expr: cron, timezone: zone, enabled: false});
    note("cron " + what, [r[0], r[1].data?.cron_expr, r[1].data?.next_fire_at, r[1].error]);
    if (r[1].data) await call("DELETE", "/schedules/" + r[1].data.id);
  }
  const chat = (await call("POST", "/project/sched/chat/sessions", {title: "Owner chat"}))[1].data.id;
  const stranger = (await call("POST", "/project/sched-other/chat/sessions", {title: "Other project chat"}))[1].data.id;
  const owner = (body, raw) => call("PATCH", "/schedules/" + id + "/owner", body, raw);
  note("owner missing", await call("PATCH", "/schedules/999/owner", {sessionId: null}));
  note("owner array", await owner(undefined, "[]"));
  note("owner no key", await owner({}));
  note("owner number", await owner({sessionId: 5}));
  note("owner short id", await owner({sessionId: "x"}));
  note("owner unknown chat", await owner({sessionId: "00000000-0000-4000-8000-000000000000"}));
  note("owner other project", await owner({sessionId: stranger}));
  const owned = await changed("owner", () => owner({sessionId: chat}));
  assert.equal(owned[1].data.created_by_session_id, chat);
  note("owner set", owned);
  const ownedView = (await call("GET", "/schedules"))[1].data.find(x => x.id === id);
    assert.equal(ownedView.created_by_session_id, chat);
  // The reference names an owner only from `session_titles` (an explicit rename), so a chat that was
  // only created reads null on both servers; one with a stored title reads it.
  assert.equal(ownedView.owner_title, null);
  db.query("INSERT INTO session_titles(session_id,title) VALUES(?,?)").run(chat, "Renamed owner");
  note("owner view titled", (await call("GET", "/schedules"))[1].data.find(x => x.id === id).owner_title);
  assert.deepEqual((await call("GET", "/schedules?session=" + chat))[1].data.map(s => s.id), [id]);
  assert.deepEqual((await call("GET", "/schedules?session=" + stranger))[1].data.map(s => s.id), []);
  assert.deepEqual(await owner({sessionId: null}), [200, {ok: true, data: {id, created_by_session_id: null}}]);
  assert.equal((await call("POST", "/schedules", {...valid, name: "Created by chat", created_by_session_id: chat}))[1].data.created_by_session_id, chat);

  // Deleting.
  note("delete missing", (await call("DELETE", "/schedules/999"))[0]);
  note("delete", await changed("delete", () => call("DELETE", "/schedules/" + slow.id)));
  note("deleted get", (await call("GET", "/schedules/" + slow.id))[0]);
  assert.equal(db.query("SELECT count(*) n FROM schedule_runs WHERE schedule_id=?").get(slow.id).n, 0, "runs go with their schedule");

  const until = async (what, fn, ms = 30000) => {
    for (const end = Date.now() + ms; Date.now() < end; await sleep(150)) { const v = await fn(); if (v) return v; }
    throw Error(port + " never reached: " + what);
  };
  // Session schedules: the rules for one prompt into one existing chat, and how it is saved and edited.
  const ss = {kind: "session", target_session_id: chat, prompt: "remind me", cron_expr: "0 0 1 1 *", enabled: false};
  const sesPost = (extra, drop = []) => {
    const body = {...ss, ...extra};
    for (const key of drop) delete body[key];
    return call("POST", "/schedules", body);
  };
  const sesRefusals = [
    ["no target", {}, ["target_session_id"]], ["null target", {target_session_id: null}], ["short target", {target_session_id: "x"}], ["number target", {target_session_id: 5}],
    ["no prompt", {}, ["prompt"]], ["blank prompt", {prompt: " \n "}], ["number prompt", {prompt: 5}], ["huge prompt", {prompt: "p".repeat(100001)}],
    ["name number", {name: 5}], ["name long", {name: "n".repeat(101)}], ["recurring text", {recurring: "yes"}], ["recurring null", {recurring: null}],
    ["zone bad", {timezone: "Mars/Base"}], ["zone number", {timezone: 5}], ["no cron", {}, ["cron_expr"]], ["blank cron", {cron_expr: " "}], ["six fields", {cron_expr: "0 0 0 1 1 *"}],
    ["four fields", {cron_expr: "0 0 1 1"}], ["never fires", {cron_expr: "0 0 31 2 *"}], ["bad cron", {cron_expr: "61 0 1 1 *"}], ["every minute is fine", {cron_expr: "* * * * *"}, [], true],
    ["several", {target_session_id: "x", prompt: "", cron_expr: ""}], ["enabled text", {enabled: "yes"}],
    ["unknown chat", {target_session_id: "00000000-0000-4000-8000-000000000000"}], ["creator bad", {created_by_session_id: 5}],
  ];
  for (const [label, extra, drop = [], accepted = false] of sesRefusals) {
    const answer = await sesPost(extra, drop);
    note("session create " + label, answer);
    if (accepted) await call("DELETE", "/schedules/" + answer[1].data.id);
  }
  const asstMade = await call("POST", "/project/__assistant__/chat/sessions", {providerId: "claude", title: "No schedules", assistant: true});
  assert.equal(asstMade[0], 201, JSON.stringify(asstMade));
  const asstId = asstMade[1].data.id;
  note("session create assistant refused", await sesPost({target_session_id: asstId}));
  assert.equal((await call("DELETE", "/project/__assistant__/chat/sessions/" + asstId + "?providerId=claude"))[0], 200);
  const sesMade = await changed("session create", () => sesPost({prompt: "  First line of the reminder  \nsecond line", name: undefined, cron_expr: "  0   0 1   1 * ", timezone: "asia/saigon"}));
  note("session create ok", sesMade);
  const sesId = sesMade[1].data.id;
  note("session create name given", await sesPost({name: "  Two\nlines\tname  ", recurring: false}));
  note("session create long prompt name", await sesPost({prompt: "é".repeat(70) + " tail"}));
  note("session create no zone", await sesPost({timezone: null, enabled: undefined}));
  note("session create zone empty", await sesPost({timezone: ""}));
  note("session create creator", await sesPost({created_by_session_id: chat}));
  note("session read", await call("GET", "/schedules/" + sesId));
  note("session list by chat", (await call("GET", "/schedules?session=" + chat))[1].data.map(x => [x.kind, x.name, x.recurring, x.target_session_id === chat]));
  note("session state refused", (await call("GET", "/schedules/" + sesId + "/state"))[0]);
  note("session export refused", (await call("GET", "/schedules/" + sesId + "/export"))[0]);
  note("session owner refused", await call("PATCH", "/schedules/" + sesId + "/owner", {sessionId: chat}));
  const sesPatch = (body, raw) => call("PATCH", "/schedules/" + sesId, body, raw);
  for (const [label, body] of [
    ["kind", {kind: "prompt"}], ["same kind", {kind: "session"}], ["target", {target_session_id: stranger}], ["same target", {target_session_id: chat}],
    ["enabled text", {enabled: "yes"}], ["blank prompt", {prompt: ""}], ["bad cron", {cron_expr: "x"}], ["bad zone", {timezone: "Nope"}], ["recurring text", {recurring: 1}],
    ["several", {kind: "script", prompt: "", enabled: 5}], ["empty", {}], ["name only", {name: "Renamed"}], ["name blank", {name: "  "}],
    ["prompt", {prompt: "new prompt"}], ["cron", {cron_expr: "30 8 * * 1"}], ["zone", {timezone: "Europe/London"}], ["zone null", {timezone: null}], ["one shot", {recurring: false}],
    ["enable", {enabled: true}], ["disable", {enabled: false}], ["fields it ignores", {timeout_ms: 5, max_turns: 3, permission_mode: "plan", project_path: "/x"}],
  ]) note("session patch " + label, await sesPatch(body));
  note("session patch no body", await sesPatch(undefined, "[]"));
  // Paused: turning it on again clears the pause when the chat still takes it.
  db.query("UPDATE schedules SET paused_reason='the chat was busy', enabled=0 WHERE id=?").run(sesId);
  note("session paused view", await call("GET", "/schedules/" + sesId));
  note("session resume", await sesPatch({enabled: true}));
  const wasPaused = (await call("GET", "/schedules/" + sesId))[1].data;
  assert.equal(wasPaused.paused_reason, null);
  // The limit: twenty to a chat, counted on and off.
  const crowded = (await call("POST", "/project/sched/chat/sessions", {title: "Crowded"}))[1].data.id;
  for (let i = 0; i < 20; i++) assert.equal((await sesPost({target_session_id: crowded, prompt: "p" + i}))[0], 201);
  note("session limit", await sesPost({target_session_id: crowded, prompt: "one too many"}));
  note("session limit count", (await call("GET", "/schedules?session=" + crowded))[1].data.length);
  const limited = (await call("GET", "/schedules?session=" + crowded))[1].data;
  await call("DELETE", "/schedules/" + limited[0].id);
  note("session limit after delete", (await sesPost({target_session_id: crowded, prompt: "fits again"}))[0]);
  note("session delete", await changed("session delete", () => call("DELETE", "/schedules/" + sesId)));
  note("session deleted", (await call("GET", "/schedules/" + sesId))[0]);
  for (const s of (await call("GET", "/schedules"))[1].data.filter(x => x.kind === "session")) await call("DELETE", "/schedules/" + s.id);

  // Delivery: a session schedule's fire goes into its chat as a turn, once the chat is idle.
  // Notices go out at once, not after the default minute.
  await call("PUT", "/notifications/settings", {delay_seconds: 0});
  const carrier = (await call("POST", "/schedules", {...valid, name: "Carrier", enabled: false, prompt: "carry"}))[1].data;
  const carried = await call("POST", "/schedules/" + carrier.id + "/run-now");
  const carrierRun = await waitRun(carrier.id, carried[1].data.runId);
  const target = carrierRun.session_id;
  assert(target, port + " the carrier run named no chat");
  const iso = text => (text ?? "").replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<iso>");
  const delivered = async (id, ms = 60000) => until("a delivered run", async () => (await runsOf(id)).find(r => r.status !== "running"), ms);
  const sesShape = r => ({status: r.status, own: r.session_id === target, output: iso(r.output_truncated), error: r.error});
  const recurring = (await sesPost({target_session_id: target, prompt: "deliver me", name: "Recurring", enabled: true}))[1].data;
  note("deliver queue", await call("POST", "/schedules/" + recurring.id + "/run-now"));
  const deliveredFirst = await delivered(recurring.id);
  note("deliver run", sesShape(deliveredFirst));
  const deliveredView = await stable(recurring.id);
  note("deliver after", [deliveredView.pending_since, deliveredView.last_run_at !== null, deliveredView.enabled, deliveredView.paused_reason, deliveredView.held_after_stop, deliveredView.next_fire_at !== null]);
  note("deliver again", await call("POST", "/schedules/" + recurring.id + "/run-now"));
  await until("a second run", async () => (await runsOf(recurring.id)).filter(r => r.status !== "running").length === 2);
  note("deliver runs", (await runsOf(recurring.id)).map(sesShape));
  const once = (await sesPost({target_session_id: target, prompt: "just once", name: "Once", recurring: false, enabled: true}))[1].data;
  note("deliver one-shot queue", await call("POST", "/schedules/" + once.id + "/run-now"));
  await until("the one-shot gone", async () => (await call("GET", "/schedules/" + once.id))[0] === 404);
  note("deliver one-shot gone", (await call("GET", "/schedules/" + once.id))[0]);
  const paused = (await sesPost({target_session_id: target, prompt: "paused", name: "Paused one"}))[1].data;
  db.query("UPDATE schedules SET paused_reason='the chat was busy' WHERE id=?").run(paused.id);
  note("deliver paused run-now", await call("POST", "/schedules/" + paused.id + "/run-now"));
  // A chat whose conversation was never written is not one a schedule may create: it pauses.
  const hollow = (await sesPost({target_session_id: chat, prompt: "to nowhere", name: "Hollow", enabled: true}))[1].data;
  note("deliver hollow queue", await call("POST", "/schedules/" + hollow.id + "/run-now"));
  const hollowView = await until("hollow pauses", async () => { const v = await stable(hollow.id); return v.paused_reason && v; });
  note("deliver hollow paused", [hollowView.paused_reason, hollowView.pending_since, hollowView.enabled]);
  note("deliver hollow resume", await call("PATCH", "/schedules/" + hollow.id, {enabled: true}));
  note("deliver hollow runs", (await runsOf(hollow.id)).length);
  // What the user hears: a finished run, and a schedule that had to pause (sent at once, not after the default minute).
  const feedItems = async () => { const d = (await call("GET", "/notifications/feed?limit=200"))[1].data; return d.rows ?? []; };
  const heardNotice = async title => until("a notice titled " + title, async () => (await feedItems()).find(n => n.title === title));
  const seen = n => ({kind: n.kind, title: n.title, body: iso(n.body), project: n.project, schedule: n.scheduleId !== null && n.scheduleId !== undefined, chat: !!n.sessionId});
  note("notice run finished", seen(await heardNotice("Schedule: Carrier — done")));
  note("notice hollow paused", seen(await heardNotice("Schedule paused: Hollow")));
  for (const id of [carrier.id, recurring.id, paused.id, hollow.id]) await call("DELETE", "/schedules/" + id);
  // A chat's schedules go with it, and clients are told schedules changed.
  const doomed = (await call("POST", "/project/sched/chat/sessions", {title: "Doomed"}))[1].data.id;
  const doomedSchedule = (await sesPost({target_session_id: doomed, prompt: "orphan soon"}))[1].data;
  const doomedDeleted = await changed("session follows chat delete", () => call("DELETE", "/project/sched/chat/sessions/" + doomed));
  assert.equal(doomedDeleted[0], 200, JSON.stringify(doomedDeleted));
  note("session follows chat delete", (await call("GET", "/schedules/" + doomedSchedule.id))[0]);

  // Script schedules: the definition's rules, inputs and secrets, state, templates and the log.
  const body0 = "export default async function (ctx) {}\n";
  const sv = {name: "Script one", kind: "script", cron_expr: "0 0 1 1 *", script: body0, project_path: project, enabled: false};
  const decl = (extra = {}) => ({key: "a", label: "A", type: "text", ...extra});
  const scriptRefusals = [
    ["no script", {...sv, script: undefined}], ["blank script", {...sv, script: " \n"}], ["null script", {...sv, script: null}], ["number script", {...sv, script: 5}],
    ["huge script", {...sv, script: "x".repeat(1000001)}], ["prompt on script", {...sv, prompt: "p"}], ["empty prompt ok", {...sv, name: "Empty prompt", prompt: ""}, null, true],
    ["inputs object", {...sv, inputs: {}}], ["inputs null ok", {...sv, name: "Null inputs", inputs: null}, null, true],
    ["input string", {...sv, inputs: ["a"]}], ["input key digit", {...sv, inputs: [decl({key: "1a"})]}], ["input key long", {...sv, inputs: [decl({key: "k".repeat(65)})]}],
    ["input key missing", {...sv, inputs: [{label: "A", type: "text"}]}], ["input twice", {...sv, inputs: [decl(), decl()]}],
    ["input unknown field", {...sv, inputs: [decl({extra: 1})]}], ["input blank label", {...sv, inputs: [decl({label: " "})]}], ["input long label", {...sv, inputs: [decl({label: "L".repeat(101)})]}],
    ["input bad type", {...sv, inputs: [decl({type: "date"})]}], ["input required string", {...sv, inputs: [decl({required: "yes"})]}],
    ["input description long", {...sv, inputs: [decl({description: "d".repeat(501)})]}], ["secret default", {...sv, inputs: [decl({type: "secret", default: "x"})]}],
    ["number default text", {...sv, inputs: [decl({type: "number", default: "5"})]}], ["boolean default", {...sv, inputs: [decl({type: "boolean", default: 1})]}],
    ["text default null", {...sv, inputs: [decl({default: null})]}],
    ["fifty-one inputs", {...sv, inputs: Array.from({length: 51}, (_, i) => decl({key: "k" + i}))}],
    ["fifty inputs ok", {...sv, name: "Fifty", inputs: Array.from({length: 50}, (_, i) => decl({key: "k" + i}))}, null, true],
    ["always-on with cron", {...sv, mode: "always-on"}], ["always-on empty cron ok", {...sv, name: "Daemon", mode: "always-on", cron_expr: ""}, null, true],
    ["always-on timeout", {...sv, mode: "always-on", cron_expr: undefined, timeout_ms: 20000}], ["always-on null cron", {...sv, mode: "always-on", cron_expr: null}, null, true],
    ["tick no cron", {...sv, cron_expr: undefined}], ["six fields ok", {...sv, name: "Seconds", cron_expr: "0 0 0 1 1 *"}, null, true],
    ["every second", {...sv, cron_expr: "* * * * * *"}], ["every four seconds", {...sv, cron_expr: "*/4 * * * * *"}], ["every five seconds ok", {...sv, name: "Five", cron_expr: "*/5 * * * * *"}, null, true],
    ["seven fields", {...sv, cron_expr: "0 0 0 1 1 * 2030"}], ["four fields", {...sv, cron_expr: "* * * *"}],
    ["max turns", {...sv, max_turns: 3}], ["turns null ok", {...sv, name: "Null turns", max_turns: null}, null, true],
    ["timeout script ok", {...sv, name: "Timed", timeout_ms: 10000}, null, true], ["timeout script low", {...sv, timeout_ms: 9999}],
    ["permission bad", {...sv, permission_mode: "x"}], ["mode bad", {...sv, mode: "x"}],
    ["zone ok", {...sv, name: "Zoned", timezone: "Asia/Ho_Chi_Minh"}, null, true], ["zone lower", {...sv, name: "Zone lower", timezone: "europe/london"}, null, true],
    ["zone invalid", {...sv, timezone: "Mars/Base"}], ["zone number", {...sv, timezone: 5}], ["zone never fires", {...sv, timezone: "Europe/London", cron_expr: "0 0 30 2 *"}],
    ["zone on prompt", {...valid, timezone: "Europe/London"}],
    ["values unknown", {...sv, inputValues: {nope: 1}}], ["values secret input", {...sv, inputs: [decl({type: "secret"})], inputValues: {a: "x"}}],
    ["secrets plain input", {...sv, inputs: [decl()], secrets: {a: "x"}}], ["secret empty", {...sv, inputs: [decl({type: "secret"})], secrets: {a: ""}}],
    ["value wrong type", {...sv, inputs: [decl({type: "number"})], inputValues: {a: "x"}}], ["values array", {...sv, inputValues: []}], ["secrets string", {...sv, secrets: "x"}],
    ["required missing on", {...sv, enabled: true, inputs: [decl({required: true})]}], ["required secret missing on", {...sv, enabled: true, inputs: [decl({type: "secret", required: true})]}],
    ["required default on ok", {...sv, name: "Required default", enabled: true, inputs: [decl({required: true, default: "x"})]}, null, true],
    ["required missing off ok", {...sv, name: "Required off", inputs: [decl({required: true})]}, null, true],
    ["several", {kind: "script", name: "", cron_expr: "x", script: "", project_path: ""}],
  ];
  const scriptKept = [];
  for (const [label, body, raw, creates] of scriptRefusals) {
    const out = await call("POST", "/schedules", body ?? undefined, raw);
    note("script create " + label, [out[0], creates ? out[1].ok ? out[1].data : out[1] : out[1]]);
    if (creates && out[1].ok) scriptKept.push(out[1].data.id);
  }
  for (const kid of scriptKept) assert.equal((await call("DELETE", "/schedules/" + kid))[0], 200);

  const withInputs = [
    {key: "name", label: "Name", type: "text", required: true, default: "world", description: "who"},
    {key: "count", label: "Count", type: "number", default: 3}, {key: "loud", label: "Loud", type: "boolean"},
    {key: "token", label: "Token", type: "secret", required: true, description: "api token"},
  ];
  const [scriptCreated, scripted] = await changed("script create", () => call("POST", "/schedules", {...sv, name: "Script inputs", description: "s", inputs: withInputs, inputValues: {count: 7.0}, secrets: {token: "tok-123456"}}));
  assert.equal(scriptCreated, 201);
  const sid = scripted.data.id;
  assert.deepEqual(scripted.data.secretsSet, ["token"]);
  assert(!JSON.stringify(scripted).includes("tok-123456"), port + " leaked a secret");
  note("script created", scripted);
  note("script listed", (await call("GET", "/schedules"))[1].data.find(x => x.id === sid));
  const spatch = (body, raw) => call("PATCH", "/schedules/" + sid, body, raw);
  const sbefore = await stable(sid);
  const sno = await spatch({});
  assert.equal(sno[1].data.updated_at, sbefore.updated_at, port + " touched a schedule an empty patch left alone");
  const same = await spatch({inputs: withInputs, inputValues: {count: 7}, secrets: {token: "tok-123456"}});
  note("script patch same", same);
  note("script patch name only", await spatch({name: "Script renamed"}));
  for (const [label, body] of [
    ["kind", {kind: "prompt"}], ["prompt", {prompt: "p"}], ["no script", {script: ""}], ["script null", {script: null}], ["max turns", {max_turns: 2}],
    ["inputs bad", {inputs: [decl({key: "9"})]}], ["values unknown", {inputValues: {zzz: 1}}], ["secret via values", {inputValues: {token: "x"}}], ["values wrong type", {inputValues: {count: "x"}}],
    ["always-on cron", {mode: "always-on", cron_expr: "0 0 1 1 *"}], ["tick no cron", {mode: "tick", cron_expr: ""}], ["every second", {cron_expr: "* * * * * *"}],
  ]) note("script patch " + label, await spatch(body));
  note("script patch values", await spatch({inputValues: {name: "Ada", loud: true, count: null}}));
  note("script patch secret cleared on", await spatch({secrets: {token: null}, enabled: true}));
  note("script patch secret set", await spatch({secrets: {token: "other-secret-9"}}));
  note("script patch enable", await spatch({enabled: true}));
  note("script patch enable off", await spatch({enabled: false}));
  note("script patch inputs drop", await spatch({inputs: withInputs.slice(0, 2)}));
  note("script patch inputs restore", await spatch({inputs: withInputs, secrets: {token: "third-secret-3"}}));
  note("script patch cron six", await spatch({cron_expr: "0 30 4 * * *"}));
  note("script patch timeout", await spatch({timeout_ms: 60000}));
  note("script patch mode always-on", await spatch({mode: "always-on"}));
  const daemon = await stable(sid);
  assert.equal(daemon.next_fire_at, null);
  note("script always-on view", daemon);
  note("script patch name on always-on", await spatch({name: "Daemon renamed"}));
  note("script patch back to tick", await spatch({mode: "tick", cron_expr: "0 0 1 1 *"}));

  // State: JSON text kept in the order the script wrote it, secrets masked.
  const state = (method, body, raw) => call(method, "/schedules/" + sid + "/state", body, raw);
  note("state initial", await state("GET"));
  note("state put array body ok", (await state("PUT", undefined, "[]"))[0]);
  note("state put no key", await state("PUT", {}));
  note("state put bad json", (await state("PUT", undefined, "{"))[0]);
  note("state put string body", (await state("PUT", undefined, "\"x\""))[0]);
  note("state put missing", await call("PUT", "/schedules/999/state", {state: null}));
  note("state get missing", (await call("GET", "/schedules/999/state"))[0]);
  note("state on prompt", await call("GET", "/schedules/" + id + "/state"));
  note("state put on prompt", await call("PUT", "/schedules/" + id + "/state", {state: {}}));
  await spatch({enabled: true});
  note("state put enabled", await state("PUT", {state: {a: 1}}));
  await spatch({enabled: false});
  note("state put object", await state("PUT", {state: {z: [1, {b: 2.0, a: "é"}], a: {}, e: [], n: null, big: 12345678901234567890}}));
  note("state get object", await state("GET"));
  note("state put secret value", await state("PUT", {state: {seen: "third-secret-3", url: "x?t=third-secret-3"}}));
  note("state with masked", await state("PUT", {state: {seen: "••••"}}));
  note("state put huge", (await state("PUT", {state: {text: "x".repeat(2 * 1024 * 1024)}}))[0]);
  note("state put scalar", await state("PUT", {state: 5}));
  note("state put null", await state("PUT", {state: null}));
  note("state after null", await state("GET"));
  note("state put on prompt before", (await call("GET", "/schedules/" + id))[1].data.kind);

  // The log ring is empty until something prints; `after` is read as Number(x) || 0.
  for (const query of ["", "?after=5", "?after=abc", "?after=-1"]) note("logs" + query, await call("GET", "/schedules/" + sid + "/logs" + query));
  note("logs prompt", await call("GET", "/schedules/" + id + "/logs"));
  note("logs missing", (await call("GET", "/schedules/999/logs"))[0]);

  // Templates: export of each kind, and what import refuses and creates.
  note("export prompt", await call("GET", "/schedules/" + id + "/export"));
  const tpl = (await call("GET", "/schedules/" + sid + "/export"));
  note("export script", tpl);
  note("export missing", (await call("GET", "/schedules/999/export"))[0]);
  await spatch({inputs: [{key: "dir", label: "Dir", type: "text", default: "d"}, {key: "tok", label: "Tok", type: "secret"}], inputValues: {dir: "/home/someone/x"}, script: "// " + project + "/data\nexport default async function (ctx) {}\n"});
  note("export path warnings", await call("GET", "/schedules/" + sid + "/export"));
  await spatch({inputValues: {dir: "relative"}});
  const exported = (await call("GET", "/schedules/" + sid + "/export"))[1].data;
  note("export kept value", exported.template.inputs);
  const imp = (body, raw) => call("POST", "/schedules/import", body, raw);
  const template = exported.template;
  note("import bad json", (await imp(undefined, "{"))[0]);
  note("import null body", (await imp(undefined, "null"))[0]);
  note("import array body", await imp(undefined, "[]"));
  note("import no trust", await imp({template, projectName: "sched"}));
  note("import trust string", await imp({trust: "true", template, projectName: "sched"}));
  note("import no template", await imp({trust: true, projectName: "sched"}));
  note("import template text", await imp({trust: true, template: "nope", projectName: "sched"}));
  note("import template not template", await imp({trust: true, template: {a: 1}, projectName: "sched"}));
  note("import newer format", await imp({trust: true, template: {ppmScheduleTemplate: 2}, projectName: "sched"}));
  note("import unknown format", await imp({trust: true, template: {ppmScheduleTemplate: "x"}, projectName: "sched"}));
  note("import unknown field", await imp({trust: true, template: {...template, extra: 1}, projectName: "sched"}));
  note("import several problems", await imp({trust: true, template: {ppmScheduleTemplate: 1, name: "", kind: "x"}, projectName: "sched"}));
  note("import no project", await imp({trust: true, template}));
  note("import unknown project", await imp({trust: true, template, projectName: "nope"}));
  note("import secret default", await imp({trust: true, template: {...template, inputs: [{key: "t", label: "T", type: "secret", default: "x"}]}, projectName: "sched"}));
  const imported = await changed("import", () => imp({trust: true, template: JSON.stringify(template), projectName: "sched"}));
  note("import ok", imported);
  assert.equal(imported[1].data.enabled, 0, port + " imported a schedule turned on");
  const byPath = await imp({trust: true, template: {...template, name: "By path"}, projectName: project});
  note("import by path", byPath);
  note("import with values", await imp({trust: true, template: {...template, name: "With values"}, projectName: "sched", inputValues: {dir: "mine"}, secrets: {tok: "imported-secret"}}));
  note("import wrong values", await imp({trust: true, template: {...template, name: "Wrong values"}, projectName: "sched", inputValues: {tok: "x"}}));
  const promptExport = (await call("GET", "/schedules/" + id + "/export"))[1].data.template;
  note("import prompt", await imp({trust: true, template: promptExport, projectName: "sched"}));
  note("import always-on", await imp({trust: true, template: {ppmScheduleTemplate: 1, name: "Always", kind: "script", mode: "always-on", script: body0}, projectName: "sched"}));
  note("import prompt always-on", await imp({trust: true, template: {ppmScheduleTemplate: 1, name: "Bad", kind: "prompt", mode: "always-on", prompt: "x"}, projectName: "sched"}));
  note("import null cron", await imp({trust: true, template: {ppmScheduleTemplate: 1, name: "Null cron", kind: "prompt", mode: "tick", cron: null, prompt: "x"}, projectName: "sched"}));
  note("import six fields", await imp({trust: true, template: {ppmScheduleTemplate: 1, name: "Six", kind: "script", mode: "tick", cron: "*/10 * * * * *", script: body0, timeoutMs: 15000, permissionMode: "plan"}, projectName: "sched"}));
  note("export file names", await Promise.all(["Báo cáo Đêm!", "!!!", "a".repeat(70), "Ünï cødé  spaced"].map(async name => {
    const made = (await call("POST", "/schedules", {...sv, name, script: body0}))[1].data;
    const file = (await call("GET", "/schedules/" + made.id + "/export"))[1].data.fileName;
    await call("DELETE", "/schedules/" + made.id);
    return file;
  })));

  // Script schedules that run: a tick's log, state, secrets, failure and timeout; ctx.ai.ask and ctx.notify;
  // an always-on process's life, restart and backoff.
  const firstLine = e => (e ?? "").split("\n")[0];
  const shape = r => ({status: r.status, output: r.output_truncated, error: firstLine(r.error)});
  const mkScript = async (name, script, extra = {}) => {
    const made = await call("POST", "/schedules", {...sv, name, script, ...extra});
    assert.equal(made[0], 201, JSON.stringify(made));
    return made[1].data;
  };
  const tickRun = async (id, before) => {
    const started = await call("POST", "/schedules/" + id + "/run-now");
    assert.equal(started[0], 200, JSON.stringify(started));
    const run = await until("a run row", async () => (await runsOf(id)).filter(r => r.status !== "running")[before]);
    return [started[1].data, run];
  };
  const secretsInputs = [{key: "tok", label: "Token", type: "secret"}, {key: "dir", label: "Dir", type: "text", default: "dflt"}];
  const logging = await mkScript("Logging tick", [
    "export default async function (ctx) {",
    "  console.log('hello ' + ctx.schedule.name + ' ' + ctx.project.name + ' ' + JSON.stringify(ctx.inputs));",
    "  console.log('the token is ' + ctx.inputs.tok);",
    "  await ctx.sleep(300);",
    "  console.error('to stderr');",
    "  ctx.state.count = (ctx.state.count ?? 0) + 1;",
    "  ctx.state.z = 1; ctx.state.a = {b: 2};",
    "}",
  ].join("\n"), {inputs: secretsInputs, secrets: {tok: "s3cr3t-value"}});
  const [started1, run1] = await tickRun(logging.id, 0);
  note("tick answer", started1);
  note("tick run", shape(run1));
  const [, run2] = await tickRun(logging.id, 0);
  note("tick state", await call("GET", "/schedules/" + logging.id + "/state"));
  note("tick second run", shape(run2));
  const ringed = (await call("GET", "/schedules/" + logging.id + "/logs"))[1].data;
  note("tick ring", ringed.lines.map(l => l.text ?? l));
  const quiet = await mkScript("Quiet tick", "export default async function (ctx) { ctx.state.n = 1; }\n");
  note("quiet answer", (await call("POST", "/schedules/" + quiet.id + "/run-now"))[1]);
  await until("quiet state saved", async () => (await call("GET", "/schedules/" + quiet.id + "/state"))[1].data.state?.replace(/\s/g, "") === '{"n":1}');
  note("quiet runs", (await runsOf(quiet.id)).length);

  const busy = await mkScript("Busy tick", "export default async function (ctx) { ctx.log('going'); await ctx.sleep(4000); ctx.log('gone'); }\n");
  note("busy first", await call("POST", "/schedules/" + busy.id + "/run-now"));
  await until("running status", async () => (await stable(busy.id)).status.state === "running");
  note("busy status", (await stable(busy.id)).status);
  note("busy second", await call("POST", "/schedules/" + busy.id + "/run-now"));
  note("busy state refused", (await call("PUT", "/schedules/" + busy.id + "/state", {state: {}}))[0]);
  const busyRun = await until("busy run row", async () => (await runsOf(busy.id)).find(r => r.status !== "running"));
  note("busy run", shape(busyRun));
  note("busy status after", (await stable(busy.id)).status);

  const failing = await mkScript("Failing tick", [
    "export default async function (ctx) {",
    "  ctx.state.before = 1;",
    "  console.log('about to fail');",
    "  throw new Error('boom ' + ctx.inputs.tok);",
    "}",
  ].join("\n"), {inputs: secretsInputs, secrets: {tok: "s3cr3t-value"}});
  const [, failedTick] = await tickRun(failing.id, 0);
  note("failing run", shape(failedTick));
  note("failing state kept", (await call("GET", "/schedules/" + failing.id + "/state"))[1]);
  assert(!JSON.stringify(failedTick).includes("s3cr3t-value"), port + " leaked a secret into a run");
  await call("PATCH", "/schedules/" + failing.id, {script: "export default async function (ctx) { }\n"});
  await call("POST", "/schedules/" + failing.id + "/run-now");
  const recovered = await until("the recovery row", async () => (await runsOf(failing.id)).find(r => r.status === "done"));
  note("recovered run", shape(recovered));
  note("recovered list", (await runsOf(failing.id)).map(r => r.status));

  const slowTick = await mkScript("Timed out tick", "export default async function (ctx) { ctx.log('waiting'); await ctx.sleep(60000); }\n", {timeout_ms: 10000});
  const [, timedOut] = await tickRun(slowTick.id, 0);
  note("timeout run", shape(timedOut));

  const asking = await mkScript("Asking tick", [
    "export default async function (ctx) {",
    "  const answer = await ctx.ai.ask('hello there');",
    "  console.log(JSON.stringify([answer.ok, answer.text]));",
    "  for (const [label, run] of [",
    "    ['no prompt', () => ctx.ai.ask('')],",
    "    ['bad option', () => ctx.ai.ask('x', {nope: 1})],",
    "    ['bad effort', () => ctx.ai.ask('x', {effort: 'max'})],",
    "    ['bad timeout', () => ctx.ai.ask('x', {timeoutMs: 5})],",
    "    ['no title', () => ctx.notify({body: 'b'})],",
    "    ['no body', () => ctx.notify({title: 't'})],",
    "    ['bad session', () => ctx.notify({title: 't', body: 'b', sessionId: 'x y'})],",
    "    ['chat no key', () => ctx.ai.chat('', 'p')],",
    "  ]) console.log(label + ': ' + await run().then(() => 'accepted', e => e.message));",
    "  await ctx.notify({title: 'Done', body: 'all good'});",
    "}",
  ].join("\n"));
  const [, asked] = await tickRun(asking.id, 0);
  note("ask run", shape(asked));
  // ctx.ai.chat: one chat per key, named once, reused; a turn started without waiting is handed out by finished().
  const chatting = await mkScript("Chatting tick", [
    "export default async function (ctx) {",
    "  const brief = r => JSON.stringify([r.ok, r.text, r.sessionId !== null, r.started, r.busy, r.timedOut, r.error]);",
    "  const first = await ctx.ai.chat('review', 'first question', {title: 'Review chat'});",
    "  console.log('first ' + brief(first));",
    "  const again = await ctx.ai.chat('review', 'second question');",
    "  console.log('again ' + brief(again) + ' same ' + (again.sessionId === first.sessionId));",
    "  const retitled = await ctx.ai.chat('review', 'third question', {title: 'Renamed review'});",
    "  console.log('retitled ' + brief(retitled) + ' same ' + (retitled.sessionId === first.sessionId));",
    "  const background = await ctx.ai.chat('later', 'in the background', {wait: false, title: 'Background chat'});",
    "  console.log('background ' + brief(background));",
    "  let done = [];",
    "  for (let i = 0; i < 40 && done.length === 0; i++) { await ctx.sleep(250); done = await ctx.ai.finished(); }",
    "  console.log('finished ' + JSON.stringify(done.map(d => [d.key, d.ok, d.text, d.sessionId === background.sessionId, typeof d.startedAt, typeof d.finishedAt])));",
    "  console.log('finished again ' + JSON.stringify(await ctx.ai.finished()));",
    "  for (const [label, run] of [",
    "    ['no project', () => ctx.ai.chat('k', 'p', {projectPath: '/nowhere/at/all'})],",
    "    ['bad option', () => ctx.ai.chat('k', 'p', {nope: 1})],",
    "    ['bad wait', () => ctx.ai.chat('k', 'p', {wait: 'x'})],",
    "    ['bad session', () => ctx.ai.chat('k', 'p', {sessionId: 'x y'})],",
    "    ['no prompt', () => ctx.ai.chat('k', '')],",
    "  ]) console.log(label + ': ' + await run().then(() => 'accepted', e => e.message));",
    "}",
  ].join("\n"), {timeout_ms: 120000});
  const [, chatted] = await tickRun(chatting.id, 0);
  assert.equal(chatted.status, "done", chatted.error);
  assert(/first \[true,"Reply to: first question"/.test(chatted.output_truncated), "output was: " + chatted.output_truncated);
  note("chat run", shape(chatted));
  const keyed = db.query("SELECT key, title FROM schedule_chats WHERE schedule_id=? ORDER BY key").all(chatting.id).map(r => [r.key, r.title]);
  note("chat bound", keyed);
  note("chats listed", ((await call("GET", "/project/sched/chat/sessions?limit=100"))[1].data.sessions ?? (await call("GET", "/project/sched/chat/sessions?limit=100"))[1].data).map(c => c.title).filter(t => /review|Background|^later$|^review$/i.test(t)).sort());

  // An always-on process: starts when turned on, one run row for its life, restarts on request.
  const live = await mkScript("Always on", [
    "export default async function (ctx) {",
    "  console.log('started');",
    "  ctx.state.boots = (ctx.state.boots ?? 0) + 1;",
    "  await ctx.save();",
    "  await ctx.sleep(600000);",
    "}",
  ].join("\n"), {mode: "always-on", cron_expr: undefined, enabled: true});
  const alive = await until("always-on running", async () => { const s = (await stable(live.id)).status; return s.state === "running" && s; });
  note("always-on status", alive);
  await until("always-on log", async () => (await call("GET", "/schedules/" + live.id + "/logs"))[1].data.lines.length > 0);
  note("always-on state", (await call("GET", "/schedules/" + live.id + "/state"))[1]);
  note("always-on run", (await runsOf(live.id)).map(r => r.status));
  note("always-on state refused", (await call("PUT", "/schedules/" + live.id + "/state", {state: {}}))[0]);
  const pidBefore = (await stable(live.id)).status.pid;
  note("always-on restart", await call("POST", "/schedules/" + live.id + "/run-now"));
  await until("a new process", async () => { const s = (await stable(live.id)).status; return s.state === "running" && s.pid !== pidBefore; });
  note("always-on runs after restart", (await runsOf(live.id)).map(r => r.status).sort());
  note("always-on off", (await call("PATCH", "/schedules/" + live.id, {enabled: false}))[0]);
  await until("always-on stopped", async () => (await stable(live.id)).status.state === "stopped");
  note("always-on stopped", (await stable(live.id)).status);
  note("always-on stopped runs", (await runsOf(live.id)).map(r => r.status).sort());
  note("always-on restart off", await call("POST", "/schedules/" + live.id + "/run-now"));
  await call("PATCH", "/schedules/" + live.id, {enabled: true});
  await until("running again", async () => (await stable(live.id)).status.state === "running");
  note("always-on delete", (await call("DELETE", "/schedules/" + live.id))[0]);
  note("always-on deleted", (await call("GET", "/schedules/" + live.id))[0]);

  const crashing = await mkScript("Crashing", "export default async function (ctx) { console.log('up'); throw new Error('crash ' + 1); }\n", {mode: "always-on", cron_expr: undefined, enabled: true});
  const down = await until("restarting", async () => { const s = (await stable(crashing.id)).status; return s.state === "restarting" && s; }, 30000);
  note("crash status", {...down, lastError: firstLine(down.lastError)});
  note("crash run", (await runsOf(crashing.id)).map(shape));
  await call("PATCH", "/schedules/" + crashing.id, {enabled: false});
  await until("crash stopped", async () => (await stable(crashing.id)).status.state === "stopped");
  await call("DELETE", "/schedules/" + crashing.id);
  for (const made of [logging, quiet, busy, failing, slowTick, asking]) await call("DELETE", "/schedules/" + made.id);

  // Deleting a script schedule removes its row; the log goes with it.
  note("script delete", await changed("script delete", () => call("DELETE", "/schedules/" + sid)));
  note("script deleted state", (await call("GET", "/schedules/" + sid + "/state"))[0]);
  note("script deleted logs", (await call("GET", "/schedules/" + sid + "/logs"))[0]);
  assert.equal(db.query("SELECT count(*) n FROM schedule_runtime WHERE schedule_id=?").get(sid).n, 0);

  // Task reminders: a session schedule a task owns, made from the task page or linked by the AI.
  await call("PUT", "/tasks/projects/sched/settings", {enabled: true});
  const mkTask = async title => (await call("POST", "/tasks", {project: "sched", title}))[1].data.task;
  const [tWork, tShut, tIdle] = [await mkTask("Review PR"), await mkTask("Already shut"), await mkTask("Nobody on it")];
  db.query("UPDATE tasks SET working_session_id=? WHERE id=?").run(chat, tWork.id);
  const shut = await call("POST", "/tasks/" + tShut.id + "/close", {revision: 1});
  assert.equal(shut[0], 200, JSON.stringify(shut));
  const clock = (days, zone, time = "09:30") => {
    const p = Object.fromEntries(new Intl.DateTimeFormat("en-CA", {timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit", hourCycle: "h23"}).formatToParts(new Date(Date.now() + days * 86400e3)).map(x => [x.type, x.value]));
    return p.year + "-" + p.month + "-" + p.day + "T" + time;
  };
  const remind = (task, body, raw) => call("POST", "/tasks/" + task + "/reminders", body, raw);
  const at = clock(2, "Asia/Tokyo");
  for (const [what, id, body, raw] of [
    ["unknown task", "no-such-task", {at, timezone: "Asia/Tokyo"}], ["body array", tWork.id, undefined, "[]"], ["body text", tWork.id, undefined, "nope"], ["closed task", tShut.id, {at, timezone: "Asia/Tokyo"}],
    ["no chat to remind", tIdle.id, {at, timezone: "Asia/Tokyo"}], ["no zone", tWork.id, {at}], ["bad zone", tWork.id, {at, timezone: "Mars/Base"}], ["zone number", tWork.id, {at, timezone: 5}],
    ["no moment", tWork.id, {timezone: "Asia/Tokyo"}], ["bad moment", tWork.id, {at: "2026-02-30T10:00", timezone: "Asia/Tokyo"}], ["moment with seconds", tWork.id, {at: at + ":00", timezone: "Asia/Tokyo"}],
    ["passed", tWork.id, {at: clock(-1, "Asia/Tokyo"), timezone: "Asia/Tokyo"}], ["too far", tWork.id, {at: clock(400, "Asia/Tokyo"), timezone: "Asia/Tokyo"}],
    ["note long", tWork.id, {at, timezone: "Asia/Tokyo", note: "x".repeat(501)}], ["note number", tWork.id, {at, timezone: "Asia/Tokyo", note: 5}], ["everything wrong", tWork.id, {at: "x", timezone: "", note: 5}],
  ]) note("reminder refused " + what, await remind(id, body, raw));
  const reminded = await changed("reminder", () => remind(tWork.id, {at, timezone: "Asia/Tokyo", note: "  bring the diff  "}));
  assert.equal(reminded[0], 201, JSON.stringify(reminded));
  note("reminder made", reminded);
  const plainReminder = (await remind(tWork.id, {at: clock(3, "Europe/London", "18:00"), timezone: "europe/london"}))[1];
  note("reminder plain", plainReminder);
  note("reminders of the task", (await call("GET", "/schedules?task=" + tWork.id))[1].data.map(x => [x.name, x.task, x.target_title, x.recurring]));
  note("reminders bad task filter", await call("GET", "/schedules?task=nope"));
  // The AI links a schedule to a task with `task`: an open task of the chat's own project.
  const linkBody = extra => ({kind: "session", target_session_id: chat, prompt: "linked", cron_expr: "0 0 1 1 *", enabled: false, ...extra});
  for (const [what, extra] of [["number", {task: "sched/1"}], ["hash", {task: "#1"}], ["bare", {task: "1"}], ["id", {task: tWork.id}], ["task_id wins", {task_id: tWork.id, task: "#99"}], ["case", {task: "SCHED/1"}],
    ["other name", {task: "other/1"}], ["no such number", {task: "sched/99"}], ["closed", {task: "sched/2"}], ["blank", {task: "  "}], ["number type", {task: 5}], ["junk", {task: "x y"}]]) {
    const r = await call("POST", "/schedules", linkBody(extra));
    note("link " + what, [r[0], r[1].data && r[1].data.task, r[1].error]);
  }
  // A reminder goes with its task.
  const reminders = (await call("GET", "/schedules?task=" + tWork.id))[1].data.length;
  const closed = await changed("task close", () => call("POST", "/tasks/" + tWork.id + "/close", {revision: 1}));
  assert.equal(reminders, 8);
  note("task closed", [closed[0], reminders]);
  const afterClose = (await call("GET", "/schedules?task=" + tWork.id))[1].data.length;
  assert.equal(afterClose, 0);
  note("reminders after close", afterClose);
  for (const x of (await call("GET", "/schedules"))[1].data.filter(x => x.name.startsWith("Remind:") || x.prompt === "linked")) await call("DELETE", "/schedules/" + x.id);

  // Owner backfill: a chat's AI made these before schedules knew their owner; the session trace says which.
  const uuid = n => "00000000-0000-4000-8000-00000000000" + n;
  const trace = new Database(home + "/session-trace.db");
  trace.exec("PRAGMA busy_timeout = 10000");
  trace.exec(`CREATE TABLE IF NOT EXISTS session_events (trace_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT, ts INTEGER NOT NULL, source TEXT NOT NULL, origin TEXT NOT NULL, provider_id TEXT, ref_id TEXT, type TEXT NOT NULL, payload_json TEXT NOT NULL, PRIMARY KEY (trace_id, seq))`);
  let seq = 0;
  const emit = (traceId, type, payload, ts = Date.now()) => trace.query("INSERT INTO session_events(trace_id,seq,ts,source,origin,type,payload_json) VALUES(?,?,?,?,?,?,?)").run(traceId, ++seq, ts, "t", "t", type, JSON.stringify(payload));
  const traced = (traceId, tool, id, output, ts) => {
    const toolUseId = "use-" + seq;
    emit(traceId, "tool_use", {tool, toolUseId}, ts);
    emit(traceId, "tool_result", {toolUseId, output}, ts);
  };
  const plain = async (name, extra = {}) => (await call("POST", "/schedules", {...valid, name, enabled: false, ...extra}))[1].data;
  const [bfA, bfB, bfC, bfD, bfE, bfF, bfG] = [await plain("Traced A"), await plain("Traced B"), await plain("Traced C"), await plain("Traced D"), await plain("Traced E"),
    await plain("Traced F", {created_by_session_id: chat}), await plain("Traced G")];
  const said = (id, name) => JSON.stringify({created: true, schedule: {id, name}});
  traced(uuid(1), "mcp__ppm-sessions__session_schedule_propose_script", bfA.id, JSON.stringify([{type: "text", text: said(bfA.id, "Traced A")}]));
  traced(uuid(2), "schedule_save", bfB.id, said(bfB.id, "Traced B"));
  traced(uuid(3), "ppm_sessions.schedule_propose_script", bfC.id, said(bfC.id, "Another name"));
  traced(uuid(4), "schedule_save", bfD.id, said(bfD.id, "Traced D"));
  traced(uuid(5), "schedule_save", bfE.id, said(bfE.id, "Traced E"));
  traced(uuid(6), "schedule_save", bfF.id, said(bfF.id, "Traced F"));
  traced(uuid(7), "schedule_list", bfG.id, said(bfG.id, "Traced G"));
  traced(uuid(7), "schedule_save", bfG.id, JSON.stringify({created: false, schedule: {id: bfG.id, name: "Traced G"}}));
  traced(uuid(7), "schedule_save", 999999, said(999999, "Nobody"));
  // E reports to another chat of its own project: that chat owns it, the AI that proposed it does not.
  db.query("UPDATE schedules SET created_at=datetime('now','-3 hours') WHERE id=?").run(bfD.id);
  db.query("UPDATE schedules SET inputs_json=?, input_values_json=? WHERE id=?").run(JSON.stringify([{key: "chat", label: "Chat", type: "text", default: chat}]), JSON.stringify({}), bfE.id);
  db.query("INSERT INTO session_titles(session_id,title) VALUES(?,?) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title").run(uuid(1), "The proposer");
  note("backfill dry run", await call("GET", "/schedules/owners"));
  const ownerOf = id => db.query("SELECT created_by_session_id o FROM schedules WHERE id=?").get(id).o;
  note("backfill dry run wrote nothing", [bfA, bfB, bfE].map(x => ownerOf(x.id)));
  note("backfill link", await changed("backfill", () => call("POST", "/schedules/owners")));
  note("backfill linked", [bfA, bfB, bfC, bfD, bfE, bfF, bfG].map(x => ownerOf(x.id)));
  assert.deepEqual([bfA, bfB, bfC, bfD, bfE, bfF, bfG].map(x => ownerOf(x.id)), [uuid(1), uuid(2), null, null, chat, chat, null]);
  note("backfill again", await call("POST", "/schedules/owners"));
  for (const x of [bfA, bfB, bfC, bfD, bfE, bfF, bfG]) await call("DELETE", "/schedules/" + x.id);

  // The seeds the restart phase reads, and a cron that fires on the real minute.
  const keep = (await call("POST", "/schedules", {...valid, name: "Disabled stays off", enabled: false}))[1].data;
  assert.equal(keep.enabled, 0);
  const seeded = (await call("POST", "/schedules", {...valid, name: "Seeded future"}))[1].data;
  for (const [age, status] of [["-3 hours", "running"], ["-10 minutes", "running"], ["-31 days", "done"]]) {
    db.query("INSERT INTO schedule_runs(schedule_id,status,started_at) VALUES(?,?,datetime('now',?))").run(seeded.id, status, age);
  }
  // Session schedules that came due while the server was off: delivered once on start, here into a chat with no conversation.
  const emptyChat = (await call("POST", "/project/sched/chat/sessions", {title: "Quiet chat"}))[1].data.id;
  for (const [name, recurring] of [["Overdue one-shot", false], ["Overdue recurring", true]]) {
    const overdue = (await sesPost({target_session_id: emptyChat, name, prompt: "while you were away", recurring, enabled: true}))[1].data;
    db.query("UPDATE schedules SET next_fire_at=? WHERE id=?").run(new Date(Date.now() - 3600e3).toISOString(), overdue.id);
  }
  const timed = (await call("POST", "/schedules", {...valid, name: "Timed tick", cron_expr: "* * * * *", prompt: "tick prompt", enabled: false}))[1].data;
  assert.equal((await call("PATCH", "/schedules/" + timed.id, {enabled: true}))[0], 200);
  let tick = null;
  for (const end = Date.now() + 120000; Date.now() < end && !tick; await sleep(500)) {
    tick = (await runsOf(timed.id)).find(r => r.status !== "running");
  }
  assert(tick, port + " did not run the minute schedule");
  assert.equal(tick.status, "done", JSON.stringify(tick));
  assert.equal(tick.output_truncated, "Reply to: tick prompt");
  const ticked = await stable(timed.id);
  assert(Date.parse(ticked.next_fire_at) > Date.now(), "the next fire moves past the one that ran");
  assert(ticked.last_run_at);
  note("timed tick", [tick.status, tick.output_truncated, ticked.next_fires.length]);
  await call("PATCH", "/schedules/" + timed.id, {enabled: false});
  await call("PATCH", "/schedules/" + timed.id, {enabled: true});
  await call("PATCH", "/schedules/" + timed.id, {cron_expr: "0 0 1 1 *"});

  // A six-field script schedule fires on the real second clock and delivers its notification.
  const secScript = (await call("POST", "/schedules", {
    ...sv,
    name: "Timed seconds script",
    cron_expr: "*/5 * * * * *",
    script: "export default async function (ctx) { ctx.log('sec-tick'); await ctx.notify({ title: 'Timed seconds tick', body: 'fired on clock' }); }\n",
    enabled: true,
  }))[1].data;
  let secTick = null;
  for (const end = Date.now() + 20000; Date.now() < end && !secTick; await sleep(200)) {
    secTick = (await runsOf(secScript.id)).find(r => r.status !== "running");
  }
  assert(secTick, port + " did not run the 6-field script schedule");
  assert.equal(secTick.status, "done", JSON.stringify(secTick));
  const secView = await stable(secScript.id);
  assert(secView.last_run_at, port + " 6-field script last_run_at missing");
  assert(Date.parse(secView.next_fire_at) > Date.now() - 1000, port + " 6-field script next_fire_at missing");
  const secNotice = await heardNotice("Timed seconds tick");
  note("timed seconds script", [secTick.status, seen(secNotice)]);
  assert.equal((await call("DELETE", "/schedules/" + secScript.id))[0], 200);
  ws.close();
  db.close();
  return record;
}

if (process.env.RESTARTED) {
  const records = await Promise.all(SERVERS.map(s => drive(...s)));
  assert.deepEqual(records[1], records[0], "restart state differs between servers");
  console.log("PASS schedules survived a restart: runs orphaned, next fires recomputed");
} else {
  const [reference, rust] = await Promise.all(SERVERS.map(s => drive(...s)));
  for (let i = 0; i < Math.min(reference.length, rust.length); i++) assert.deepEqual(rust[i], reference[i], "step differs: " + reference[i][0]);
  assert.equal(rust.length, reference.length, "extra steps: " + JSON.stringify((reference.length > rust.length ? reference : rust).slice(Math.min(reference.length, rust.length)).map(s => s[0])));
  console.log("PASS prompt schedules match the reference in", reference.length, "recorded steps");
}
