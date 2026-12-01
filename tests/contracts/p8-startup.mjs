// Paired fixture: what the Assistant's startup leaves behind. run-p1.sh runs this suite three times against the same
// two servers: boot 1 (first start), boot 2 after a SIGTERM restart with a start reason in the environment, boot 3
// after a SIGKILL restart with none. The pinned TypeScript server and ppm-rs must leave the same run log, restart
// news, watch row and digest state behind (times, pids and versions masked), because those rows are what the
// Assistant's wake turns, the digest and every later restart read.
import { Database } from "bun:sqlite";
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
  }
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
