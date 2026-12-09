// Paired TS (b22b8718) == Rust contract for p15-cli Slice (c) family `schedule`. Each case runs the
// same argv on both CLIs and compares exit code, stdout and stderr after normalizing what must
// differ (home dirs, db file names, ports, timestamps). Cases run with no server (the reads, the
// in-process writes and the server-only refusals) and against a live server of each side.
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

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
  return t
    // TS prints its logger's `[db] …` / `[config] …` lines on stderr while it opens or creates the
    // database; the Rust CLI reads read-only and logs nothing (approved in slice (a)).
    .split("\n")
    .filter((line) => !/^\[(db|config)\] /.test(line))
    // `ppm schedule logs` is Rust-only (docs/deviations.md): its line in Rust's command list is
    // taken out so the rest of the help page still has to match the reference's.
    .filter((line, i, all) => side !== "rs" || !(/^  logs \[options\] <id> /.test(line) || (/^ {20,}\S/.test(line) && /^  logs \[options\] <id> /.test(all[i - 1] ?? ""))))
    // …and Commander's "did you mean" may name it for a mistyped command the reference answers without a suggestion.
    .filter((line) => side !== "rs" || line !== "(Did you mean logs?)")
    .join("\n")
    .replaceAll(HOMES[side], "<HOME>")
    .replaceAll(work(side), "<WORK>")
    .replaceAll(out(side), "<OUT>")
    .replace(/ppm-rs\.db|ppm\.db/g, "<DB>")
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<PORT>")
    .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<TIME>");
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extra,
  };
}

/** `stdin`: text piped to the command; left out, the command's stdin is closed. */
async function runCli(side, args, { env = {}, cwd = "/oracle", stdin } = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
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
    // The SDK host switch (run-p15-cli-schedule.sh `PPM_RS_SDK_HOST`) reaches the Rust server, as in p15-cli-chat.
    env: baseEnv({
      PPM_RS_WEB_DIST: "/scratch/web",
      ...(process.env.PPM_RS_CLAUDE_SDK_HOST ? { PPM_RS_CLAUDE_SDK_HOST: process.env.PPM_RS_CLAUDE_SDK_HOST } : {}),
    }),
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

// Files both sides read: a script, a template, secrets, state.
const SCRIPT = "export default async function tick(ctx) { ctx.log('hi'); }\n";
const TEMPLATE = JSON.stringify({
  ppmScheduleTemplate: 1,
  name: "Watcher",
  description: "Watches things",
  kind: "script",
  mode: "tick",
  cron: "0 */2 * * *",
  script: SCRIPT,
  inputs: [
    { key: "interval", label: "Interval", type: "number", required: true },
    { key: "loud", label: "Loud", type: "boolean", default: false },
    { key: "token", label: "Token", type: "secret", required: true },
  ],
  timeoutMs: 60000,
  permissionMode: "bypassPermissions",
});
for (const side of SIDES) {
  writeFileSync(`${app(side)}/tick.mjs`, SCRIPT);
  writeFileSync(`${app(side)}/t.ppm-schedule.json`, TEMPLATE);
  writeFileSync(`${app(side)}/bad.json`, "{ not json");
  writeFileSync(`${app(side)}/other.json`, JSON.stringify({ hello: "world" }));
  writeFileSync(`${app(side)}/secret.txt`, "from-a-file\n");
  writeFileSync(`${app(side)}/state.json`, JSON.stringify({ count: 3, seen: ["a", "b"] }));
  writeFileSync(`${app(side)}/prompt.json`, JSON.stringify({ ppmScheduleTemplate: 1, name: "P", kind: "prompt", mode: "tick", cron: "0 7 * * *", prompt: "hi", permissionMode: "default" }));
}

// =========================================================================
// 1. Commander help pages and usage errors (no database, no server)
// =========================================================================
const LEAVES = ["add", "edit", "list", "rm", "enable", "disable", "run-now", "runs", "export", "import", "state", "set-state", "owners"];
for (const argv of [
  ["schedule", "--help"],
  ["schedule", "-h"],
  ["schedule"],
  ["schedule", "bogus"],
  ["schedule", "lst"],
  ...LEAVES.map((l) => ["schedule", l, "--help"]),
  ["schedule", "rm"],
  ["schedule", "edit"],
  ["schedule", "enable"],
  ["schedule", "run-now"],
  ["schedule", "runs"],
  ["schedule", "export"],
  ["schedule", "import"],
  ["schedule", "import", "f.json"],
  ["schedule", "set-state", "1"],
  ["schedule", "list", "--nope"],
  ["schedule", "runs", "1", "--limit"],
  ["schedule", "add", "--mode"],
  ["schedule", "rm", "1", "2"],
]) {
  await same(`\`ppm ${argv.join(" ")}\``, argv, { cwd: "/oracle" });
}

// =========================================================================
// 2. No database yet: reads see nothing, server-only commands say so
// =========================================================================
await same("list with no database", ["schedule", "list"]);
await same("list --enabled-only with no database", ["schedule", "list", "--enabled-only"]);
await same("runs of a schedule that is not there", ["schedule", "runs", "1"]);
await same("runs of a name that is not a number", ["schedule", "runs", "abc"]);
await same("rm --yes of a schedule that is not there", ["schedule", "rm", "1", "--yes"]);
await same("rm without --yes asks nothing for a schedule that is not there", ["schedule", "rm", "1"]);
await same("enable a schedule that is not there", ["schedule", "enable", "1"]);
await same("disable a schedule that is not there", ["schedule", "disable", "99"]);
await same("edit a schedule that is not there", ["schedule", "edit", "1", "--name", "x"]);
await same("run-now needs the server", ["schedule", "run-now", "1"]);
await same("export needs the server", ["schedule", "export", "1"]);
await same("state needs the server", ["schedule", "state", "1"]);
await same("set-state needs the server", ["schedule", "set-state", "1", "state.json"]);
await same("owners needs the server", ["schedule", "owners"]);
await same("owners --dry-run needs the server", ["schedule", "owners", "--dry-run"]);
await same("import reads the file before the server", ["schedule", "import", "nope.json", "--project", "app"]);
await same("add with an unknown project", ["schedule", "add", "--name", "n", "--project", "nope", "--cron", "0 7 * * *", "--prompt", "p"]);

// =========================================================================
// 3. AI chat: add, edit and enable are refused (advisory), the others are not
// =========================================================================
for (const argv of [
  ["schedule", "add", "--name", "n", "--project", "app"],
  ["schedule", "edit", "1", "--name", "n"],
  ["schedule", "enable", "1"],
]) {
  await same(`AI chat refuses \`ppm ${argv.join(" ")}\``, argv, { env: { PPM_AI_CHAT: "1" } });
}
await same("AI chat may still disable (not found here)", ["schedule", "disable", "1"], { env: { PPM_AI_CHAT: "1" } });

// Register one project per side, in its own folder.
for (const side of SIDES) {
  const added = await runCli(side, ["projects", "add", app(side), "-n", "app"], { cwd: "/oracle" });
  check(`${side}: projects add app`, added.exitCode === 0, added);
}

// =========================================================================
// 4. Offline: validation, creation, reads and the in-process writes
// =========================================================================
const CRON = "0 7 * * *";
for (const [label, argv] of [
  ["add with nothing", ["add"]],
  ["add with only a name", ["add", "--name", "n"]],
  ["add without a prompt or script", ["add", "--name", "n", "--project", "app"]],
  ["add with a prompt and no cron", ["add", "--name", "n", "--project", "app", "--prompt", "p"]],
  ["add a prompt in always-on mode", ["add", "--name", "n", "--project", "app", "--prompt", "p", "--cron", CRON, "--mode", "always-on"]],
  ["add --tz without --session", ["add", "--name", "n", "--project", "app", "--tz", "UTC"]],
  ["add --once without --session", ["add", "--name", "n", "--project", "app", "--once"]],
  ["add a script and a prompt", ["add", "--name", "n", "--project", "app", "--script", "tick.mjs", "--prompt", "p"]],
  ["add a script and --max-turns", ["add", "--name", "n", "--project", "app", "--script", "tick.mjs", "--max-turns", "3"]],
  ["add a script that cannot be read", ["add", "--name", "n", "--project", "app", "--script", "missing.mjs"]],
  ["add --session with --project", ["add", "--session", "abcdefgh", "--project", "app", "--prompt", "p", "--cron", CRON]],
  ["add --session with --timeout", ["add", "--session", "abcdefgh", "--timeout", "5", "--prompt", "p", "--cron", CRON]],
  ["add --session without a prompt", ["add", "--session", "abcdefgh", "--cron", CRON]],
  ["add --session without a cron", ["add", "--session", "abcdefgh", "--prompt", "p"]],
  ["add --session for a chat that is not there", ["add", "--session", "abcdefgh", "--prompt", "p", "--cron", CRON]],
  ["add with a cron that is not one", ["add", "--name", "n", "--project", "app", "--prompt", "p", "--cron", "bogus"]],
  ["add with a name that is empty", ["add", "--name", "", "--project", "app", "--prompt", "p", "--cron", CRON]],
  ["add with a timeout that is not a number", ["add", "--name", "n", "--project", "app", "--prompt", "p", "--cron", CRON, "--timeout", "abc"]],
  ["add with a bad permission mode", ["add", "--name", "n", "--project", "app", "--prompt", "p", "--cron", CRON, "--permission-mode", "nope"]],
]) {
  await same(label, ["schedule", ...argv]);
}
await same("list while nothing was created", ["schedule", "list"]);

await same("add a prompt schedule", ["schedule", "add", "--name", "daily", "--project", "app", "--cron", CRON, "--prompt", "hello", "--max-turns", "5", "--timeout", "60000"]);
await same("add a prompt schedule, disabled", ["schedule", "add", "--name", "later", "--project", "app", "--cron", "30 6 * * 1-5", "--prompt", "hi", "--disabled"]);
await same("add a tick script", ["schedule", "add", "--name", "ticker", "--project", "app", "--script", "tick.mjs", "--cron", "0 */3 * * *"]);
await same("add an always-on script", ["schedule", "add", "--name", "forever", "--project", "app", "--script", "tick.mjs", "--mode", "always-on"]);
await same("add a script with a mode that is not one", ["schedule", "add", "--name", "odd", "--project", "app", "--script", "tick.mjs", "--mode", "weird"]);
await same("add a tick script with no cron", ["schedule", "add", "--name", "nocron", "--project", "app", "--script", "tick.mjs"]);
await same("add by the project's path", (side) => ["schedule", "add", "--name", "bypath", "--project", app(side), "--cron", CRON, "--prompt", "x"]);
const hugeAdd = await same("add a schedule that will be given an id past 2^53", ["schedule", "add", "--name", "huge", "--project", "app", "--cron", CRON, "--prompt", "x"]);
const hugeFrom = /#(\d+)/.exec(hugeAdd.rs.stdout)?.[1];
const listed = await same("list", ["schedule", "list"]);
check(
  "the offline adds really made prompt, tick, always-on and by-path schedules",
  ["daily", "later", "ticker", "forever", "bypath"].every((n) => listed.rs.stdout.includes(n)) &&
    listed.rs.stdout.includes("script/tick") && listed.rs.stdout.includes("script/always-on") && listed.rs.stdout.includes("disabled"),
  listed.rs,
);
const ids = Object.fromEntries([...listed.rs.stdout.matchAll(/#(\d+) (\S+(?: \S+)*?)  (?:prompt|script|session)/g)].map((m) => [m[2], m[1]]));
const enabledOnly = await same("list --enabled-only", ["schedule", "list", "--enabled-only"]);
check("--enabled-only leaves the disabled one out", !enabledOnly.rs.stdout.includes("later") && enabledOnly.rs.stdout.includes("daily"), enabledOnly.rs);

// Run history the reads show: the same rows in both databases.
for (const side of SIDES) {
  const dbFile = readdirSync(HOMES[side]).find((f) => /^ppm(-rs)?\.db$/.test(f));
  const db = new Database(join(HOMES[side], dbFile));
  const insert = db.prepare("INSERT INTO schedule_runs(schedule_id, status, cost_usd, error, started_at, ended_at) VALUES (?, ?, ?, ?, ?, ?)");
  insert.run(1, "done", 0.03125, null, "2026-12-01T10:00:00.000Z", "2026-12-01T10:01:00.000Z");
  insert.run(1, "error", null, "é".repeat(79) + "😀😀 and then some more text", "2026-12-01T11:00:00.000Z", "2026-12-01T11:00:05.000Z");
  insert.run(1, "running", null, null, "2026-12-01T12:00:00.000Z", null);
  insert.run(1, "cancelled", 0.1, "stopped\nby the user", "2026-12-01T13:00:00.000Z", "2026-12-01T13:00:01.000Z");
  insert.run(1, "done", 12, null, "2026-12-01T13:00:00.000Z", "2026-12-01T13:00:09.000Z");
  // An INTEGER PRIMARY KEY past 2^53 is still matched by Number("9007199254740992").
  db.prepare("UPDATE schedules SET id = ? WHERE id = ?").run(9007199254740992n, Number(hugeFrom));
  insert.run(9007199254740992n, "done", 1, null, "2026-12-02T10:00:00.000Z", "2026-12-02T10:00:01.000Z");
  db.close();
}
await same("list shows the newest run's status", ["schedule", "list"]);
const runsOut = await same("runs", ["schedule", "runs", "1"], { raw: true });
check(
  "runs shows the cost to four places, the cut error and the open run",
  runsOut.rs.stdout.includes("$0.0313") && runsOut.rs.stdout.includes("$12.0000") && runsOut.rs.stdout.includes("→ …") &&
    runsOut.rs.stdout.includes("\u{FFFD}") && runsOut.rs.stdout.includes("running"),
  runsOut.rs,
);
await same("runs --limit 2", ["schedule", "runs", "1", "--limit", "2"]);

// `ppm schedule logs` is Rust-only (docs/deviations.md): the reference has no such command.
{
  const dbFile = readdirSync(HOMES.rs).find((f) => /^ppm(-rs)?\.db$/.test(f));
  const db = new Database(join(HOMES.rs, dbFile));
  const first = db.prepare("SELECT MIN(id) AS id FROM schedule_runs WHERE schedule_id = 1").get().id;
  db.prepare("UPDATE schedule_runs SET output_truncated = ? WHERE id = ?").run("checked 4 feeds\nAuthorization: Bearer sk-ant-abcdefghijklmnopqrstuvwxyz0123\n", first);
  db.close();
  const ts = await runCli("ts", ["schedule", "logs", "1"], { cwd: app("ts") });
  check("the reference has no `schedule logs`", ts.exitCode !== 0 && /unknown command 'logs'/.test(ts.stderr), ts);
  const help = await runCli("rs", ["schedule", "logs", "--help"], { cwd: app("rs") });
  check("`schedule logs --help` lists --run, --live and --limit", help.exitCode === 0 && ["--run <runId>", "--live", "--limit <n>"].every((o) => help.stdout.includes(o)), help);
  const one = await runCli("rs", ["schedule", "logs", "1", "--run", String(first)], { cwd: app("rs") });
  check(
    "`schedule logs --run` prints that run's output with the token masked",
    one.exitCode === 0 && one.stdout.includes("\n#" + first + " ") && one.stdout.includes("  checked 4 feeds\n") &&
      one.stdout.includes("Authorization: [REDACTED]") && !one.rawStdout.includes("sk-ant-") && !one.stdout.includes("Live log"),
    one,
  );
  const recent = await runCli("rs", ["schedule", "logs", "1", "--limit", "2"], { cwd: app("rs") });
  check("`schedule logs --limit 2` shows two runs", recent.exitCode === 0 && (recent.stdout.match(/^#\d+ /gm) ?? []).length === 2, recent);
  const missing = await runCli("rs", ["schedule", "logs", "1", "--run", "999999"], { cwd: app("rs") });
  check("`schedule logs --run` of another run says so", missing.exitCode === 1 && missing.stderr.includes("Run #999999 of schedule #1 not found"), missing);
  const live = await runCli("rs", ["schedule", "logs", "1", "--live"], { cwd: app("rs") });
  check("`schedule logs --live` with no PPM running says to start it", live.exitCode === 1 && live.stderr.includes("ppm start"), live);
}
await same("runs --limit 0 reads as 20", ["schedule", "runs", "1", "--limit", "0"]);
await same("runs --limit abc reads as 20", ["schedule", "runs", "1", "--limit", "abc"]);
await same("runs --limit -1 is every run", ["schedule", "runs", "1", "--limit", "-1"]);
// Number(text) and SQLite's binding of the result: a limit that is infinite, fractional or past
// int64 is a "datatype mismatch" the reference lets escape; any whole number inside int64 is a limit.
for (const limit of ["1e999", "-1e999", "Infinity", "-Infinity", "9223372036854775808", "-9223372036854775809", "1.5", "-9223372036854775808", "0x10000000000000000"]) {
  await escapes("runs --limit " + JSON.stringify(limit), ["schedule", "runs", "1", "--limit", limit], "datatype mismatch");
}
for (const limit of ["0x10", "1e18", "9223372036854774784", " 2 ", "1e1", "0b11", "-9223372036854774784"]) {
  await same("runs --limit " + JSON.stringify(limit), ["schedule", "runs", "1", "--limit", limit]);
}
// Ids: any whole number inside int64 can name a row, even past 2^53; a number that rounds to one does too.
for (const id of ["9007199254740992", "9007199254740993", "9.007199254740992e15", "9007199254740992.0", "9007199254740994", "1e999", "9223372036854775808", "-0", "0x1"]) {
  await same("runs of id " + JSON.stringify(id), ["schedule", "runs", id]);
}
for (const side of SIDES) {
  const dbFile = readdirSync(HOMES[side]).find((f) => /^ppm(-rs)?\.db$/.test(f));
  const db = new Database(join(HOMES[side], dbFile));
  db.prepare("DELETE FROM schedule_runs WHERE schedule_id = ?").run(9007199254740992n);
  db.prepare("DELETE FROM schedules WHERE id = ?").run(9007199254740992n);
  db.close();
}
await same("runs of a schedule with no runs", ["schedule", "runs", ids.later]);
await same("runs of a schedule that is not there", ["schedule", "runs", "99"]);
await same("runs of 1.5", ["schedule", "runs", "1.5"]);

await same("edit with nothing to change", ["schedule", "edit", "1"]);
await same("edit the name", ["schedule", "edit", "1", "--name", "daily report"]);
await same("edit the cron", ["schedule", "edit", "1", "--cron", "15 8 * * *"]);
await same("edit with a cron that is not one", ["schedule", "edit", "1", "--cron", "bogus"]);
await same("edit the project to one that is not there", ["schedule", "edit", "1", "--project", "nope"]);
await same("edit the prompt and the limits", ["schedule", "edit", "1", "--prompt", "new words", "--max-turns", "9", "--timeout", "120000"]);
// Reference quirk: written directly, TS hands the route's rules a NaN and refuses it; sent to a
// server it is JSON null, which clears the limit (documented in docs/deviations.md). Rust always
// sends null. The live server case is compared below.
{
  const nan = await both(["schedule", "edit", "1", "--max-turns", "abc"]);
  check(
    "TS refuses a NaN limit written directly, RS clears it",
    nan.ts.exitCode === 1 && nan.ts.stderr.includes("maxTurns must be a whole number of at least 1") &&
      nan.rs.exitCode === 0 && nan.rs.stdout.includes("Schedule #1 updated"),
    nan,
  );
}
await same("edit a script from a file", ["schedule", "edit", ids.ticker, "--script", "tick.mjs"]);
await same("edit a script that cannot be read", ["schedule", "edit", ids.ticker, "--script", "missing.mjs"]);
await same("edit a tick script's mode", ["schedule", "edit", ids.ticker, "--mode", "always-on"]);
await same("edit an empty name", ["schedule", "edit", "1", "--name", ""]);
await same("list after the edits", ["schedule", "list"]);

await same("disable", ["schedule", "disable", "1"]);
await same("list after disable", ["schedule", "list"]);
await same("enable", ["schedule", "enable", "1"]);
await same("enable what is already on", ["schedule", "enable", "1"]);
await same("enable a name that is not a number", ["schedule", "enable", "abc"]);
await same("disable 1.0 (a whole number)", ["schedule", "disable", "1.0"]);
await same("list after enable", ["schedule", "list"]);

await same("run-now (offline) needs the server", ["schedule", "run-now", "1"]);

// rm asks first; what it writes while waiting for the answer is the prompt library's own bytes.
await same("rm: input ends before an answer", ["schedule", "rm", ids.later], { raw: true });
await same("rm: n", ["schedule", "rm", ids.later], { stdin: "n\n", raw: true });
await same("rm: no", ["schedule", "rm", ids.later], { stdin: "no\n", raw: true });
await same("list after the answers that kept it", ["schedule", "list"]);
const deleted = await same("rm: y", ["schedule", "rm", ids.later], { stdin: "y\n", raw: true });
check("rm: y really deleted it", deleted.rs.stdout.endsWith(`Schedule #${ids.later} deleted\n`), deleted.rs);
await same("rm: Enter is yes", ["schedule", "rm", ids.forever], { stdin: "\n", raw: true });
await same("rm: any other text is yes", ["schedule", "rm", ids.bypath], { stdin: "maybe\n", raw: true });
await same("rm --yes", ["schedule", "rm", ids.ticker, "--yes"]);
await same("rm -y of what is gone", ["schedule", "rm", ids.ticker, "-y"]);
await same("list after rm", ["schedule", "list"]);

// =========================================================================
// 5. Live servers
// =========================================================================
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => (await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`)).ok);
    check(`${side}: live server started on ${PORTS[side]}`, Boolean(ready));
  }

  await same("list (live)", ["schedule", "list"]);
  const liveDaily = await same("add a prompt schedule (live)", ["schedule", "add", "--name", "live daily", "--project", "app", "--cron", CRON, "--prompt", "hello"]);
  const liveTicker = await same("add a tick script (live)", ["schedule", "add", "--name", "live ticker", "--project", "app", "--script", "tick.mjs", "--cron", "0 */3 * * *"]);
  await same("add --session for a chat that is not there (live)", ["schedule", "add", "--session", "abcdefgh", "--prompt", "p", "--cron", CRON]);
  await same("add with a cron that is not one (live)", ["schedule", "add", "--name", "n", "--project", "app", "--prompt", "p", "--cron", "bogus"]);
  const dailyId = /#(\d+)/.exec(liveDaily.rs.stdout)?.[1];
  const tickerId = /#(\d+)/.exec(liveTicker.rs.stdout)?.[1];
  check("the live adds made schedules", Boolean(dailyId) && Boolean(tickerId) && liveTicker.rs.stdout.includes("(tick,"), { liveDaily: liveDaily.rs, liveTicker: liveTicker.rs });
  await same("list (live) after adds", ["schedule", "list"]);
  await same("edit (live)", ["schedule", "edit", dailyId, "--name", "live daily 2", "--max-turns", "4"]);
  await same("edit --max-turns that is not a number (live)", ["schedule", "edit", dailyId, "--max-turns", "abc"]);
  await same("disable (live)", ["schedule", "disable", dailyId]);
  await same("enable (live)", ["schedule", "enable", dailyId]);
  await same("runs (live)", ["schedule", "runs", dailyId]);
  await same("run-now of a schedule that is not there (live)", ["schedule", "run-now", "99"]);
  const fired = await same("run-now of a tick script (live)", ["schedule", "run-now", tickerId]);
  check("run-now said what it started", fired.rs.stdout.includes(`Schedule #${tickerId} tick started`) || fired.rs.stdout.includes("started"), fired.rs);

  // A template with inputs, imported, exported, and its state.
  await same("import without --trust", ["schedule", "import", "t.ppm-schedule.json", "--project", "app"]);
  await same("import with a project that is not there", ["schedule", "import", "t.ppm-schedule.json", "--project", "nope", "--trust"]);
  await same("import a file that is not JSON", ["schedule", "import", "bad.json", "--project", "app", "--trust"]);
  await same("import a JSON that is not a template", ["schedule", "import", "other.json", "--project", "app", "--trust"]);
  await same("import --set of an input that is not there", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "zzz=1"]);
  await same("import --set of a secret", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "token=x"]);
  await same("import --set that is not a number", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "interval=abc"]);
  await same("import --set that is not a boolean", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "loud=maybe"]);
  await same("import --set without a key", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "=1"]);
  await same("import --secret of a plain input", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--secret", "interval=1"]);
  await same("import --secret from a file that is not there", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--secret", "token=@nope.txt"]);
  const toFill = await same("import with inputs still to fill", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--trust"]);
  check("the import named what is left to fill", toFill.rs.stdout.includes("Fill in interval, token before turning it on"), toFill.rs);
  const filled = await same("import with everything filled", [
    "schedule", "import", "t.ppm-schedule.json", "--project", "app", "--trust",
    "--set", "interval=5", "--set", "loud=yes", "--secret", "token=@secret.txt",
  ]);
  const importedId = /#(\d+)/.exec(filled.rs.stdout)?.[1];
  check("the filled import says how to turn it on", Boolean(importedId) && filled.rs.stdout.includes(`Turn it on with: ppm schedule enable ${importedId}`), filled.rs);
  const prompted = await same("import a prompt template", ["schedule", "import", "prompt.json", "--project", "app", "--trust"]);
  const promptedId = /#(\d+)/.exec(prompted.rs.stdout)?.[1];
  // A number input is any finite Number(text): past int64 and past 64 bits it is still one, and a
  // literal beyond 53 bits is rounded to the nearest double.
  for (const value of ["0x10000000000000000", "0o2000000000000000000000", "0b1" + "0".repeat(64), "0x10000000000000801", "0x10000000000001800", "18446744073709551616", "1e21"]) {
    const big = await same("import --set interval=" + value, [
      "schedule", "import", "t.ppm-schedule.json", "--project", "app", "--trust",
      "--set", "interval=" + value, "--set", "loud=yes", "--secret", "token=@secret.txt",
    ]);
    const bigId = /#(\d+)/.exec(big.rs.stdout)?.[1];
    check("the import of " + value + " made a schedule", Boolean(bigId) && big.rs.exitCode === 0, big);
    const bigOut = await same("export of the schedule imported with interval=" + value, ["schedule", "export", bigId]);
    const want = value === "1e21" ? "1e+21" : value === "0x10000000000000801" ? "18446744073709556000" : value === "0x10000000000001800" ? "18446744073709560000" : "18446744073709552000";
    check("the export holds " + want + " for " + value, bigOut.rs.stdout.includes('"default": ' + want), bigOut.rs);
  }
  // Bun reads a literal past 2^53 by adding digits from the back, each addition rounded, which is not
  // the nearest double of the whole number: one below the tie that would round up to 2^1024 is
  // Infinity there (hex, octal and binary alike), so the template refuses it. A battery of long
  // literals of every radix pins the rest of that arithmetic against the real thing.
  {
    const x = (1n << 1024n) - (1n << 970n) - 1n;
    const literals = [];
    // f64::MAX itself is a number, one above it too, and the integer just below the tie to 2^1024 is
    // not (Bun adds the digits up from the back and lands on the tie): the same in every radix.
    const max = ((1n << 53n) - 1n) << 971n;
    for (const above of [0n, 1n, 1n << 969n, x - max, 1n << 970n]) {
      for (const [prefix, radix] of [["0x", 16], ["0o", 8], ["0b", 2]]) literals.push(prefix + (max + above).toString(radix));
    }
    let seed = 12345n;
    const next = () => (seed = (seed * 6364136223846793005n + 1442695040888963407n) & ((1n << 64n) - 1n));
    for (const [prefix, radix, digitCounts] of [["0x", 16, [14, 17, 20, 40]], ["0o", 8, [19, 22, 30, 60]], ["0b", 2, [54, 60, 70, 130]]]) {
      for (const count of digitCounts) {
        let text = "1";
        while (text.length < count) text += (next() >> 20n).toString(radix).slice(0, count - text.length);
        literals.push(prefix + text);
      }
    }
    for (const literal of literals) {
      const r = await same("import --set interval=" + literal.slice(0, 40) + " (" + literal.length + " chars)", [
        "schedule", "import", "t.ppm-schedule.json", "--project", "app", "--trust",
        "--set", "interval=" + literal, "--set", "loud=yes", "--secret", "token=@secret.txt",
      ]);
      const id = /#(\d+)/.exec(r.rs.stdout)?.[1];
      if (id) await same("export of interval=" + literal.slice(0, 40) + " (" + literal.length + " chars)", ["schedule", "export", id]);
    }
    check("the cases above include the integer just below the tie", literals.some((l) => l.startsWith("0x" + x.toString(16).slice(0, 20))), literals.length);
  }
  await same("import --set interval=0x" + "f".repeat(256) + " is not finite", [
    "schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "interval=0x" + "f".repeat(256),
  ]);
  await same("import --set interval=0x+10 is not a number", ["schedule", "import", "t.ppm-schedule.json", "--project", "app", "--set", "interval=0x+10"]);
  await same("list (live) after imports", ["schedule", "list"]);
  const exported = await same("export to standard output", ["schedule", "export", importedId]);
  check(
    "the export is the template: inputs, defaults, no secret value",
    exported.rs.stdout.includes('"ppmScheduleTemplate": 1') && exported.rs.stdout.includes('"default": 5') && exported.rs.stdout.includes('"default": true') &&
      !exported.rs.stdout.includes("from-a-file") && exported.rs.stderr.includes("Secrets were left out"),
    exported.rs,
  );
  await same("export a prompt schedule", ["schedule", "export", promptedId]);
  await same("export a schedule that is not there", ["schedule", "export", "99"]);
  for (const side of SIDES) {
    const file = join(out(side), "exported.ppm-schedule.json");
    const res = await runCli(side, ["schedule", "export", importedId, "-o", file], { cwd: app(side) });
    check(`${side}: export -o wrote the template and said so`, res.exitCode === 0 && res.stderr.includes("✓ Wrote <OUT>/exported.ppm-schedule.json") && existsSync(file), res);
    globalThis[`__${side}Export`] = [res.stdout, res.stderr, readFileSync(file, "utf8")];
  }
  check("TS == RS: export -o stdout, stderr and file", JSON.stringify(globalThis.__tsExport) === JSON.stringify(globalThis.__rsExport), { ts: globalThis.__tsExport, rs: globalThis.__rsExport });

  const noState = await same("state of a schedule with none", ["schedule", "state", importedId]);
  check("state says there is none", noState.rs.stdout.includes("No state."), noState.rs);
  await same("state of a schedule that is not there", ["schedule", "state", "99"]);
  await same("set-state from a file that is not JSON", ["schedule", "set-state", importedId, "bad.json"]);
  await same("set-state from a file that is not there", ["schedule", "set-state", importedId, "nope.json"]);
  const stored = await same("set-state", ["schedule", "set-state", importedId, "state.json"]);
  check("set-state replaced it", stored.rs.stdout.includes(`State of schedule #${importedId} replaced`), stored.rs);
  const read = await same("state after set-state", ["schedule", "state", importedId]);
  check("state prints what was stored", read.rs.stdout.includes('"count"') && read.rs.stdout.includes("3"), read.rs);
  await same("set-state of a schedule that is not there", ["schedule", "set-state", "99", "state.json"]);
  await same("owners --dry-run", ["schedule", "owners", "--dry-run"]);
  await same("owners", ["schedule", "owners"]);

  await same("rm --yes (live)", ["schedule", "rm", dailyId, "--yes"]);
  await same("rm of what is gone (live)", ["schedule", "rm", dailyId, "--yes"]);
  await same("rm: y (live)", ["schedule", "rm", tickerId], { stdin: "y\n", raw: true });
  await same("list (live) at the end", ["schedule", "list"]);
} finally {
  for (const side of SIDES) servers[side]?.kill();
  await Promise.all(SIDES.map((side) => servers[side]?.exited));
}

console.log(`p15-cli-schedule: ${passed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
