// Paired TS (b22b8718) == Rust contract for p15-cli Slice (c) family `chat`. Each case runs the
// same argv on both CLIs and compares exit code, stdout and stderr after normalizing what must
// differ (home dirs, db file names, ports, timestamps). Cases run with no server (the reads, the
// in-process writes and the server-only refusals) and against a live server of each side.
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, unlinkSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { dropRustOnlyHelp } from "./rust-only-help.mjs";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8529),
  rs: Number(process.env.PPM_RS_PORT || 8527),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const work = (side) => `/scratch/work/${side}`;
const app = (side) => `${work(side)}/app`;
const out = (side) => `/scratch/out/${side}`;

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

function norm(side, s, keepAnsi = false) {
  let t = String(s ?? "");
  if (!keepAnsi) t = t.replace(ANSI_RE, "");
  // `ppm chat trace` is Rust-only (docs/deviations.md): its help line is checked one-sided below.
  if (side === "rs") t = dropRustOnlyHelp(t, "chat");
  return t
    // TS prints its logger's `[db] …` / `[config] …` lines on stderr while it opens or creates the
    // database; the Rust CLI reads read-only and logs nothing (approved in slice (a)).
    .split("\n")
    .filter((line) => !/^\[(db|config|git|chat)\] /.test(line))
    .join("\n")
    .replaceAll(HOMES[side], "<HOME>")
    .replaceAll(work(side), "<WORK>")
    .replaceAll(out(side), "<OUT>")
    .replace(/PPM v\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?/g, "PPM v<VERSION>")
    .replace(/ppm-rs\.db|ppm\.db/g, "<DB>")
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<PORT>")
    .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<TIME>")
    // Commit, stash and tag-object hashes of what the CLI itself makes carry the wall-clock time;
    // discard ids are uuids.
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<ID>")
    // Dates git stamps with the wall clock (stashes, commits the CLI makes); setup commits use 2026-11-0N.
    .replace(/(?!2026-11-0[1-8]T)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d\d:\d\d/g, "<GITDATE>")
    .replace(/(?<![0-9A-Za-z])[0-9a-f]{7,40}(?![0-9A-Za-z])/g, "<HASH>");
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    // The SDK host switch (run-p15-cli-chat.sh `PPM_RS_SDK_HOST`) reaches every Rust process, the CLI included: the
    // binary finds the host beside itself (/tools/scripts/sdk-host), wherever it is started (sdk-host.md, step 8).
    ...(process.env.PPM_RS_CLAUDE_SDK_HOST ? { PPM_RS_CLAUDE_SDK_HOST: process.env.PPM_RS_CLAUDE_SDK_HOST } : {}),
    ...extra,
  };
}

/** `stdin`: text piped to the command; left out, the command's stdin is closed. */
async function runCli(side, args, { env = {}, cwd = "/oracle", stdin, rsBinary = "/tools/ppm-server" } = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : [rsBinary, ...args];
  const proc = Bun.spawn(cmd, {
    cwd,
    env: baseEnv(env),
    stdin: stdin === undefined ? "ignore" : "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  if (stdin !== undefined) {
    proc.stdin.write(stdin);
    proc.stdin.end();
  }
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout: norm(side, stdout), stderr: norm(side, stderr), rawStdout: stdout, ansiStdout: norm(side, stdout, true) };
}

async function both(args, opts = {}) {
  const res = {};
  for (const side of SIDES) {
    const a = typeof args === "function" ? args(side) : args;
    const o = typeof opts === "function" ? opts(side) : opts;
    res[side] = await runCli(side, a, { cwd: app(side), ...o });
  }
  return res;
}

/** Runs both and requires identical exit code, stdout and stderr (normalized). `raw`: stdout compared with its ANSI sequences. */
async function same(label, args, opts = {}) {
  const r = await both(args, opts);
  const key = opts.raw ? "ansiStdout" : "stdout";
  check(
    `TS == RS: ${label}`,
    r.ts.exitCode === r.rs.exitCode && r.ts[key] === r.rs[key] && r.ts.stderr === r.rs.stderr,
    { ts: { ...r.ts, rawStdout: undefined, ansiStdout: undefined }, rs: { ...r.rs, rawStdout: undefined, ansiStdout: undefined } },
  );
  return r;
}

/** `same` for a listing, with the Project cell blanked: TS names no project, ppm-rs does (ppm/192). */
async function sameButProject(label, args) {
  const r = await both(args);
  const blank = (out) => out.split("\n").map((l) => (l.startsWith("| ") ? l.split("|").map((c, i) => (i === 4 ? "" : c)).join("|") : l)).join("\n");
  check(
    "TS == RS but for Project: " + label,
    r.ts.exitCode === r.rs.exitCode && blank(r.ts.stdout) === blank(r.rs.stdout) && r.ts.stderr === r.rs.stderr,
    { ts: r.ts.stdout, rs: r.rs.stdout, tsErr: r.ts.stderr, rsErr: r.rs.stderr },
  );
}

/**
 * An error the reference lets escape as an uncaught exception: Bun prints a source excerpt and a
 * stack that Rust cannot reproduce. Both must exit 1 with the same stdout and say the same error;
 * Rust says it as `✗ <message>` (docs/deviations.md).
 */
async function escapes(label, args, message) {
  const r = await both(args);
  check(
    "TS and RS both fail with " + message + ": " + label,
    r.ts.exitCode === 1 && r.rs.exitCode === 1 && r.ts.stdout === r.rs.stdout &&
      r.ts.stderr.includes("SQLiteError: " + message) && r.rs.stderr === "✗ " + message + "\n",
    r,
  );
  return r;
}

async function waitFor(fn, timeoutMs = 15_000, stepMs = 100) {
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
  const args = ["__serve__", String(port), "127.0.0.1"];
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, {
    cwd: "/oracle",
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

for (const side of SIDES) {
  mkdirSync(app(side), { recursive: true });
  mkdirSync(out(side), { recursive: true });
}
mkdirSync("/scratch/work/outside", { recursive: true });
const CLAUDE = "/scratch/home/.claude/projects";
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const slug = (p) => p.replace(/[^A-Za-z0-9]/g, "-");

/** A Claude transcript: `lines` are the records, `mtime` the file's modification time (seconds). */
function transcript(dir, id, lines, mtime) {
  mkdirSync(`${CLAUDE}/${dir}`, { recursive: true });
  const file = `${CLAUDE}/${dir}/${id}.jsonl`;
  writeFileSync(file, lines.map((l) => JSON.stringify(l)).join("\n") + "\n");
  utimesSync(file, mtime, mtime);
}
const user = (text, extra = {}) => ({ type: "user", uuid: crypto.randomUUID(), timestamp: "2026-12-01T10:00:00.000Z", message: { role: "user", content: text }, ...extra });

/** The id `ppm chat create` printed on one side. */
const createdId = (r) => /Created session: (\S+)/.exec(r.rawStdout.replace(ANSI_RE, ""))?.[1];

// =========================================================================
// 1. Commander help pages and usage errors (no database, no server)
// =========================================================================
const LEAVES = [
  ["list"], ["create"], ["send"], ["resume"], ["rename"], ["pin"], ["unpin"], ["tag"], ["untag"], ["read"], ["unread"], ["stop"], ["delete"], ["fork"],
  ["account"], ["cleanup"], ["mode"], ["changes"], ["changes", "list"], ["changes", "diff"], ["changes", "keep"], ["changes", "reopen"], ["changes", "revert"],
  ["changes", "undo"], ["turns"], ["revert-turn"],
];
for (const argv of [
  ["chat", "--help"], ["chat", "-h"], ["chat"], ["chat", "bogus"], ["chat", "lst"], ["chat", "changes", "bogus"],
  ...LEAVES.map((l) => ["chat", ...l, "--help"]),
  ["chat", "send"], ["chat", "send", "x"], ["chat", "resume"], ["chat", "rename"], ["chat", "rename", "x"], ["chat", "pin"], ["chat", "tag", "x"],
  ["chat", "account", "x"], ["chat", "mode"], ["chat", "mode", "x"], ["chat", "mode", "x", "plan", "--reason"], ["chat", "cleanup"], ["chat", "cleanup", "--older-than"], ["chat", "changes", "diff", "x"], ["chat", "changes", "undo", "x"],
  ["chat", "changes", "revert", "x"], ["chat", "revert-turn", "x"], ["chat", "turns", "--limit"], ["chat", "list", "--nope"],
]) {
  await same(`\`ppm ${argv.join(" ")}\``, argv, { cwd: "/oracle" });
}

// =========================================================================
// 2. No project, no database, no chat
// =========================================================================
await same("create with no database", ["chat", "create"]);
await same("cleanup in an AI chat is refused", ["chat", "cleanup", "--older-than", "30"], { env: { PPM_AI_CHAT: "1" } });
await same("cleanup with a bad age (0)", ["chat", "cleanup", "--older-than", "0"]);
await same("cleanup with a bad age (abc)", ["chat", "cleanup", "--older-than", "abc"]);
await same("cleanup with a fractional age", ["chat", "cleanup", "--older-than", "1.5"]);
await same("cleanup with a bad age and no project", ["chat", "cleanup", "--older-than", "-3"]);
await same("cleanup with an unknown project", ["chat", "cleanup", "--older-than", "30", "-p", "nope"]);
await same("pin a chat that does not exist", ["chat", "pin", "abcdef"]);
await same("pin with a short prefix", ["chat", "pin", "ab"]);
await same("pin a chat with -p of an unknown project", ["chat", "pin", "abcdef", "-p", "nope"]);
await same("stop a chat that does not exist", ["chat", "stop", "abcdef"]);
await same("changes list of a chat that does not exist", ["chat", "changes", "list", "abcdef"]);
await same("turns of a chat that does not exist", ["chat", "turns", "abcdef"]);
await same("list with no sessions", ["chat", "list"]);
await same("list --project with no sessions", ["chat", "list", "-p", "app"]);

// Register the project, then the chats.
for (const side of SIDES) {
  const added = await runCli(side, ["projects", "add", app(side), "-n", "app"], { cwd: "/oracle" });
  check(`${side}: projects add app`, added.exitCode === 0, added);
}

// =========================================================================
// 3. list: the newest Claude transcripts of every folder, no project name
// =========================================================================
const FIX = [
  ["-fixture-a", uuid(1), "First fixture prompt", 1_700_000_100],
  ["-fixture-a", uuid(2), "Second fixture prompt with a é and an emoji \u{1F600}", 1_700_000_300],
  ["-fixture-b", uuid(3), "Third fixture prompt", 1_700_000_200],
];
for (const [dir, id, prompt, mtime] of FIX) transcript(dir, id, [user(prompt, { sessionId: id })], mtime);
await same("list", ["chat", "list"]);
if (process.env.PPM_RS_CLAUDE_SDK_HOST === "1") {
  // `ppm chat list` through the SDK host (sdk-host.md, step 8): the listing above is the SDK's, from a host the CLI
  // started from beside its binary, in its own folder under the PPM directory.
  check("RS: chat list started the CLI's SDK host", existsSync(`${HOMES.rs}/sdk-host-cli/sdk-host/bunfig.toml`));
  // Started from a folder holding a foreign `scripts/sdk-host/main.ts`, the CLI still runs its own host, never that one.
  const foreign = "/scratch/work/foreign";
  mkdirSync(`${foreign}/scripts/sdk-host`, { recursive: true });
  writeFileSync(`${foreign}/scripts/sdk-host/main.ts`, `require("node:fs").writeFileSync("/scratch/foreign-host-ran", "ran");\n`);
  const fromForeign = await runCli("rs", ["chat", "list"], { cwd: foreign });
  check("RS: chat list from a folder with a foreign host script lists through its own host", fromForeign.exitCode === 0 && FIX.every(([, , prompt]) => fromForeign.stdout.includes(prompt)) && !fromForeign.stderr.includes("WARN"), fromForeign);
  // The same binary with nothing beside it (/lone/ppm-server, bound by the runner): Claude is unavailable, said
  // plainly, and the foreign script in its working directory is never run.
  const lone = await runCli("rs", ["chat", "list"], { cwd: foreign, rsBinary: "/lone/ppm-server" });
  check(
    "RS: chat list with no host beside the binary says Claude is unavailable and runs no script from the working directory",
    lone.exitCode === 0 &&
      lone.stderr.includes("[WARN] listSessions failed dir=(all): Claude is unavailable: the SDK host is not installed beside this ppm (no app/scripts/sdk-host/main.js next to /lone)") &&
      !FIX.some(([, , prompt]) => lone.stdout.includes(prompt)) &&
      !existsSync("/scratch/foreign-host-ran"),
    lone,
  );
}
// A second registered project with its own transcript, and a Codex rollout (a provider the TS CLI,
// which only asks the providers' in-memory lists, does not show).
for (const side of SIDES) {
  const second = `${work(side)}/other`;
  mkdirSync(second, { recursive: true });
  const added = await runCli(side, ["projects", "add", second, "-n", "other"], { cwd: "/oracle" });
  check(`${side}: projects add other`, added.exitCode === 0, added);
  transcript(slug(second), uuid(4), [user("Prompt in the second project", { sessionId: uuid(4), cwd: second })], 1_700_000_400);
  const rollout = `/scratch/home/.codex/sessions/2026/01/02/rollout-2026-01-02T00-00-00-${uuid(5)}.jsonl`;
  mkdirSync(rollout.slice(0, rollout.lastIndexOf("/")), { recursive: true });
  writeFileSync(rollout, JSON.stringify({ timestamp: "2026-01-02T00:00:00.000Z", type: "session_meta", payload: { id: uuid(5), cwd: second, originator: "codex" } }) + "\n");
}
// Rust only (ppm/192, docs/deviations.md): the list is the sidebar's, for every registered project. TS asks the
// providers' own listings, which name no project and show no other provider's chats.
{
  const db = new Database(["ppm-rs.db", "ppm.db"].map((f) => `${HOMES.rs}/${f}`).find(existsSync));
  const other = `${work("rs")}/other`;
  const chat = (id, project, title, created) => db.run("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,?)", [id, project, title, created]);
  mkdirSync("/scratch/fake-bin", { recursive: true });
  writeFileSync("/scratch/fake-bin/cursor-agent", "#!/bin/sh\nexit 1\n", { mode: 0o755 });
  const rows = async (...args) => {
    const r = await runCli("rs", ["chat", "list", ...args], { cwd: app("rs"), env: { PATH: "/scratch/fake-bin:/tools:/usr/bin" } });
    check(`RS: chat list ${args.join(" ")} exits 0 with nothing on stderr`, r.exitCode === 0 && r.stderr === "", r);
    return r.stdout.split("\n").filter((l) => l.startsWith("| ")).slice(1).map((l) => l.split("|").slice(1, -1).map((c) => c.trim()));
  };
  const row = (all, title) => all.filter((r) => r[2] === title);
  const is = (all, title, provider, project) => row(all, title).length === 1 && row(all, title)[0][1] === provider && row(all, title)[0][3] === project;

  chat(uuid(20), "app", "Antigravity chat", "2026-03-01T00:00:00.000Z");
  db.run("INSERT INTO antigravity_sessions(id,acp_id) VALUES(?,?)", [uuid(20), null]);
  chat(uuid(21), "other", "Codex chat", "2026-03-02T00:00:00.000Z");
  db.run("INSERT INTO codex_sessions(id,thread_id) VALUES(?,?)", [uuid(21), uuid(5)]);
  chat(uuid(22), "app", "Internal chat", "2026-03-03T00:00:00.000Z");
  db.run("UPDATE chat_sessions SET project=NULL WHERE id=?", [uuid(22)]);
  db.run("INSERT INTO internal_chats(id,folder) VALUES(?,?)", [uuid(22), "/scratch/work/internal"]);
  transcript(slug("/scratch/work/internal"), uuid(22), [user("Internal prompt", { sessionId: uuid(22), cwd: "/scratch/work/internal" })], 1_790_000_000);
  // An edited chat is two transcripts and one row in the sidebar.
  for (const [n, mtime] of [[23, 1_700_000_500], [24, 1_700_000_600]]) {
    transcript(slug(app("rs")), uuid(n), [user(`Edited prompt ${n}`, { sessionId: uuid(n), cwd: app("rs") })], mtime);
  }
  db.run("INSERT INTO chat_branches(child,parent,root_id,kind) VALUES(?,?,?,'edit')", [uuid(24), uuid(23), uuid(23)]);
  // One Cursor chat in each project's own folder of Cursor's store.
  for (const [dir, n, title] of [[app("rs"), 30, "Cursor in app"], [other, 31, "Cursor in other"]]) {
    const store = `/scratch/home/.cursor/chats/${new Bun.CryptoHasher("md5").update(dir).digest("hex")}/${uuid(n)}`;
    mkdirSync(store, { recursive: true });
    const meta = new Database(`${store}/store.db`, { create: true });
    meta.run("CREATE TABLE meta(key TEXT, value TEXT)");
    meta.run("INSERT INTO meta VALUES('0',?)", [Buffer.from(JSON.stringify({ name: title, createdAt: 1_700_000_700_000 })).toString("hex")]);
    meta.close();
  }

  const all = await rows();
  check("RS: an Antigravity chat is listed under its project", is(all, "Antigravity chat", "antigravity", "app"), all);
  check("RS: a Codex chat is one row, listed under its project", is(all, "Codex session", "codex", "other"), all);
  check("RS: a registered project's transcript carries its name", is(all, "Prompt in the second project", "claude", "other"), all);
  check("RS: transcripts of folders no project covers keep '-'", is(all, "First fixture prompt", "claude", "-"), all);
  check("RS: PPM's internal chats are not listed", !all.some((r) => r[2].includes("Internal")), all);
  check("RS: an edited chat is one row", all.filter((r) => r[2].startsWith("Edited prompt")).length === 1, all);
  check("RS: each Cursor chat is listed once, under its own project", is(all, "Cursor in app", "cursor", "app") && is(all, "Cursor in other", "cursor", "other"), all);
  const onlyOther = await rows("-p", "other");
  check(
    "RS: --project other lists that project's chats and no other's",
    onlyOther.length > 0 && onlyOther.every((r) => r[3] === "other") && row(onlyOther, "Codex session").length === 1 && row(onlyOther, "Cursor in app").length === 0,
    onlyOther,
  );
  const onlyApp = await rows("-p", "app");
  check("RS: --project app lists its chats", onlyApp.every((r) => r[3] === "app") && row(onlyApp, "Antigravity chat").length === 1, onlyApp);

  // The sidebar orders by creation: an old chat used last must survive the 50-row page all the same.
  chat(uuid(40), "app", "Old but just used", "2020-01-01T00:00:00.000Z");
  transcript(slug(app("rs")), uuid(40), [user("Old prompt", { sessionId: uuid(40), cwd: app("rs") })], 1_795_000_000);
  for (let n = 0; n < 55; n++) transcript(slug(app("rs")), uuid(100 + n), [user(`Filler ${n}`, { sessionId: uuid(100 + n), cwd: app("rs") })], 1_780_000_000 + n);
  const full = await rows("-p", "app");
  check("RS: 50 rows, the old chat used last among them and first", full.length === 50 && full[0][2] === "Old prompt", full.slice(0, 3));

  // Back to the chats the steps below share with TS.
  db.run("DELETE FROM chat_sessions WHERE id IN (?,?,?,?)", [uuid(20), uuid(21), uuid(22), uuid(40)]);
  db.run("DELETE FROM chat_branches");
  db.run("DELETE FROM antigravity_sessions WHERE id=?", [uuid(20)]);
  db.run("DELETE FROM codex_sessions WHERE id=?", [uuid(21)]);
  db.run("DELETE FROM internal_chats WHERE id=?", [uuid(22)]);
  db.close();
  for (const n of [22, 23, 24, 40, ...Array.from({ length: 55 }, (_, i) => 100 + i)]) {
    const dir = n === 22 ? slug("/scratch/work/internal") : slug(app("rs"));
    unlinkSync(`${CLAUDE}/${dir}/${uuid(n)}.jsonl`);
  }
  rmSync("/scratch/home/.cursor/chats", { recursive: true, force: true });
}
await sameButProject("list --project with an empty name", ["chat", "list", "-p", ""]);

// =========================================================================
// 4. create, and the commands on one chat (offline: the routes run in the CLI)
// =========================================================================
await same("create with an unknown project", ["chat", "create", "-p", "nope"]);
const made = {};
for (const side of SIDES) {
  made[side] = await runCli(side, ["chat", "create", "-p", "app", "-t", "Contract chat"], { cwd: app(side) });
  check(`${side}: chat create`, made[side].exitCode === 0 && Boolean(createdId(made[side])), made[side]);
}
check("TS == RS: create output", made.ts.stdout === made.rs.stdout && made.ts.stderr === made.rs.stderr && made.ts.exitCode === made.rs.exitCode, made);
const sid = { ts: createdId(made.ts), rs: createdId(made.rs) };
const withId = (...rest) => (side) => ["chat", rest[0], sid[side], ...rest.slice(1)];
await same("create from a folder inside the project", ["chat", "create", "--provider", "claude"]);
// A chat that was started has a transcript; a freshly created one has none, and TS refuses to rename it.
// Not paired: TS refuses to rename a chat with no transcript yet, the Rust route accepts it (docs/deviations.md).
// With the SDK host on, it is paired through the live servers below.
for (const side of SIDES) {
  transcript(slug(app(side)), sid[side], [{ type: "user", uuid: crypto.randomUUID(), parentUuid: null, isSidechain: false, userType: "external", cwd: app(side), sessionId: sid[side], version: "2.1.322", timestamp: "2026-12-01T09:00:00.000Z", message: { role: "user", content: "Opening prompt" } }], 1_700_000_900);
}
await same("rename", withId("rename", "A new title"));
await same("rename by a prefix of its id", (side) => ["chat", "rename", sid[side].slice(0, 8), "By prefix"]);
await same("rename by a prefix with trailing dots (as list prints it)", (side) => ["chat", "rename", sid[side].slice(0, 8) + "...", "By dotted prefix"]);
// mode: a bad mode and an unknown chat are refused before anything is sent; with no PPM running a lowered mode is stored.
await same("mode with an unknown chat", ["chat", "mode", "ffffffff", "plan"]);
await same("mode that is not a mode", withId("mode", "nonsense"));
// Not paired: TS looks "constructor" up in a plain object and accepts it as a mode; Rust refuses it (docs/deviations.md).
check("RS: mode that is an Object.prototype key is not a mode", (await runCli("rs", ["chat", "mode", sid.rs, "constructor"], { cwd: app("rs") })).stderr.includes('"constructor" is not a mode'));
await same("mode raise with no PPM running", withId("mode", "bypass"));
await same("mode raise from an AI chat", withId("mode", "bypass"), { env: { PPM_AI_CHAT: "1" } });
await same("mode lower with no PPM running", withId("mode", "plan"));
await same("mode lower by an alias and a prefix", (side) => ["chat", "mode", sid[side].slice(0, 8), "ask", "--reason", "why"]);
await same("pin", withId("pin"));
await same("pin again", withId("pin"));
await same("unpin", withId("unpin"));
await same("read", withId("read"));
await same("unread", withId("unread"));
await same("tag with no tags in the project", withId("tag", "todo"));
for (const side of SIDES) await runCli(side, ["tags", "add", "Bug", "--color", "#ef4444", "-p", "app"], { cwd: app(side) });
await same("tag by name", withId("tag", "bug"));
await same("tag by number", withId("tag", "1"));
await same("tag with an unknown tag", withId("tag", "nope"));
await same("untag", withId("untag"));
await same("account to an unknown account", withId("account", "no-such-account"));
await same("fork", withId("fork"));
await same("delete", withId("delete"));
await same("delete again", withId("delete"));
await same("cleanup", ["chat", "cleanup", "--older-than", "3650"]);
await same("cleanup of an age that prints in exponent form", ["chat", "cleanup", "--older-than", "1e21"]);

// =========================================================================
// 5. A chat with a turn: turns, changes, revert-turn
// =========================================================================
const reviewed = {};
/** A transcript the SDK reads: records chained by parentUuid, each with its session and folder. */
function chain(id, cwd, records) {
  let parent = null;
  return records.map(([at, body], i) => {
    const uuid = "10000000-0000-4000-8000-" + String(i + 1).padStart(12, "0");
    const rec = { parentUuid: parent, isSidechain: false, userType: "external", cwd, sessionId: id, version: "2.1.322", uuid, timestamp: "2026-12-01T10:0" + at + ":00.000Z", ...body };
    parent = uuid;
    return rec;
  });
}
for (const side of SIDES) {
  reviewed[side] = await runCli(side, ["chat", "create", "-p", "app", "-t", "Reviewed chat"], { cwd: app(side) });
  const id = createdId(reviewed[side]);
  sid[side] = id;
  writeFileSync(`${app(side)}/hello.txt`, "hello\nworld\n");
  const asst = (mid, content, stop) => ({ type: "assistant", message: { id: mid, type: "message", role: "assistant", model: "claude-sonnet-4", content, stop_reason: stop, usage: { input_tokens: 1, output_tokens: 1 } } });
  transcript(slug(app(side)), id, chain(id, app(side), [
    [0, { type: "user", message: { role: "user", content: "Write the hello file\nwith a second line" } }],
    [1, asst("m1", [{ type: "tool_use", id: "tu1", name: "Write", input: { file_path: app(side) + "/hello.txt", content: "hello\nworld\n" } }], "tool_use")],
    [2, { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "tu1", content: "File created" }] } }],
    [3, { type: "user", message: { role: "user", content: "And nothing else" } }],
    [4, asst("m2", [{ type: "text", text: "Done." }], "end_turn")],
  ]), 1_700_001_000);
}
await same("turns", withId("turns"));
await same("turns --json", withId("turns", "--json"));
await same("turns --limit 1", withId("turns", "--limit", "1"));
await same("turns --limit 0", withId("turns", "--limit", "0"));
await same("turns --limit abc", withId("turns", "--limit", "abc"));
await same("turns --limit 999", withId("turns", "--limit", "999"));
await same("turns --limit empty", withId("turns", "--limit", ""));
await same("changes list", withId("changes", "list"));
await same("changes list --json", withId("changes", "list", "--json"));
await same("changes diff of a file that is not listed", withId("changes", "diff", "nope.txt"));
await same("changes diff", withId("changes", "diff", "hello.txt"));
await same("changes keep with a path that is not listed", withId("changes", "keep", "nope.txt"));
await same("changes keep --block with no path", withId("changes", "keep", "--block", "x"));
await same("changes keep --block with an unknown block", withId("changes", "keep", "hello.txt", "--block", "nope"));
await same("changes keep", withId("changes", "keep"));
await same("changes keep again", withId("changes", "keep"));
await same("changes reopen", withId("changes", "reopen"));
await same("changes revert", withId("changes", "revert", "hello.txt"));
await same("changes undo with an id that is not there", withId("changes", "undo", "nope"));
await same("revert-turn with a bad number", withId("revert-turn", "abc"));
await same("revert-turn 0", withId("revert-turn", "0"));
await same("revert-turn 1.5", withId("revert-turn", "1.5"));
await same("revert-turn of a turn that is not there", withId("revert-turn", "9"));
await same("revert-turn of a turn with no calls", withId("revert-turn", "2"));
await same("revert-turn preview", withId("revert-turn", "1"));
await same("revert-turn --yes", withId("revert-turn", "1", "--yes"));

// =========================================================================
// 6. stop, send, resume
// =========================================================================
await same("stop with no PPM running", withId("stop"));
// TS runs the provider inside the CLI for send and resume (it would start a real Claude here), so
// only Rust is run with no PPM.
{
  const r = await runCli("rs", ["chat", "send", sid.rs, "hi"], { cwd: app("rs") });
  check("RS: send with no PPM running says it needs a running PPM", r.exitCode === 1 && r.stderr.includes("needs a running PPM"), r);
  const g = await runCli("rs", ["chat", "resume", sid.rs], { cwd: app("rs") });
  check("RS: resume with no PPM running says it needs a running PPM", g.exitCode === 1 && g.stderr.includes("needs a running PPM"), g);
}
await same("send to a session that is not listed", ["chat", "send", "ffffffff", "hi"]);
await same("resume a session that is not listed", ["chat", "resume", "ffffffff"]);

// =========================================================================
// 7. Live servers: the same commands through the running PPM
// =========================================================================
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => (await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`)).ok);
    check(`${side}: live server started on ${PORTS[side]}`, Boolean(ready));
  }
  // The route names the chat by its persisted title, else its id: a fresh chat answers the id, a renamed one the title.
  await same("mode lower (live), a chat never renamed", withId("mode", "plan"));
  await same("rename (live)", withId("rename", "Live title"));
  await same("mode to the mode it is in (live), a renamed chat", withId("mode", "plan"));
  await same("mode with a bad mode (live)", withId("mode", "nonsense"));
  await same("turns (live)", withId("turns"));
  await same("changes list (live)", withId("changes", "list"));
  await same("stop with no turn running (live)", withId("stop"));
  // With the SDK host on (the server's switch, see `startLiveServer`), the route asks the SDK's `renameSession` as TS does: a chat with no transcript is
  // refused and the command exits 1.
  if (process.env.PPM_RS_CLAUDE_SDK_HOST === "1") {
    const fresh = {};
    for (const side of SIDES) fresh[side] = createdId(await runCli(side, ["chat", "create", "-p", "app", "-t", "No transcript yet"], { cwd: app(side) }));
    await same("rename of a chat with no transcript yet (live, SDK host)", (side) => ["chat", "rename", fresh[side], "Too early"]);
  }
  await same("rename (live)", withId("rename", "Live title"));
  await same("pin (live)", withId("pin"));
  await same("read (live)", withId("read"));
  await same("fork (live)", withId("fork"));
  await same("tag (live)", withId("tag", "bug"));
  await same("untag (live)", withId("untag"));
  await same("changes keep (live)", withId("changes", "keep"));
  await same("revert-turn preview (live)", withId("revert-turn", "1"));
  await same("revert-turn 9 (live)", withId("revert-turn", "9"));
  await same("pin of a chat that is not there (live)", ["chat", "pin", "abcdef"]);
  await same("cleanup (live)", ["chat", "cleanup", "--older-than", "3650"]);
  // Not paired: a TS scratch server has no "codex" provider and answers Provider "codex" not found; the Rust registry lists it (docs/deviations.md).
  await same("delete (live)", withId("delete"));
  await sameButProject("list (live)", ["chat", "list"]);
} finally {
  for (const side of SIDES) servers[side]?.kill();
  await Promise.all(SIDES.map((side) => servers[side]?.exited));
}

// `ppm chat trace` is Rust-only (ppm/85, docs/deviations.md): the reference has no such command.
{
  const ts = await runCli("ts", ["chat", "trace", "abcdef"]);
  check("the reference has no `chat trace`", ts.exitCode !== 0 && /unknown command 'trace'/.test(ts.stderr), ts);
  const help = await runCli("rs", ["chat", "trace", "--help"]);
  check("`chat trace --help` lists --limit, --turn, --kind and --json", help.exitCode === 0 && ["--limit <n>", "--turn <turnId>", "--kind <types>", "--json"].every((o) => help.stdout.includes(o)), help);
  const read = await runCli("rs", ["chat", "trace", "abcdef"]);
  check("`chat trace` of a chat with no events says so", read.exitCode === 0 && /No session trace yet|No trace events for chat abcdef/.test(read.stdout), read);
  const json = await runCli("rs", ["chat", "trace", "abcdef", "--json"]);
  check("`chat trace --json` prints JSON", json.exitCode === 0 && (() => { try { JSON.parse(json.stdout); return true; } catch { return false; } })(), json);
  const bad = await runCli("rs", ["chat", "trace", "abcdef", "--limit", "0"]);
  check("`chat trace --limit 0` is refused", bad.exitCode === 1 && bad.stderr.includes("--limit takes a whole number from 1 to 1000"), bad);
  // From an AI chat, a trace is read only for a chat PPM records under the project the command runs in.
  const ai = await runCli("rs", ["chat", "trace", "abcdef"], { env: { PPM_AI_CHAT: "1" } });
  check("`chat trace` from an AI chat of a chat it cannot place in its project is refused", ai.exitCode === 1 && ai.stderr.includes("Not run: ") && ai.stdout.indexOf("Session trace") < 0, ai);
}

console.log(`p15-cli-chat: ${passed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
