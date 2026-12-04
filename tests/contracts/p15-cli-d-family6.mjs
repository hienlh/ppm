// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 6 (part 1):
//   jira config (set, show, remove, test), jira watch (add, list, enable, disable, remove, pull),
//   jira results (list, filters, delete) and jira track.
// Every case runs the same command through both binaries and compares exit code, stdout and stderr
// (minus the per-binary "→ …" / "[config]" notices, the database's file name and the side's own
// home directory). Phase 1 has no server (the routes run inside the CLI), phase 2 runs both CLIs
// against a live server of their own side. Nothing here reaches a real Jira.
import { mkdirSync, writeFileSync, rmSync } from "node:fs";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8485),
  rs: Number(process.env.PPM_RS_PORT || 8483),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const HOME = process.env.HOME || "/scratch/home";
const PROJECT_DIR = "/scratch/proj";
const ORPHAN_DIR = "/scratch/orphans";
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const strip = (s) => String(s ?? "").replace(ANSI_RE, "");
const normalize = (s) =>
  s.replaceAll("ppm-rs.db", "ppm.db").replaceAll(HOMES.ts, "<home>").replaceAll(HOMES.rs, "<home>");
const quiet = (s) =>
  normalize(
    strip(s)
      .split("\n")
      .filter((l) => !l.startsWith("→ ") && !/^\[[a-z][a-z0-9-]*\] /.test(l))
      .join("\n"),
  );

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail, null, 1));
  }
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME,
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extra,
  };
}

function command(side, args) {
  return side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
}

async function runCli(side, args, extraEnv = {}) {
  const proc = Bun.spawn(command(side, args), {
    env: baseEnv(extraEnv),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout: normalize(strip(stdout)), stderr: quiet(stderr) };
}

async function waitFor(fn, timeoutMs = 10_000, stepMs = 100) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const v = await fn();
      if (v) return v;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return null;
}

function startLiveServer(side, port) {
  return Bun.spawn(command(side, ["__serve__", String(port), "127.0.0.1"]), {
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    cwd: side === "rs" ? "/app" : undefined,
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// Random ids, creation times and dates are renamed in order of appearance, per side, so the same
// scenario reads the same on both sides.
function renamer() {
  const seen = new Map();
  const name = (m) => {
    if (!seen.has(m)) seen.set(m, `<id${seen.size + 1}>`);
    return seen.get(m);
  };
  return (s) =>
    s
      .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, name)
      .replace(/\b1[0-9]{12}\b/g, "13000000000000")
      .replace(/\b1[0-9]{9}\b/g, "1000000000")
      .replace(/\d{4}-\d\d-\d\d \d\d:\d\d(:\d\d)?/g, "<when>");
}

// Rows that tie on their second are ordered by a random uuid (`ORDER BY created_at DESC, id`,
// `joined_at, id`, the same SQL on both sides), so two runs of one side differ too. Compare the rows
// as a set: sort each table body and each array of objects by its text with the uuids masked.
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const masked = (x) => (typeof x === "string" ? x : JSON.stringify(x)).replace(UUID, "ID");
function sortRows(v) {
  if (Array.isArray(v)) {
    const rows = v.map(sortRows);
    return rows.every((r) => r && typeof r === "object")
      ? rows.sort((a, b) => (masked(a) < masked(b) ? -1 : masked(a) > masked(b) ? 1 : 0))
      : rows;
  }
  return v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, sortRows(x)])) : v;
}
function orderFree(text) {
  try {
    return JSON.stringify(sortRows(JSON.parse(text)), null, 2) + (text.endsWith("\n") ? "\n" : "");
  } catch {
    const lines = text.split("\n");
    for (let i = 0; i < lines.length; ) {
      if (!(lines[i].startsWith("| ") && UUID.test(lines[i]))) { i++; continue; }
      UUID.lastIndex = 0;
      let j = i;
      while (j < lines.length && lines[j].startsWith("| ")) j++;
      const run = lines.slice(i, j).sort((a, b) => (masked(a) < masked(b) ? -1 : masked(a) > masked(b) ? 1 : 0));
      lines.splice(i, j - i, ...run);
      i = j;
    }
    UUID.lastIndex = 0;
    return lines.join("\n");
  }
}

// A server's JSON keeps its own key order; the order is the server slice's, so JSON is compared by
// value with the keys sorted.
const sortKeys = (v) =>
  Array.isArray(v)
    ? v.map(sortKeys)
    : v && typeof v === "object"
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sortKeys(v[k])]))
      : v;
function canonical(text) {
  try {
    return JSON.stringify(sortKeys(JSON.parse(text)));
  } catch {
    return text;
  }
}
const sameResult = (ts, rs) =>
  rs !== undefined &&
  ts.exitCode === rs.exitCode &&
  canonical(ts.stdout) === canonical(rs.stdout) &&
  ts.stderr === rs.stderr;


// =========================================================================
// jira: config, watchers, results. No call reaches a real Jira: the site is a name that never resolves,
// and `test`, `pull` and `track` (which would call it) are covered by their usage and refusals only.
// =========================================================================
const DB_FILES = { ts: `${HOMES.ts}/ppm.db`, rs: `${HOMES.rs}/ppm-rs.db` };
const SITE = "https://jira.invalid";
const LONG = "A very long summary that goes past fifty characters and keeps on going until it is cut";

// Results come only from a poll or a manual track, both of which need Jira, so they are written
// straight into each side's database, with the same columns the routes read.
async function seedResults(side, watcherId) {
  const { Database } = await import("bun:sqlite");
  const db = new Database(DB_FILES[side]);
  const insert = (key, summary, status, source, at) =>
    db
      .query(
        "INSERT INTO jira_watch_results (watcher_id, issue_key, issue_summary, issue_updated, source, triggered_by, status, created_at) VALUES (?, ?, ?, '2026-12-01T00:00:00.000+0000', ?, 'auto', ?, ?)",
      )
      .run(watcherId, key, summary, source, status, at);
  insert("NX-1", "Short one", "pending", "watcher", "2026-12-01 10:00:00");
  insert("NX-2", LONG, "done", "watcher", "2026-12-01 10:00:01");
  insert("NX-3", null, "pending", "manual", "2026-12-01 10:00:02");
  insert("NX-4", "Tiếng Việt 😀 ñ", "error", "watcher", "2026-12-01 10:00:03");
  db.close();
}

async function seedConfig(side) {
  const { Database } = await import("bun:sqlite");
  const db = new Database(DB_FILES[side]);
  const project = db.query("SELECT rowid AS id FROM projects WHERE name = 'app'").get();
  db.query("INSERT INTO jira_config (project_id, base_url, email, api_token_encrypted) VALUES (?, ?, 'a@b.c', 'seeded')").run(project.id, SITE);
  db.close();
}

const idOf = (r, re) => Number(re.exec(r.stdout)?.[1] ?? NaN);

async function jiraScenario(side, live) {
  const out = [];
  const run = async (label, args, env) => {
    const r = await runCli(side, args, env);
    out.push([label, r]);
    return r;
  };
  await run("showNone", ["jira", "config", "show", "app"]);
  await run("showNoProject", ["jira", "config", "show", "nope"]);
  await run("setNoProject", ["jira", "config", "set", "nope", "--url", SITE, "--email", "a@b.c"]);
  await run("setTokenArg", ["jira", "config", "set", "app", "--url", SITE, "--email", "a@b.c", "--token", "x"]);
  await run("setTokenPrompt", ["jira", "config", "set", "app", "--url", SITE, "--email", "a@b.c", "--token-prompt"]);
  await run("setMissingUrl", ["jira", "config", "set", "app", "--email", "a@b.c"]);
  // A new config needs a token typed at a terminal, so the row is written straight into each
  // side's database with a token the poller cannot decrypt (it only has to exist).
  await run("setNew", ["jira", "config", "set", "app", "--url", SITE, "--email", "a@b.c"]);
  await seedConfig(side);
  const set = await run("set", ["jira", "config", "set", "app", "--url", SITE, "--email", "a@b.c"]);
  const configId = idOf(set, /id: (\d+)/);
  await run("show", ["jira", "config", "show", "app"]);
  await run("setNewEmail", ["jira", "config", "set", "app", "--url", SITE, "--email", "d@e.f"]);
  await run("showCleared", ["jira", "config", "show", "app"]);
  await run("showOrphans", ["jira", "config", "show", "orphans"]);
  await run("testNoConfig", ["jira", "config", "test", "orphans"]);

  const cfg = String(configId);
  await run("watchListEmpty", ["jira", "watch", "list"]);
  await run("watchListEmptyJson", ["jira", "watch", "list", "--json"]);
  await run("watchAddMissing", ["jira", "watch", "add", "--config", cfg, "--name", "W"]);
  await run("watchAddBadMode", ["jira", "watch", "add", "--config", cfg, "--name", "W", "--jql", "x = 1", "--mode", "loud"]);
  const first = await run("watchAdd", ["jira", "watch", "add", "--config", cfg, "--name", "Notify", "--jql", "project = NX", "--mode", "notify", "--interval", "5"]);
  const watcher = idOf(first, /id: (\d+)/);
  await run("watchAddDefault", ["jira", "watch", "add", "--config", cfg, "--name", "Debug 😀", "--jql", "assignee = me", "--prompt", "Look at {key}"]);
  await run("watchAddBigInterval", ["jira", "watch", "add", "--config", cfg, "--name", "Slow", "--jql", "a = 1", "--interval", "999999999", "--mode", "notify"]);
  await run("watchAddTextInterval", ["jira", "watch", "add", "--config", cfg, "--name", "Text", "--jql", "a = 1", "--interval", "abc", "--mode", "notify"]);
  // Not run: an unknown config id is an uncaught foreign-key error in the TS route (a Bun stack
  // trace offline, a plain "HTTP 500" live), where the Rust route answers its JSON envelope.
  await run("watchList", ["jira", "watch", "list"]);
  await run("watchListConfig", ["jira", "watch", "list", "--config", cfg]);
  await run("watchListOtherConfig", ["jira", "watch", "list", "--config", "99"]);
  // A live watcher polls its dead site and rewrites its own status fields: the table shows none.
  if (!live) await run("watchListJson", ["jira", "watch", "list", "--json"]);
  await run("watchDisable", ["jira", "watch", "disable", String(watcher)]);
  await run("watchListDisabled", ["jira", "watch", "list", "--config", cfg]);
  await run("watchEnable", ["jira", "watch", "enable", String(watcher)]);
  await run("watchDisableMissing", ["jira", "watch", "disable", "999"]);
  await run("watchEnableText", ["jira", "watch", "enable", "abc"]);
  await run("watchPullOffline", ["jira", "watch", "pull"]);

  await seedResults(side, watcher);
  await run("results", ["jira", "results"]);
  await run("resultsWatcher", ["jira", "results", "--watcher", String(watcher)]);
  await run("resultsWatcherOther", ["jira", "results", "--watcher", "999"]);
  await run("resultsWatcherText", ["jira", "results", "--watcher", "abc"]);
  await run("resultsStatus", ["jira", "results", "--status", "pending"]);
  await run("resultsStatusNone", ["jira", "results", "--status", "nothing"]);
  await run("resultsBothFilters", ["jira", "results", "--watcher", String(watcher), "--status", "done"]);
  await run("resultsOperand", ["jira", "results", "extra"]);
  await run("resultsDeleteText", ["jira", "results", "delete", "abc"]);
  await run("resultsDeleteMissing", ["jira", "results", "delete", "999"]);
  await run("resultsDelete", ["jira", "results", "delete", "2"]);
  await run("resultsAfter", ["jira", "results"]);
  await run("trackNoConfig", ["jira", "track", "NX-9"]);

  await run("watchRemove", ["jira", "watch", "remove", String(watcher)]);
  await run("watchRemoveAgain", ["jira", "watch", "remove", String(watcher)]);
  await run("watchListAfter", ["jira", "watch", "list", "--config", cfg]);
  await run("remove", ["jira", "config", "remove", "app"]);
  await run("removeAgain", ["jira", "config", "remove", "app"]);
  await run("resultsAfterRemove", ["jira", "results"]);
  await run("showAfterRemove", ["jira", "config", "show", "app"]);
  return out;
}

function compare(phase, tsRows, rsRows) {
  const rename = { ts: renamer(), rs: renamer() };
  const view = (side, r) => ({ ...r, stdout: rename[side](r.stdout), stderr: rename[side](r.stderr) });
  for (let i = 0; i < tsRows.length; i++) {
    const [label, ts] = tsRows[i];
    const rs = rsRows[i]?.[1];
    const tsView = view("ts", ts);
    const rsView = rs && rsRows[i][0] === label ? view("rs", rs) : undefined;
    check(`${phase} ${label}`, sameResult(tsView, rsView), { ts: tsView, rs: rsView });
  }
}

mkdirSync(PROJECT_DIR, { recursive: true });
mkdirSync(ORPHAN_DIR, { recursive: true });
for (const side of SIDES) {
  const r = await runCli(side, ["projects", "add", PROJECT_DIR, "--name", "app"]);
  check(`${side}: project registered`, r.exitCode === 0, r);
  const o = await runCli(side, ["projects", "add", ORPHAN_DIR, "--name", "orphans"]);
  check(`${side}: second project registered`, o.exitCode === 0, o);
}

console.log("# phase 1: no server");
{
  const ts = await jiraScenario("ts", false);
  const rs = await jiraScenario("rs", false);
  compare("offline", ts, rs);
}

console.log("# phase 2: live server");
const live = { ts: [], rs: [] };
for (const side of SIDES) {
  const port = PORTS[side];
  const proc = startLiveServer(side, port);
  try {
    const ready = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`).catch(() => null);
      return r && r.ok;
    }, 20_000);
    check(`${side}: live server started on port ${port}`, Boolean(ready));
    if (!ready) continue;
    live[side] = await jiraScenario(side, true);
  } finally {
    proc.kill();
    await proc.exited;
  }
}
compare("live", live.ts, live.rs);

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
