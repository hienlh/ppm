// Paired TS (b22b8718) == Rust contract for p15-cli Slice (c) families `manager`, `design`, `spec`
// (and the Commander help / usage-error pages of `tags`). Each case runs the same argv on both
// CLIs and compares exit code, stdout and stderr after normalizing what must differ (home dirs,
// db file names, ports, timestamps, byte counts). Cases run with no server (offline direct mode,
// server-only refusals) and against a live server of each side.
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { dropRustOnlyHelp } from "./rust-only-help.mjs";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8529),
  rs: Number(process.env.PPM_RS_PORT || 8527),
};
const FAKE_MCP_PORT = Number(process.env.PPM_FAKE_MCP_PORT || 8531);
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

function norm(side, s) {
  let t = String(s ?? "").replace(ANSI_RE, "");
  // `ppm spec reset` is Rust-only (ppm/102, docs/deviations.md): its help line is checked one-sided below.
  if (side === "rs") t = dropRustOnlyHelp(t, "spec");
  return t
    // TS prints its logger's `[db] …` / `[config] …` lines on stderr while it opens or creates the
    // database; the Rust CLI reads read-only and logs nothing (approved in slice (a)).
    .split("\n")
    .filter((line) => !/^\[(db|config)\] /.test(line))
    .join("\n")
    .replaceAll(HOMES[side], "<HOME>")
    .replaceAll(work(side), "<WORK>")
    .replaceAll(out(side), "<OUT>")
    .replace(/ppm-rs\.db|ppm\.db/g, "<DB>")
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<PORT>")
    .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<TIME>")
    .replace(/\(\d+ bytes\)/g, "(<N> bytes)");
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

async function runCli(side, args, { env = {}, cwd = "/oracle" } = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    cwd,
    env: baseEnv(env),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout: norm(side, stdout), stderr: norm(side, stderr), rawStdout: stdout };
}

/** Same argv on both sides; `args` may be a function of the side. */
async function both(args, opts = {}) {
  const res = {};
  for (const side of SIDES) {
    const a = typeof args === "function" ? args(side) : args;
    const o = typeof opts === "function" ? opts(side) : opts;
    res[side] = await runCli(side, a, { cwd: app(side), ...o });
  }
  return res;
}

/** Runs both and requires identical exit code, stdout and stderr (normalized). */
async function same(label, args, opts = {}) {
  const r = await both(args, opts);
  check(
    `TS == RS: ${label}`,
    r.ts.exitCode === r.rs.exitCode && r.ts.stdout === r.rs.stdout && r.ts.stderr === r.rs.stderr,
    { ts: { ...r.ts, rawStdout: undefined }, rs: { ...r.rs, rawStdout: undefined } },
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
  mkdirSync(join(app(side), "nested"), { recursive: true });
  mkdirSync(out(side), { recursive: true });
}
mkdirSync("/scratch/work/outside", { recursive: true });

// =========================================================================
// 1. Commander help pages and usage errors (no database, no server)
// =========================================================================
for (const argv of [
  ["manager"],
  ["manager", "--help"],
  ["manager", "list", "--help"],
  ["manager", "assign", "--help"],
  ["manager", "unassign", "-h"],
  ["manager", "help", "assign"],
  ["manager", "lst"],
  ["manager", "list", "--jsno"],
  ["manager", "list", "extra"],
  ["manager", "assign"],
  ["manager", "assign", "a", "b"],
  ["manager", "unassign", "x"],
  ["design"],
  ["design", "--help"],
  ["design", "list", "--help"],
  ["design", "create", "--help"],
  ["design", "delete", "-h"],
  ["design", "export", "--help"],
  ["design", "creat", "x"],
  ["design", "create"],
  ["design", "create", "a", "b"],
  ["design", "list", "--josn"],
  ["design", "export", "slug"],
  ["design", "export", "slug", "--zip", "-o"],
  ["design", "rename", "only-slug"],
  ["spec"],
  ["spec", "--help"],
  ["spec", "list", "--help"],
  ["spec", "new", "--help"],
  ["spec", "call", "--help"],
  ["spec", "lst"],
  ["spec", "new"],
  ["spec", "status"],
  ["spec", "approve", "slug"],
  ["spec", "checks", "slug"],
  ["spec", "new", "t", "--kind"],
  ["spec", "list", "--projct", "x"],
  ["spec", "call"],
  ["spec", "call", "a", "b", "c"],
  ["tags"],
  ["tags", "--help"],
  ["tags", "add", "--help"],
  ["tags", "rename", "--help"],
  ["tags", "lst"],
  ["tags", "add"],
  ["tags", "rename", "one"],
  ["tags", "add", "a", "b"],
  ["tags", "list", "--jsno"],
  ["tags", "add", "x", "--colour", "#fff"],
]) {
  await same(`\`ppm ${argv.join(" ")}\` (help / usage error)`, argv);
}

// =========================================================================
// 2. No DB yet: server-only refusals, project resolution errors, AI-chat refusals
// =========================================================================
await same("manager list with no PPM running is server-only", ["manager", "list"]);
await same("manager list --json with no PPM running", ["manager", "list", "--json"]);
await same("manager unassign -p nope: unknown project", ["manager", "unassign", "-p", "nope"]);
await same("manager assign unknown chat -p nope", ["manager", "assign", "deadbeef", "-p", "nope"]);
await same("design list -p nope: unknown project", ["design", "list", "-p", "nope"]);
await same("design list outside a project", ["design", "list"], { cwd: "/scratch/work/outside" });
await same("spec list -p nope: unknown project", ["spec", "list", "--project", "nope"]);
await same("spec list outside a project", ["spec", "list"], { cwd: "/scratch/work/outside" });
await same("spec new outside a project", ["spec", "new", "A thing"], { cwd: "/scratch/work/outside" });
for (const argv of [
  ["manager", "assign", "deadbeef"],
  ["manager", "unassign"],
  ["spec", "approve", "s", "requirements"],
  ["spec", "checks", "s", "thorough"],
]) {
  await same(`AI chat refuses \`ppm ${argv.join(" ")}\``, argv, { env: { PPM_AI_CHAT: "1" } });
}
await same("spec call without the chat's environment", ["spec", "call", "spec_status"]);
await same("spec call with only a token", ["spec", "call", "spec_status"], {
  env: { PPM_SPEC_TOKEN: "t" },
});
await same("spec call with only a URL", ["spec", "call", "spec_status"], {
  env: { PPM_SPEC_URL: "http://127.0.0.1:1/api/specs-mcp" },
});
await same("spec call with arguments that are not JSON", ["spec", "call", "task_start", "{nope"], {
  env: { PPM_SPEC_URL: "http://127.0.0.1:1/api/specs-mcp", PPM_SPEC_TOKEN: "t" },
});

// Register one project per side, in its own folder, so design / spec files never collide.
for (const side of SIDES) {
  const added = await runCli(side, ["projects", "add", app(side), "-n", "app"], { cwd: "/oracle" });
  check(`${side}: projects add app`, added.exitCode === 0, added);
}

// =========================================================================
// 3. Offline mode (no PPM running): design runs the routes in-process, spec and manager are server-only
// =========================================================================
await same("manager list (db present, no server)", ["manager", "list"]);
await same("manager unassign (db present, no server)", ["manager", "unassign"]);
await same("manager assign unknown chat id", ["manager", "assign", "deadbeef"]);
await same("spec list (no server)", ["spec", "list"]);
await same("spec new (no server)", ["spec", "new", "Offline spec"]);
await same("spec status (no server)", ["spec", "status", "nothing"]);

// `ppm spec reset` is Rust-only (ppm/102, docs/deviations.md): offline checks before live servers start.
{
  const ts = await runCli("ts", ["spec", "reset", "nothing", "1"], { cwd: app("ts") });
  check("the reference has no `spec reset`", ts.exitCode !== 0 && /unknown command 'reset'/.test(ts.stderr), ts);
  const groupHelp = await runCli("rs", ["spec", "--help"], { cwd: app("rs") });
  check(
    "rs `spec --help` lists reset",
    groupHelp.exitCode === 0 && groupHelp.rawStdout.includes("  reset [options] <slug> <task-id>  Put one task back to not started\n"),
    groupHelp,
  );
  const help = await runCli("rs", ["spec", "reset", "--help"], { cwd: app("rs") });
  check(
    "rs `spec reset --help` documents <slug>, <task-id> and --project",
    help.exitCode === 0 &&
      help.stdout.includes("Usage: ppm spec reset [options] <slug> <task-id>") &&
      help.stdout.includes("--project <name>"),
    help,
  );
  const missingTask = await runCli("rs", ["spec", "reset", "nothing"], { cwd: app("rs") });
  check("rs `spec reset <slug>` requires <task-id>", missingTask.exitCode === 1 && missingTask.stderr.includes("missing required argument 'task-id'"), missingTask);
  const offline = await runCli("rs", ["spec", "reset", "nothing", "1"], { cwd: app("rs") });
  check("rs `spec reset` (no server) is server-only", offline.exitCode === 1 && offline.stderr.includes("✗ No PPM is running on <DB>"), offline);
  const badProj = await runCli("rs", ["spec", "reset", "nothing", "1", "--project", "nope"], { cwd: app("rs") });
  check("rs `spec reset --project nope` fails", badProj.exitCode === 1 && badProj.stderr.includes('✗ No project "nope"'), badProj);
  const outside = await runCli("rs", ["spec", "reset", "nothing", "1"], { cwd: "/scratch/work/outside" });
  check("rs `spec reset` outside a project fails", outside.exitCode === 1 && outside.stderr.includes("✗ Not inside a PPM project; pass --project <name>."), outside);
}

await same("design list on a fresh project (offline)", ["design", "list"]);
await same("design list --json on a fresh project (offline)", ["design", "list", "--json"]);
const created = await same("design create (offline)", ["design", "create", "Landing page"]);
await same("design create --kind slides --system x --json", ["design", "create", "Deck", "--kind", "slides", "--json"]);
await same("design list after creates (offline)", ["design", "list"]);
const slugOf = (res) => /Design (\S+) created/.exec(res.stdout)?.[1];
const slug = slugOf(created.ts);
check("design create printed a slug on both sides", Boolean(slug) && slug === slugOf(created.rs), {
  ts: created.ts.stdout,
  rs: created.rs.stdout,
});
await same("design rename", ["design", "rename", slug, "Home page"]);
await same("design rename --json", ["design", "rename", slug, "Home", "--json"]);
await same("design rename unknown slug", ["design", "rename", "no-such", "x"]);
await same("design history (offline)", ["design", "history", slug]);
await same("design history --json shape", ["design", "history", slug, "--json"]);
await same("design history of an unknown design", ["design", "history", "no-such"]);
await same("design restore unknown snapshot", ["design", "restore", slug, "20200101-000000"]);
// Reference bug: with no server, the TS CLI's in-process GET fails with `Cannot access
// 'projectScopedRouter' before initialization.` (documented in docs/deviations.md). Rust runs the
// route; the same preview against a live server is compared below.
{
  const preview = await both(["design", "delete", slug]);
  check(
    "TS bug / RS works: design delete preview offline",
    preview.ts.stderr.includes("projectScopedRouter") &&
      preview.rs.exitCode === 0 &&
      preview.rs.stdout.includes(`Would delete design ${slug} "Home": the folder designs/${slug}/ and 0 history snapshots.`) &&
      preview.rs.stdout.includes("Nothing was deleted. Run again with --yes to delete it."),
    preview,
  );
  const unknown = await both(["design", "delete", "no-such"]);
  check(
    "TS bug / RS works: design delete unknown preview offline",
    unknown.ts.stderr.includes("projectScopedRouter") &&
      unknown.rs.exitCode === 1 &&
      unknown.rs.stderr === "Error: Design not found: no-such\n",
    unknown,
  );
}
await same("design export needs one of --zip / --html", ["design", "export", slug, "-o", "/scratch/out/x"]);
await same("design export with both --zip and --html", ["design", "export", slug, "--zip", "--html", "-o", "/scratch/out/x"]);
for (const side of SIDES) {
  const html = await runCli(side, ["design", "export", slug, "--html", "-o", join(out(side), "page.html")], { cwd: app(side) });
  const zip = await runCli(side, ["design", "export", slug, "--zip", "-o", join(out(side), "sub", "page.zip"), "--json"], { cwd: app(side) });
  const htmlFile = join(out(side), "page.html");
  const zipFile = join(out(side), "sub", "page.zip");
  check(`${side}: design export --html saved a file`, html.exitCode === 0 && existsSync(htmlFile), html);
  // Reference bug: offline, the TS `--zip` export exits 0 with no file and no output (the live
  // server case is compared below).
  if (side === "ts") {
    check("ts: offline design export --zip writes nothing (reference bug)", zip.exitCode === 0 && zip.rawStdout === "" && !existsSync(zipFile), zip);
  } else check(
    `${side}: design export --zip saved a zip and printed {file, bytes, warnings}`,
    zip.exitCode === 0 &&
      existsSync(zipFile) &&
      readFileSync(zipFile).subarray(0, 2).toString() === "PK" &&
      (() => {
        const j = JSON.parse(zip.rawStdout);
        return Object.keys(j).join(",") === "file,bytes,warnings" && j.bytes === statSync(zipFile).size && j.warnings === 0;
      })(),
    zip,
  );
  if (side === "ts") globalThis.__tsHtml = [html.stdout, readFileSync(htmlFile, "utf8")];
  else globalThis.__rsHtml = [html.stdout, readFileSync(htmlFile, "utf8")];
}
check(
  "TS == RS: design export --html message and file contents",
  globalThis.__tsHtml[0] === globalThis.__rsHtml[0] && globalThis.__tsHtml[1] === globalThis.__rsHtml[1],
  { ts: globalThis.__tsHtml[0], rs: globalThis.__rsHtml[0] },
);
await same("design delete --yes", ["design", "delete", slug, "--yes"]);
await same("design delete --yes unknown", ["design", "delete", slug, "-y"]);
await same("design list after delete", ["design", "list", "--json"]);

// =========================================================================
// 4. spec call against a fake MCP endpoint (both sides talk to the same server)
// =========================================================================
let fakeMode = "ok";
const fake = Bun.serve({
  port: FAKE_MCP_PORT,
  hostname: "127.0.0.1",
  async fetch(req) {
    const body = await req.json().catch(() => null);
    const auth = req.headers.get("authorization");
    const tool = body?.params?.name;
    const args = JSON.stringify(body?.params?.arguments);
    if (fakeMode === "ok") {
      return Response.json({
        jsonrpc: "2.0",
        id: 1,
        result: { content: [{ type: "text", text: `tool=${tool} args=${args} auth=${auth}` }, { type: "text", text: "second" }] },
      });
    }
    if (fakeMode === "tool-error") {
      return Response.json({ jsonrpc: "2.0", id: 1, result: { isError: true, content: [{ type: "text", text: "that failed" }] } });
    }
    if (fakeMode === "rpc-error") return Response.json({ jsonrpc: "2.0", id: 1, error: { code: -32000, message: "no such tool" } });
    if (fakeMode === "empty") return Response.json({ jsonrpc: "2.0", id: 1, result: {} });
    // An answer that parses as JSON but is falsy is "no body" to the reference (`HTTP <status>`).
    const rawBodies = { "null-body": "null", "false-body": "false", "zero-body": "0", "empty-string-body": '""', "string-body": '"hello"', "array-body": "[]" };
    if (fakeMode in rawBodies) return new Response(rawBodies[fakeMode], { headers: { "Content-Type": "application/json" } });
    const contents = {
      "null-text": [{ type: "text", text: null }, { type: "text", text: "ok" }],
      "missing-text": [{ type: "text" }, { type: "text", text: "ok" }],
      "number-text": [{ type: "text", text: 5 }, { type: "text", text: 0 }, { type: "text", text: false }],
    };
    if (fakeMode in contents) return Response.json({ jsonrpc: "2.0", id: 1, result: { content: contents[fakeMode] } });
    if (fakeMode === "string-error") return Response.json({ jsonrpc: "2.0", id: 1, error: "plain" });
    if (fakeMode === "null-text-error") return Response.json({ jsonrpc: "2.0", id: 1, result: { isError: true, content: [{ text: null }] } });
    return new Response("<html>boom</html>", { status: 502 });
  },
});
try {
  const env = { PPM_SPEC_URL: `http://127.0.0.1:${FAKE_MCP_PORT}/api/specs-mcp`, PPM_SPEC_TOKEN: "tok-123" };
  for (const mode of [
    "ok", "tool-error", "rpc-error", "empty", "not-json",
    "null-body", "false-body", "zero-body", "empty-string-body", "string-body", "array-body",
    "null-text", "missing-text", "number-text", "string-error", "null-text-error",
  ]) {
    fakeMode = mode;
    await same(`spec call, endpoint answers "${mode}"`, ["spec", "call", "task_done", '{"task":"1"}'], { env });
  }
  fakeMode = "ok";
  await same("spec call without arguments", ["spec", "call", "spec_status"], { env });
} finally {
  fake.stop(true);
}

// =========================================================================
// 5. Live servers: design, spec and manager through the running PPM
// =========================================================================
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => (await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`)).ok);
    check(`${side}: live server started on ${PORTS[side]}`, Boolean(ready));
  }

  await same("manager list (live, none yet)", ["manager", "list"]);
  await same("manager list --json (live, none yet)", ["manager", "list", "--json"]);
  await same("manager unassign (live, nothing to remove)", ["manager", "unassign"]);
  await same("manager unassign -p app", ["manager", "unassign", "-p", "app"]);
  await same("manager assign unknown chat (live)", ["manager", "assign", "deadbeef", "-p", "app"]);

  await same("design list (live)", ["design", "list"]);
  const liveCreated = await same("design create (live)", ["design", "create", "Live page"]);
  const liveSlug = slugOf(liveCreated.ts);
  await same("design list (live) after create", ["design", "list"]);
  await same("design rename (live)", ["design", "rename", liveSlug, "Live home"]);
  await same("design history (live)", ["design", "history", liveSlug]);
  await same("design history of an unknown design (live)", ["design", "history", "no-such"]);
  for (const side of SIDES) {
    const zipFile = join(out(side), "live.zip");
    const res = await runCli(side, ["design", "export", liveSlug, "--zip", "-o", zipFile, "--json"], { cwd: app(side) });
    check(
      `${side}: design export --zip (live) saved a zip and printed {file, bytes, warnings}`,
      res.exitCode === 0 &&
        existsSync(zipFile) &&
        readFileSync(zipFile).subarray(0, 2).toString() === "PK" &&
        (() => {
          const j = JSON.parse(res.rawStdout);
          return Object.keys(j).join(",") === "file,bytes,warnings" && j.bytes === statSync(zipFile).size && j.warnings === 0;
        })(),
      res,
    );
  }
  await same("design delete preview (live)", ["design", "delete", liveSlug]);
  await same("design delete --yes (live)", ["design", "delete", liveSlug, "--yes"]);
  await same("design list --json (live) after delete", ["design", "list", "--json"]);

  const created1 = await same("spec new (live)", ["spec", "new", "Add dark mode"]);
  await same("spec new --kind bugfix --checks thorough --design-first", [
    "spec", "new", "Fix the crash", "--kind", "bugfix", "--checks", "thorough", "--design-first",
  ]);
  await same("spec new with an unusable kind", ["spec", "new", "Odd", "--kind", "weird"]);
  await same("spec list (live)", ["spec", "list"]);
  await same("spec list --project app (from elsewhere)", ["spec", "list", "--project", "app"], { cwd: "/scratch/work/outside" });
  const specSlug = /specs\/([^/\s]+)\/?/.exec(created1.ts.stdout)?.[1] ?? "add-dark-mode";
  await same("spec status (live)", ["spec", "status", specSlug]);
  await same("spec status of an unknown spec", ["spec", "status", "nope"]);
  await same("spec checks thorough", ["spec", "checks", specSlug, "thorough"]);
  await same("spec checks invalid level", ["spec", "checks", specSlug, "extreme"]);
  await same("spec approve a phase nothing was submitted for", ["spec", "approve", specSlug, "requirements"]);
  await same("spec approve unknown phase --quiet", ["spec", "approve", specSlug, "nope", "--quiet"]);
  await same("spec run with nothing to run", ["spec", "run", specSlug]);
  await same("spec stop with no run", ["spec", "stop", specSlug]);

  // `ppm spec reset` live (Rust-only, ppm/102, docs/deviations.md).
  {
    const quickRes = await runCli("rs", ["spec", "new", "Reset me", "--kind", "quick"], { cwd: app("rs") });
    check("rs: spec new --kind quick for reset test", quickRes.exitCode === 0, quickRes);
    const resetSlug = /specs\/([^/\s]+)\/?/.exec(quickRes.stdout)?.[1] ?? "reset-me";
    const hash = new Bun.CryptoHasher("sha256").update(app("rs")).digest("hex").slice(0, 16);
    const stateFile = join(HOMES.rs, "specs", hash, `${resetSlug}.json`);
    const st = JSON.parse(readFileSync(stateFile, "utf8"));
    st.tasks["1"] = { status: "running" };
    writeFileSync(stateFile, JSON.stringify(st));

    const before = await runCli("rs", ["spec", "status", resetSlug], { cwd: app("rs") });
    check("rs: spec status shows task 1 running before reset", before.exitCode === 0 && before.stdout.includes("[~]"), before);

    const badAlpha = await runCli("rs", ["spec", "reset", resetSlug, "bad"], { cwd: app("rs") });
    check("rs: spec reset rejects non-numeric task-id", badAlpha.exitCode === 1 && badAlpha.stderr.includes("✗ Unknown task"), badAlpha);
    const badNum = await runCli("rs", ["spec", "reset", resetSlug, "99"], { cwd: app("rs") });
    check("rs: spec reset rejects missing numeric task-id", badNum.exitCode === 1 && badNum.stderr.includes("✗ Unknown task: 99"), badNum);
    const badEmpty = await runCli("rs", ["spec", "reset", resetSlug, ""], { cwd: app("rs") });
    check("rs: spec reset rejects empty task-id", badEmpty.exitCode === 1 && badEmpty.stderr.includes("✗ Unknown task"), badEmpty);
    const badSpec = await runCli("rs", ["spec", "reset", "nope", "1"], { cwd: app("rs") });
    check("rs: spec reset rejects unknown spec", badSpec.exitCode === 1 && badSpec.stderr.includes("✗ Spec not found: nope"), badSpec);

    const resetOk = await runCli("rs", ["spec", "reset", resetSlug, "1"], { cwd: app("rs") });
    check(
      "rs: spec reset goes through live server and resets task 1",
      resetOk.exitCode === 0 &&
        resetOk.stderr.includes("→ PPM default (<DB>) at 127.0.0.1:<PORT>") &&
        resetOk.stdout.includes("✓ Task 1 is back to not started."),
      resetOk,
    );
    const after = await runCli("rs", ["spec", "status", resetSlug], { cwd: app("rs") });
    check(
      "rs: task 1 is back to not started after reset",
      after.exitCode === 0 && !after.stdout.includes("[~]") && after.stdout.includes("[ ]"),
      after,
    );
    const savedAfter = JSON.parse(readFileSync(stateFile, "utf8"));
    check("rs: spec reset cleared persisted task state", Object.keys(savedAfter.tasks || {}).length === 0, savedAfter);

    const withProject = await runCli("rs", ["spec", "reset", resetSlug, "1", "--project", "app"], {
      cwd: "/scratch/work/outside",
    });
    check("rs: spec reset --project works from outside project", withProject.exitCode === 0 && withProject.stdout.includes("✓ Task 1 is back to not started."), withProject);

    const fromAi = await runCli("rs", ["spec", "reset", resetSlug, "1"], {
      cwd: app("rs"),
      env: { PPM_AI_CHAT: "1" },
    });
    check(
      "rs: AI chat refuses `spec reset`",
      fromAi.exitCode === 1 &&
        fromAi.stderr ===
          "✗ Only the user approves a spec or changes its checks, in PPM. Submit the document with spec_submit and wait.\n",
      fromAi,
    );
  }
} finally {
  for (const side of SIDES) {
    try { servers[side]?.kill("SIGTERM"); } catch {}
  }
  for (const side of SIDES) {
    try { await servers[side]?.exited; } catch {}
  }
}

console.log(`p15-cli-workflow: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
