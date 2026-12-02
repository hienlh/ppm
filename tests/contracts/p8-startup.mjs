// Paired fixture: what the Assistant's startup leaves behind. run-p1.sh runs this suite three times against the same
// two servers: boot 1 (first start), boot 2 after a SIGTERM restart with a start reason in the environment, boot 3
// after a SIGKILL restart with none. The pinned TypeScript server and ppm-rs must leave the same run log, restart
// news, watch row and digest state behind (times, pids and versions masked), because those rows are what the
// Assistant's wake turns, the digest and every later restart read.
import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { HOMES, call, check, finish } from "/contracts/basic-lib.mjs";

const stage = process.env.RESTARTED ?? "0";
const open = (side) => new Database(HOMES[side] + "/" + (side === "ts" ? "ppm.db" : "ppm-rs.db"));
const table = { ts: "config", rs: "settings" };

const row = (side, key) => {
  const db = open(side);
  try {
    const r = db.query("SELECT value FROM " + table[side] + " WHERE key=?").get(key);
    return r ? JSON.parse(r.value) : null;
  } finally { db.close(); }
};
const MASKED = new Set(["at", "pid", "startedAt", "stoppedAt", "lastAt", "restartAt", "deadline", "createdAt", "firedAt"]);
const VERSIONS = new Set(["version", "toVersion", "fromVersion"]);
const mask = (v, key = "") => {
  if (Array.isArray(v)) return v.map((x) => mask(x, key));
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, mask(x, k)]));
  if (typeof v === "number" && MASKED.has(key)) return "<n>";
  if (typeof v === "string" && VERSIONS.has(key) && key !== "version") return "<v>";
  return v;
};
// The top-level `version: 1` of the run log is a format number, every other version is a release.
const view = (v) => mask(v);
const both = (key) => ({ ts: view(row("ts", key)), rs: view(row("rs", key)) });
// Key order inside a stored row is nobody's business: both are read back as objects.
const canon = (v) => Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v;
const same = (label, pair) => check(label, JSON.stringify(canon(pair.ts)) === JSON.stringify(canon(pair.rs)), pair);

const settle = (ms) => new Promise((r) => setTimeout(r, ms));

if (stage === "0") {
  // Boot 1: the first run this database ever recorded has no previous run to report on.
  const log = both("server_run_log");
  same("boot 1: the run log holds one run, the same on both", log);
  check("boot 1: that run is the only one", log.rs.runs.length === 1 && log.ts.runs.length === 1, log);
  check("boot 1: no restart news on either side", row("ts", "assistant_restart_news") === null && row("rs", "assistant_restart_news") === null, [row("ts", "assistant_restart_news"), row("rs", "assistant_restart_news")]);

  // What boot 2 will find: a digest due a few minutes ago (inside the three-hour catch-up) and an active watch.
  const now = new Date();
  const due = new Date(now.getTime() - 5 * 60_000);
  const time = String(due.getUTCHours()).padStart(2, "0") + ":" + String(due.getUTCMinutes()).padStart(2, "0");
  for (const side of ["ts", "rs"]) {
    const saved = await call(side, "/api/assistant/settings", "PUT", { digest: { enabled: true, time }, timezone: "UTC" });
    check("boot 1: " + side + " saves the digest time", saved.status === 200, saved);
    const db = open(side);
    db.exec(`CREATE TABLE IF NOT EXISTS assistant_watches (
      id TEXT PRIMARY KEY, assistant_session_id TEXT NOT NULL, target_session_id TEXT NOT NULL, target_project TEXT NOT NULL,
      target_provider TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, armed_running INTEGER NOT NULL DEFAULT 0,
      status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'fired', 'cancelled', 'expired')),
      last_event TEXT, fired_at INTEGER, delivered_at INTEGER, event_json TEXT)`);
    const at = Date.now();
    db.query("INSERT INTO assistant_watches (id, assistant_session_id, target_session_id, target_project, target_provider, created_at, expires_at, armed_running, status) VALUES (?, ?, ?, ?, 'claude', ?, ?, 1, 'active')")
      .run("00000000-0000-4000-8000-0000000000a1", "seed-assistant", "seed-target", "seed-project", at - 60_000, at + 6 * 3_600_000);
    // An old one, so boot 2 expires it.
    db.query("INSERT INTO assistant_watches (id, assistant_session_id, target_session_id, target_project, target_provider, created_at, expires_at, armed_running, status) VALUES (?, ?, ?, ?, 'claude', ?, ?, 0, 'active')")
      .run("00000000-0000-4000-8000-0000000000a2", "seed-assistant", "seed-old", "seed-project", at - 7_200_000, at - 3_600_000);
    await call(side, "/api/trace/sessions/seed-ended");
    const trace = new Database(HOMES[side] + "/session-trace.db");
    trace.query("INSERT INTO trace_aliases VALUES(?,?,?)").run("seed-ended","seed-original",at);
    const event = trace.query("INSERT INTO session_events(trace_id,seq,ts,source,origin,type,payload_json) VALUES('seed-original',?,?,'agent','server',?,?)");
    for (const [seq, kind, data] of [[1,"error",{message:"Maximum number of turns (15)"}],[2,"done",{resultSubtype:"error_max_turns"}],[3,"text",{parentToolUseId:"child"}],[4,"turn_aborted",{}]]) {
      event.run(seq,at,kind,JSON.stringify(data));
    }
    trace.close();
    db.query("INSERT INTO assistant_watches (id, assistant_session_id, target_session_id, target_project, target_provider, created_at, expires_at, armed_running, status) VALUES (?, ?, ?, ?, 'claude', ?, ?, 1, 'active')")
      .run("00000000-0000-4000-8000-0000000000a3", "seed-assistant", "seed-ended", "seed-project", at - 60_000, at + 6 * 3_600_000);
    db.close();
    await seedRestartChats(side, at);
  }
}

// What boot 2's restart scans find: chats of one registered project whose last turn nothing ended, chats between
// turns with background work, and the chats both scans must leave out. Each side records its chats its own way.
async function seedRestartChats(side, at) {
  const root = "/scratch/p8-startup/" + side + "/proj";
  mkdirSync(root, { recursive: true });
  const added = await call(side, "/api/projects", "POST", { path: root, name: "proj" });
  check("boot 1: " + side + " registers the project", added.status === 200 || added.status === 201, added);
  const db = open(side);
  const chat = (id, { parent = null, design = null, title = null } = {}) => {
    if (side === "ts") {
      db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,spawned_by,design_slug) VALUES (?,?,?,?,?,?)").run(id, "proj", root, "claude", parent, design);
    } else {
      db.query("INSERT INTO chat_sessions(id,project,title,created) VALUES (?,?,?,?)").run(id, "proj", "", "2026-12-01T00:00:00Z");
      if (parent) db.query("INSERT INTO chat_spawns(child,parent) VALUES (?,?)").run(id, parent);
      if (design) db.query("INSERT INTO session_designs(session_id,design_slug) VALUES (?,?)").run(id, design);
    }
    if (title) db.query("INSERT INTO session_titles(session_id,title) VALUES (?,?)").run(id, title);
  };
  chat("rs-parent");
  chat("rs-cut", { parent: "rs-parent" });
  chat("rs-bg", { title: "Background chat" });
  chat("rs-cont");
  chat("rs-design", { design: "landing" });
  chat("rs-cli");
  chat("rs-ended");
  // Chats a provider renamed after their first turn (an Antigravity ACP session, a Cursor CLI session): the trace was
  // written under the first id, and the news must name the id the chat goes by now.
  const renamed = (row, live, provider) => {
    if (side === "ts") {
      db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to) VALUES (?,?,?,?,?)").run(row, "proj", root, provider, live);
      db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id) VALUES (?,?,?,?)").run(live, "proj", root, provider);
    } else {
      db.query("INSERT INTO chat_sessions(id,project,title,created) VALUES (?,?,?,?)").run(row, "proj", "", "2026-12-01T00:00:00Z");
      db.query("INSERT INTO " + (provider === "antigravity" ? "antigravity_sessions(id,acp_id)" : "cursor_sessions(id,cli_id)") + " VALUES (?,?)").run(row, live);
      db.query("INSERT INTO other_chat_providers(id,provider) VALUES (?,?)").run(row, provider);
    }
  };
  renamed("rs-agy-row", "rs-agy", "antigravity");
  renamed("rs-cur-row", "rs-cur", "cursor");
  db.query("INSERT INTO assistant_cards(id,kind,session_id,title,status,created_at,updated_at) VALUES (?,?,?,?,?,?,?)").run("rs-card-" + side, "question", "rs-cont", "Which port?", "open", at, at);
  db.close();
  const trace = new Database(HOMES[side] + "/session-trace.db");
  const rows = {
    // Mid-turn: a tool running, an approval unanswered, and a background shell the shutdown killed seconds before.
    "rs-cut": [
      ["t1", "user_message", { type: "user_message", text: "Fix the build with token sk-abcdefghijklmnopqrstuvwxyz0123\nsecond line" }],
      ["t1", "tool_use", { type: "tool_use", tool: "Bash", toolUseId: "tu-bg", input: { command: "mysql -pSecret shop < dump.sql", run_in_background: true } }],
      ["t1", "system", { type: "system", subtype: "task_started", taskId: "bgkilled1", taskToolUseId: "tu-bg" }],
      ["t1", "system", { type: "system", subtype: "task_updated", taskId: "bgkilled1", taskStatus: "killed" }],
      ["t1", "approval_request", { type: "approval_request", tool: "Write", requestId: "req-1" }],
    ],
    // Between turns, with a shell and an agent still running.
    "rs-bg": [
      ["t2", "user_message", { type: "user_message", text: "Start the dev server" }],
      ["t2", "tool_use", { type: "tool_use", tool: "Bash", toolUseId: "tu-dev", input: { command: "curl -u me:hunter2 https://example.test", run_in_background: true } }],
      ["t2", "system", { type: "system", subtype: "task_started", taskId: "bgdev1", taskToolUseId: "tu-dev" }],
      ["t2", "tool_use", { type: "tool_use", tool: "Agent", toolUseId: "tu-agent", input: { description: "Review the diff", prompt: "x" } }],
      ["t2", "system", { type: "system", subtype: "task_started", taskId: "bgagent1", taskToolUseId: "tu-agent" }],
      ["t2", "text", { type: "text", content: "Started." }],
      ["t2", "done", { type: "done" }],
    ],
    // The provider carried on by itself after its turn ended.
    "rs-cont": [
      ["t3", "user_message", { type: "user_message", text: "Run the tests" }],
      ["t3", "done", { type: "done" }],
      [null, "text", { type: "text", content: "The background job finished." }],
    ],
    "rs-design": [["t4", "user_message", { type: "user_message", text: "Draw it" }], ["t4", "thinking", { type: "thinking", content: "..." }]],
    "rs-cli": [["t5", "user_message", { type: "user_message", text: "From the CLI" }], ["t5", "text", { type: "text", content: "..." }]],
    "rs-agy-row": [["t8", "user_message", { type: "user_message", text: "Port the parser" }], ["t8", "text", { type: "text", content: "..." }]],
    "rs-cur-row": [["t9", "user_message", { type: "user_message", text: "Fix the lint" }], ["t9", "text", { type: "text", content: "Linting." }], ["t9", "tool_use", { type: "tool_use", tool: "Bash", toolUseId: "tu-l", input: { command: "bun lint" } }], ["t9", "text", { type: "text", content: "..." }]],
    "rs-ended": [["t6", "user_message", { type: "user_message", text: "Done one" }], ["t6", "text", { type: "text", content: "ok" }], ["t6", "done", { type: "done" }]],
    // A chat this database never recorded.
    "rs-stranger": [["t7", "user_message", { type: "user_message", text: "Someone else's" }], ["t7", "text", { type: "text", content: "..." }]],
  };
  const insert = trace.query("INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,type,payload_json) VALUES (?,?,?,?,?,?,?,?,?)");
  for (const [id, list] of Object.entries(rows)) {
    list.forEach(([turn, kind, payload], i) => {
      const source = kind === "user_message" ? "server" : "agent";
      const provider = id === "rs-agy-row" ? "antigravity" : id === "rs-cur-row" ? "cursor" : "claude";
      insert.run(id, i + 1, turn, at + i, source, id === "rs-cli" ? "cli" : "ws", provider, kind, JSON.stringify(payload));
    });
  }
  trace.close();
}

if (stage === "1") {
  // Boot 2: stopped by SIGTERM, restarted by "the supervisor" with a reason.
  await settle(4000);
  const log = both("server_run_log");
  same("boot 2: the run log (a recorded stop, a start reason)", log);
  check("boot 2: two runs", log.rs.runs.length === 2, log);
  check("boot 2: the first run wrote its stop", typeof log.rs.runs[0].stoppedAt === "string" || log.rs.runs[0].stoppedAt === "<n>", log.rs.runs[0]);
  check("boot 2: the second run carries the supervisor's reason", log.rs.runs[1].startReason === "manual", log.rs.runs[1]);
  const news = both("assistant_restart_news");
  same("boot 2: the restart news names a clean manual restart", news);
  check("boot 2: restart news is pending", news.rs !== null && JSON.stringify(news.rs).includes("manual"), news);
  for (const side of ["ts", "rs"]) {
    const n = news[side] ?? {};
    const ids = (list) => (list ?? []).map((c) => c.sessionId).join(",");
    check("boot 2: " + side + " lists the chats the restart cut off", ids(n.chats) === "rs-cut,rs-cur,rs-cont,rs-agy", n.chats);
    check("boot 2: " + side + " names a renamed chat by the id it goes by now", !/-row"/.test(JSON.stringify(n)), n.chats);
    check("boot 2: " + side + " lists the chat whose background work stopped", ids(n.backgroundChats) === "rs-bg" && n.backgroundChats[0].tasks.length === 2, n.backgroundChats);
    check("boot 2: " + side + " names the background shell the shutdown killed", n.chats?.[0]?.killedTasks?.[0]?.taskId === "bgkilled1", n.chats?.[0]);
    const text = JSON.stringify(n);
    check("boot 2: " + side + " quotes no secret from a prompt or a command", !/sk-abcdef|Secret shop|hunter2/.test(text), text);
  }

  // The watch sweep a start does: an armed watch of a chat nobody runs is fired as interrupted, an old one expires.
  const watches = (side) => {
    const db = open(side);
    try { return db.query("SELECT id, status, armed_running, last_event FROM assistant_watches ORDER BY id").all(); } finally { db.close(); }
  };
  const w = { ts: mask(watches("ts")), rs: mask(watches("rs")) };
  console.log("WATCHES rs=" + JSON.stringify(w.rs) + " ts=" + JSON.stringify(w.ts));
  same("boot 2: the watches a restart left are settled the same way", w);
  for (const side of ["ts", "rs"]) {
    const db = open(side);
    const {event_json} = db.query("SELECT event_json FROM assistant_watches WHERE target_session_id='seed-ended'").get();
    db.close();
    const {event} = JSON.parse(event_json);
    check(side + ": watch recovered the aliased Max Turns outcome", event.kind === "stopped" && event.stopReason?.includes("Stopped after 15 steps"), event);
  }
  check("boot 2: the armed watch was fired and the old one expired (not left active)", w.rs.every((x) => x.status !== "active"), w);

  // The digest due before the restart runs once at start (inside the catch-up window), or is skipped, the same way.
  const digest = both("assistant_digest_state");
  console.log("DIGEST rs=" + JSON.stringify(digest.rs) + " ts=" + JSON.stringify(digest.ts));
  same("boot 2: the digest state row", digest);
  const digestCards = async (side) => ((await call(side, "/api/assistant/cards")).body.data.cards ?? []).filter((x) => x.kind === "digest").length;
  const c = { ts: await digestCards("ts"), rs: await digestCards("rs") };
  same("boot 2: the same number of digest cards", c);

  // Recheck before the news is told: a listed chat that ran again since the restart drops out, a renamed one through
  // the id it goes by now. With every chat gone the news is no longer urgent, so quiet hours hold it and the rechecked
  // row stays to compare.
  for (const side of ["ts", "rs"]) {
    const quiet = await call(side, "/api/assistant/settings", "PUT", { quiet_hours: { enabled: true, start: "00:00", end: "23:59" } });
    check("boot 2: " + side + " saves quiet hours", quiet.status === 200, quiet);
    const created = await call(side, "/api/project/__assistant__/chat/sessions", "POST", { assistant: true, providerId: "claude", title: "Main" });
    const main = await call(side, "/api/assistant/main-session", "PUT", { sessionId: created.body?.data?.id });
    check("boot 2: " + side + " has a main Assistant session", main.status === 200, main);
    const trace = new Database(HOMES[side] + "/session-trace.db");
    const insert = trace.query("INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,type,payload_json) VALUES (?,?,?,?,?,?,?,?,?)");
    for (const id of ["rs-cut", "rs-cont", "rs-bg", "rs-agy", "rs-cur"]) {
      const { seq } = trace.query("SELECT coalesce(max(seq),0) seq FROM session_events WHERE trace_id=?").get(id);
      insert.run(id, seq + 1, "again", Date.now(), "server", "ws", "claude", "user_message", JSON.stringify({ type: "user_message", text: "Go on" }));
      insert.run(id, seq + 2, "again", Date.now(), "agent", "ws", "claude", "done", JSON.stringify({ type: "done" }));
    }
    trace.close();
  }
  // The wake queue's tick (30 s) asks the restart news what it holds for the main session.
  await settle(35000);
  const rechecked = both("assistant_restart_news");
  same("boot 2: the rechecked news", rechecked);
  for (const side of ["ts", "rs"]) {
    const n = rechecked[side] ?? {};
    check("boot 2: " + side + " dropped every chat that ran again, renamed ones too", (n.chats ?? []).length === 0 && (n.backgroundChats ?? []).length === 0 && (n.restarts ?? []).length > 0, n);
  }
}

if (stage === "2") {
  // Boot 3: SIGKILL, no reason given: nothing wrote a stop, so the start reads as a crash.
  await settle(3000);
  const log = both("server_run_log");
  same("boot 3: the run log", log);
  check("boot 3: three runs", log.rs.runs.length === 3, log);
  check("boot 3: the second run left no stop", log.rs.runs[1].stoppedAt === undefined, log.rs.runs[1]);
  check("boot 3: the third start is recorded as a crash", log.rs.runs[2].startReason === "crash", log.rs.runs[2]);
  const news = both("assistant_restart_news");
  same("boot 3: the restart news now holds both restarts", news);
  check("boot 3: the crash is in it", JSON.stringify(news.rs).includes("crash"), news);
}

finish("p8-startup boot " + stage);
