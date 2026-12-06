// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 3:
//   ext (install, remove, list, enable, disable, run, dev) and the `ppm <alias>` commands that
//   enabled extensions contribute (`contributes.cli`).
// Every case runs the same command through both binaries and compares exit code, stdout and
// stderr (minus the per-binary "→ …" / "[config]" notices and the database's file name). Phase 1
// has no server, phase 2 runs both CLIs against a live server of their own side with a real
// extension host, so `ext run` and the aliases execute a fixture extension.
import { mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8485),
  rs: Number(process.env.PPM_RS_PORT || 8483),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const strip = (s) => String(s ?? "").replace(ANSI_RE, "");
// The notice about how a binary reached the database ("→ …") and the log lines of the server
// code a command runs in-process ("[config] …") differ by name only; so does the database file.
const quiet = (s) =>
  strip(s)
    .split("\n")
    .filter((l) => !l.startsWith("→ ") && !/^\[[a-z][a-z0-9-]*\] /.test(l))
    .join("\n")
    .replaceAll("ppm-rs.db", "ppm.db");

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
    HOME: process.env.HOME || "/scratch/home",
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
  return { exitCode, stdout: strip(stdout).replaceAll("ppm-rs.db", "ppm.db"), stderr: quiet(stderr) };
}

/** Runs `args` through both binaries and expects the same exit code, stdout and stderr. */
async function same(args, extraEnv = {}, label = "") {
  const ts = await runCli("ts", args, extraEnv);
  const rs = await runCli("rs", args, extraEnv);
  const ok = ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr;
  check(`ppm ${args.join(" ")}${label ? ` (${label})` : ""}`, ok, { ts, rs });
  return { ts, rs };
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

// The Rust server starts its extension host from the working directory (`/app` in the runner:
// the repository's scripts, src, packages and node_modules).
function startLiveServer(side, port) {
  return Bun.spawn(command(side, ["__serve__", String(port), "127.0.0.1"]), {
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    cwd: side === "rs" ? "/app" : undefined,
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// =========================================================================
// The fixture extensions
// =========================================================================
const FIX = "/scratch/fixtures/ext";
function extension(dir, name, commands, cli, body) {
  mkdirSync(`${FIX}/${dir}`, { recursive: true });
  writeFileSync(
    `${FIX}/${dir}/package.json`,
    JSON.stringify({
      name,
      version: "1.2.3",
      main: "index.js",
      displayName: name,
      engines: { ppm: "*" },
      activationEvents: ["*"],
      contributes: { commands: commands.map((command) => ({ command, title: command })), cli },
    }),
  );
  writeFileSync(`${FIX}/${dir}/index.js`, body);
}
const COMMANDS = ["midday.echo", "midday.boom", "midday.slow", "midday.none", "midday.text", "midday.textnl", "midday.num", "midday.shape", "midday.hang"];
extension(
  "midday",
  "midday.demo",
  COMMANDS,
  [
    { name: "midday", command: "midday.echo", description: "Say hello from midday" },
    { name: "plain", command: "midday.text" },
    // Refused: a built-in name, a bad shape, an undeclared command.
    { name: "start", command: "midday.echo" },
    // Reserved since TS d9655127.
    { name: "console-host", command: "midday.echo" },
    { name: "Bad", command: "midday.echo" },
    { name: "ghost", command: "midday.nope" },
  ],
  [
    "exports.activate = (context, api) => {",
    "  const on = (id, fn) => context.subscriptions.push(api.commands.registerCommand(id, fn));",
    "  on('midday.echo', (...args) => ({ got: args }));",
    "  on('midday.boom', () => { throw new Error('kaboom'); });",
    "  on('midday.slow', () => new Promise((r) => setTimeout(() => r('late'), 5000)));",
    "  on('midday.none', () => undefined);",
    "  on('midday.text', () => 'hello');",
    "  on('midday.textnl', () => 'hello\\n');",
    "  on('midday.num', () => 1.5);",
    "  on('midday.shape', () => ({ b: 1, 10: 'ten', 2: 'two', a: [], c: {}, d: 1e21, e: 1.0, f: 'é\\u2028\"', g: null }));",
    "  on('midday.hang', () => new Promise(() => {}));",
    "};",
  ].join("\n"),
);
// A second extension claiming `midday`: the id that sorts first keeps the name.
extension(
  "aaa",
  "aaa.demo",
  ["aaa.echo", "aaa.calls"],
  [{ name: "midday", command: "aaa.echo", description: "From aaa" }, { name: "only-aaa", command: "aaa.echo" }],
  // `aaa.calls` counts the alias handler's runs, so `help <alias>` can be shown to run none.
  "let calls = 0; exports.activate = (context, api) => { context.subscriptions.push(api.commands.registerCommand('aaa.echo', (...args) => { calls++; return { from: 'aaa', args }; }), api.commands.registerCommand('aaa.calls', () => calls)); };",
);
const MIDDAY = `${FIX}/midday`;
const AAA = `${FIX}/aaa`;
mkdirSync(`${FIX}/broken`, { recursive: true });
writeFileSync(`${FIX}/broken/package.json`, "{ not json");
mkdirSync(`${FIX}/nomain`, { recursive: true });
writeFileSync(`${FIX}/nomain/package.json`, JSON.stringify({ name: "nomain.demo", version: "1.0.0" }));

// =========================================================================
// Phase 1 — no server
// =========================================================================
console.log("# phase 1: no server");
// `ext run` never runs without a running PPM; the usage errors come first.
await same(["ext", "run"]);
await same(["ext", "run", "--json"]);
await same(["ext", "run", "--timeout"]);
await same(["ext", "run", "x", "--timeout"]);
await same(["ext", "run", "--timeout", "abc", "x"]);
await same(["ext", "run", "--timeout", "1.5", "x"]);
await same(["ext", "run", "--timeout", "-5", "x"]);
await same(["ext", "run", "--timeout=5x", "x"]);
await same(["ext", "run", "--timeout=", "x"]);
await same(["ext", "run", "--timeout", "", "x"]);
await same(["ext", "run", "--timeout", "--json", "x"]);
await same(["ext", "run", "--", "--json"]);
await same(["ext", "run", "x"]);
await same(["ext", "run", "--json", "x", "a", "b"]);
await same(["ext", "run", "--timeout", "5000", "x"]);
await same(["ext", "run", "--timeout=99999999999999999999", "x"]);
await same(["ext", "run", "x", "--", "--json", "--timeout", "1"]);
await same(["ext", "run", "x", "--unknown", "-z"]);

// =========================================================================
// Phase 1b — aliases discovered from disk, with no server and no catalog row
// =========================================================================
// Both CLIs read `<home>/extensions/node_modules`: a dev-link is an extension whether or not a
// server ever recorded it, and one with no row in the database counts as enabled.
console.log("# phase 1b: aliases on disk");
const DB_FILES = { ts: `${HOMES.ts}/ppm.db`, rs: `${HOMES.rs}/ppm-rs.db` };
const linkDir = (side) => `${HOMES[side]}/extensions/node_modules`;
function linkFixtures(side) {
  mkdirSync(linkDir(side), { recursive: true });
  symlinkSync(MIDDAY, `${linkDir(side)}/midday.demo`);
  symlinkSync(AAA, `${linkDir(side)}/aaa.demo`);
}
function unlinkFixtures(side) {
  // The home is this run's scratch directory.
  if (!HOMES[side].startsWith("/scratch/")) throw new Error(`refusing to clean ${HOMES[side]}`);
  rmSync(`${HOMES[side]}/extensions`, { recursive: true, force: true });
}
const rootHelp = async (side, env = {}) => runCli(side, ["--help"], env);
const aliasLine = (help, name) => help.split("\n").find((l) => l.startsWith(`  ${name} [args...]`));
// A real folder that only `dependencies` names, in files holding an invalid UTF-8 byte (decoded
// lossily by TS's readFileSync) and a numeric `version`: both must still give the alias.
function lossyFixture(side) {
  const dir = linkDir(side) + "/lossy.demo";
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    dir + "/package.json",
    Buffer.concat([
      Buffer.from('{"name":"lossy.demo","version":1,"main":"index.js","description":"x'),
      Buffer.from([0xff]),
      Buffer.from('y","contributes":{"cli":[{"name":"lossy-cmd","command":"lossy.run","description":"Lossy"}],"commands":[{"command":"lossy.run"}]}}'),
    ]),
  );
  writeFileSync(
    HOMES[side] + "/extensions/package.json",
    Buffer.concat([Buffer.from('{"note":"a'), Buffer.from([0xff]), Buffer.from('b","dependencies":{"lossy.demo":"1"}}')]),
  );
}
for (const side of SIDES) {
  linkFixtures(side);
  lossyFixture(side);
}
{
  for (const side of SIDES) {
    const help = (await rootHelp(side)).stdout;
    check(side + `: an alias survives invalid UTF-8 and a numeric version`, /^ {2}lossy-cmd \[args\.\.\.\] +Lossy$/m.test(help), help);
  }
  await same(["lossy-cmd", "x"]);
  // Root help: the on-disk aliases are listed (`aaa.demo` sorts first and keeps `midday`), the
  // refused ones are not.
  for (const side of SIDES) {
    const help = (await rootHelp(side)).stdout;
    check(
      `${side}: on-disk aliases are listed`,
      /^ {2}midday \[args\.\.\.\] +From aaa$/m.test(help) &&
        aliasLine(help, "only-aaa") !== undefined &&
        aliasLine(help, "plain") !== undefined &&
        !/^ {2}(Bad|ghost|start|console-host) \[args/m.test(help),
      help,
    );
  }
  // With no server running the alias reaches the same refusal as `ext run`.
  await same(["midday", "x"]);
  await same(["midday", "x", "--json"]);
  await same(["only-aaa"]);
  // Commander's `help <alias>` shows the alias command's page and never calls its handler (which,
  // with no server, would be the refusal above); `<alias> --help` passes `--help` to the handler.
  await same(["help", "midday"]);
  await same(["help", "only-aaa"]);
  await same(["midday", "--help"]);
  for (const side of SIDES) {
    const r = await runCli(side, ["help", "midday"]);
    check(
      `${side}: help <alias> prints the alias page with exit 0`,
      r.exitCode === 0 && r.stdout === "Usage: ppm midday [args...]\n\nFrom aaa\n\nArguments:\n  args  passed to aaa.echo; try --help\n",
      r,
    );
  }
  // PPM_DEBUG names every refusal, in the same order, and only then.
  const debug = { ts: await rootHelp("ts", { PPM_DEBUG: "1" }), rs: await rootHelp("rs", { PPM_DEBUG: "1" }) };
  const refusals = (r) => r.stderr.split("\n").filter((l) => l.startsWith("extension CLI alias"));
  check("PPM_DEBUG: refusals match", refusals(debug.ts).join("\n") === refusals(debug.rs).join("\n"), debug);
  for (const line of [
    'extension CLI alias "start" from midday.demo refused: builtin',
    'extension CLI alias "console-host" from midday.demo refused: builtin',
    'extension CLI alias "Bad" from midday.demo refused: invalid-name',
    'extension CLI alias "ghost" from midday.demo refused: undeclared-command',
    'extension CLI alias "midday" from midday.demo refused: duplicate',
  ]) {
    for (const side of SIDES) check(`${side}: PPM_DEBUG says ${line}`, refusals(debug[side]).includes(line), debug[side].stderr);
  }
  const quiet0 = { ts: await rootHelp("ts"), rs: await rootHelp("rs") };
  for (const side of SIDES) check(`${side}: no PPM_DEBUG, no refusal lines`, !quiet0[side].stderr.includes("refused:"), quiet0[side].stderr);
}
// A catalog row that says disabled switches the alias off, on the side's own table.
{
  const { Database } = await import("bun:sqlite");
  const manifest = (name) => JSON.stringify({ id: name, version: "1.2.3", main: "index.js" });
  const ts = new Database(DB_FILES.ts);
  ts.exec(
    "CREATE TABLE IF NOT EXISTS extensions (id TEXT PRIMARY KEY, version TEXT NOT NULL, display_name TEXT, description TEXT, icon TEXT, enabled INTEGER DEFAULT 1, manifest TEXT NOT NULL, installed_at TEXT DEFAULT (datetime('now')), updated_at TEXT DEFAULT (datetime('now')))",
  );
  ts.query("INSERT OR REPLACE INTO extensions (id, version, display_name, enabled, manifest) VALUES (?, '1.2.3', ?, 0, ?)").run("aaa.demo", "aaa.demo", manifest("aaa.demo"));
  ts.close();
  const rs = new Database(DB_FILES.rs);
  rs.exec("CREATE TABLE IF NOT EXISTS extension_catalog(id TEXT PRIMARY KEY, folder TEXT NOT NULL, manifest TEXT NOT NULL, enabled INTEGER NOT NULL)");
  rs.query("INSERT OR REPLACE INTO extension_catalog (id, folder, manifest, enabled) VALUES (?, ?, ?, 0)").run("aaa.demo", AAA, manifest("aaa.demo"));
  rs.close();
  for (const side of SIDES) {
    const help = (await rootHelp(side)).stdout;
    // `aaa.demo` is off, so `midday` is `midday.demo`'s and `only-aaa` is gone.
    check(
      `${side}: a disabled row switches its aliases off`,
      aliasLine(help, "only-aaa") === undefined && /^ {2}midday \[args\.\.\.\] +Say hello from midday$/m.test(help),
      help,
    );
  }
  await same(["midday", "x"], {}, "disabled aaa");
  const cleanTs = new Database(DB_FILES.ts);
  cleanTs.query("DELETE FROM extensions WHERE id = 'aaa.demo'").run();
  cleanTs.close();
  const cleanRs = new Database(DB_FILES.rs);
  cleanRs.query("DELETE FROM extension_catalog WHERE id = 'aaa.demo'").run();
  cleanRs.close();
}
for (const side of SIDES) unlinkFixtures(side);

// =========================================================================
// Phase 2 — against a running server of each side
// =========================================================================
console.log("# phase 2: live server");
const results = { ts: {}, rs: {} };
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
    // Both servers start their extension host after they answer: wait until the bundled
    // extension is active, or the first `ext list` races that start.
    const active = await waitFor(async () => {
      const r = await runCli(side, ["ext", "list", "--json"]);
      return JSON.parse(r.stdout).some((e) => e.activated);
    }, 20_000, 250);
    check(`${side}: the bundled extension became active`, Boolean(active));
    const live = {};
    const keep = async (name, args, env = {}) => {
      live[name] = await runCli(side, args, env);
    };
    await keep("list0", ["ext", "list"]);
    await keep("list0Json", ["ext", "list", "--json"]);
    await keep("removeMissing", ["ext", "remove", "nosuch"]);
    await keep("removeScopedMissing", ["ext", "remove", "@scope/nosuch"]);
    await keep("enableMissing", ["ext", "enable", "nosuch"]);
    await keep("disableMissing", ["ext", "disable", "nosuch"]);
    await keep("devMissing", ["ext", "dev", `${FIX}/does-not-exist`]);
    await keep("devBroken", ["ext", "dev", `${FIX}/broken`]);
    await keep("devNoMain", ["ext", "dev", `${FIX}/nomain`]);
    await keep("devFile", ["ext", "dev", `${MIDDAY}/package.json`]);
    await keep("devEmpty", ["ext", "dev", ""]);
    await keep("dev", ["ext", "dev", MIDDAY]);
    await keep("devAgain", ["ext", "dev", `${MIDDAY}/../midday/./`]);
    await keep("devRelative", ["ext", "dev", "../scratch/fixtures/ext/aaa/"]);
    await keep("list1", ["ext", "list"]);
    await keep("list1Json", ["ext", "list", "--json"]);
    // ext run: results, formats, exit codes
    await keep("echo", ["ext", "run", "midday.echo", "a", "b"]);
    await keep("echoJson", ["ext", "run", "--json", "midday.echo", "a"]);
    await keep("echoJsonLate", ["ext", "run", "midday.echo", "a", "--json"]);
    await keep("echoNone", ["ext", "run", "midday.echo"]);
    await keep("echoDash", ["ext", "run", "midday.echo", "--", "--json", "--timeout", "7"]);
    await keep("echoDashFirst", ["ext", "run", "--", "midday.echo", "--json"]);
    await keep("echoTimeoutEq", ["ext", "run", "--timeout=5000", "midday.echo", "t"]);
    await keep("echoEmptyArg", ["ext", "run", "midday.echo", "", " ", "é😀"]);
    await keep("none", ["ext", "run", "midday.none"]);
    await keep("noneJson", ["ext", "run", "--json", "midday.none"]);
    await keep("text", ["ext", "run", "midday.text"]);
    await keep("textJson", ["ext", "run", "midday.text", "--json"]);
    await keep("textnl", ["ext", "run", "midday.textnl"]);
    await keep("num", ["ext", "run", "midday.num"]);
    await keep("numJson", ["ext", "run", "--json", "midday.num"]);
    await keep("shape", ["ext", "run", "midday.shape"]);
    await keep("shapeJson", ["ext", "run", "--json", "midday.shape"]);
    await keep("boom", ["ext", "run", "midday.boom"]);
    await keep("boomJson", ["ext", "run", "--json", "midday.boom"]);
    await keep("slow", ["ext", "run", "--timeout", "1000", "midday.slow"]);
    await keep("slowEq", ["ext", "run", "--timeout=1", "midday.slow"]);
    await keep("slowBig", ["ext", "run", "--timeout=99999999999999999999999999999", "midday.none"]);
    await keep("hang", ["ext", "run", "--timeout", "1500", "midday.hang"]);
    await keep("notFound", ["ext", "run", "nope"]);
    await keep("notFoundJson", ["ext", "run", "--json", "nope"]);
    await keep("badId", ["ext", "run", "x".repeat(300)]);
    // aliases: the id that sorts first (aaa.demo) keeps `midday`
    await keep("alias", ["midday", "x", "--json"]);
    await keep("aliasNone", ["midday"]);
    await keep("aliasHelp", ["midday", "--help"]);
    await keep("aliasCallsBeforeHelp", ["ext", "run", "aaa.calls"]);
    await keep("aliasHelpCommand", ["help", "midday"]);
    await keep("aliasHelpCommandOther", ["help", "only-aaa"]);
    await keep("aliasCallsAfterHelp", ["ext", "run", "aaa.calls"]);
    await keep("aliasDash", ["midday", "--", "x"]);
    await keep("aliasOther", ["only-aaa", "-h", "--version", "y"]);
    await keep("aliasPlainRefused", ["plain"]);
    // enabling and disabling
    await keep("disable", ["ext", "disable", "aaa.demo"]);
    await keep("runDisabled", ["ext", "run", "aaa.echo"]);
    await keep("aliasAfterDisable", ["midday", "x"]);
    await keep("plainAfterDisable", ["plain"]);
    await keep("listDisabled", ["ext", "list"]);
    await keep("enable", ["ext", "enable", "aaa.demo"]);
    await keep("aliasAfterEnable", ["midday", "y"]);
    await keep("remove", ["ext", "remove", "aaa.demo"]);
    await keep("aliasAfterRemove", ["midday", "z"]);
    await keep("removeAgain", ["ext", "remove", "aaa.demo"]);
    await keep("remove2", ["ext", "remove", "midday.demo"]);
    await keep("list2", ["ext", "list"]);
    // the installs that cannot work here (no network): the same error on both sides
    await keep("installEmpty", ["ext", "install", ""]);
    await keep("installBadName", ["ext", "install", "Not A Valid Name!"]);
    // the AI chat may install and link
    await keep("devAi", ["ext", "dev", MIDDAY], { PPM_AI_CHAT: "1" });
    await keep("removeAi", ["ext", "remove", "midday.demo"], { PPM_AI_CHAT: "1" });
    // the root help lists the aliases of enabled extensions (Rust and TS lay it out differently)
    await keep("devForHelp", ["ext", "dev", MIDDAY]);
    await keep("rootHelp", ["--help"]);
    await keep("removeLast", ["ext", "remove", "midday.demo"]);
    results[side] = live;
  } finally {
    proc.kill();
    await proc.exited.catch(() => {});
  }
}
/**
 * What `ext list` printed, without what the two servers answer differently: the order of the
 * rows (the TS server sorts by id, the Rust one lists in registration order) and the bundled
 * extension's manifest. The table keeps its lines, sorted; the JSON must be exactly
 * `JSON.stringify(rows, null, 2)` of what it parsed to, and is compared without `manifest`.
 */
function listShape(r) {
  if (!r.stdout.startsWith("[")) {
    const lines = r.stdout.split("\n");
    const rows = lines.filter((l) => l.startsWith("| ") && !l.startsWith("| ID "));
    return { ...r, stdout: lines.filter((l) => !rows.includes(l)).join("\n") + "\n" + rows.sort().join("\n") };
  }
  const parsed = JSON.parse(r.stdout);
  const exact = JSON.stringify(parsed, null, 2) + "\n" === r.stdout;
  const rows = parsed.map(({ manifest, ...rest }) => rest).sort((a, b) => (a.id < b.id ? -1 : 1));
  return { ...r, stdout: JSON.stringify({ exact, rows }) };
}
const LISTS = new Set(["list0", "list0Json", "list1", "list1Json", "listDisabled", "list2"]);

// Compare everything that was captured, except the root help (layout differs).
for (const name of Object.keys(results.ts)) {
  if (name === "rootHelp") continue;
  const shape = LISTS.has(name) ? listShape : (r) => r;
  const ts = results.ts[name] && shape(results.ts[name]);
  const rs = results.rs[name] && shape(results.rs[name]);
  check(
    `live ${name}: ts == rs`,
    rs !== undefined && ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr,
    { ts, rs },
  );
}
// `help <alias>`: the page, exit 0, and the handler's call count unchanged on each side.
for (const side of SIDES) {
  const r = results[side];
  check(
    `${side}: live help <alias> shows the page and runs no handler`,
    r.aliasHelpCommand?.exitCode === 0 &&
      r.aliasHelpCommand.stdout.startsWith("Usage: ppm midday [args...]\n") &&
      r.aliasCallsBeforeHelp?.exitCode === 0 &&
      r.aliasCallsBeforeHelp.stdout.trim() !== "" &&
      r.aliasCallsAfterHelp?.stdout === r.aliasCallsBeforeHelp.stdout,
    { help: r.aliasHelpCommand, before: r.aliasCallsBeforeHelp, after: r.aliasCallsAfterHelp },
  );
}
// The root help: both list the valid alias (and neither a refused one) with its description.
for (const side of SIDES) {
  const help = results[side].rootHelp?.stdout ?? "";
  check(
    `${side}: root help lists the midday alias and no refused one`,
    help.includes("midday [args...]") &&
      help.includes("Say hello from midday") &&
      help.includes("plain [args...]") &&
      help.includes("midday.demo: midday.text") &&
      !/^ {2}(Bad|ghost) /m.test(help),
    help,
  );
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
