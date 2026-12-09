// Paired TS (76b70b9d1) == Rust contract for the CLI's front door: what `ppm` does with a first word
// that names no command (it must answer like Commander and never start a server), the root forms
// around it (`-V`, `-h`, `help <x>`, bare `ppm`), extension aliases keeping their precedence, and the
// leaf pages that had no `--help` of their own (config get/set, autostart enable/disable/status).
// Every case compares stdout, stderr and exit code, and every run is bounded: a Rust binary that fell
// through to the server-start path shows up as a timeout, not as a hung suite.
//
// The binary is bound as /tools/ppm so the "no argument" and "option first" rules of a binary named
// `ppm` apply; a few cases use /tools/ppm-server to prove the word check does not depend on the name.
import { mkdirSync, writeFileSync } from "node:fs";
import { dropRustOnlyHelp, helpFamily } from "./rust-only-help.mjs";

const ANSI_RE = /\x1b\[[0-9;]*m/g;
const strip = (s) => String(s ?? "").replace(ANSI_RE, "");
// `[db]`/`[config]`/`[project]` logger lines and `→ ` server lines are not CLI output.
const quiet = (s) =>
  strip(s)
    .split("\n")
    .filter((l) => !/^\[(db|config|project)\]/.test(l) && !l.startsWith("→ "))
    .join("\n")
    .replaceAll("ppm-rs.db", "ppm.db"); // the one database name the two sides spell differently

const HOMES = { ts: process.env.PPM_HOME || "/scratch/reference", rs: process.env.PPM_RS_HOME || "/scratch/rust" };
const SIDES = ["ts", "rs"];
const TIMEOUT_MS = 15000;
let passed = 0;
let failed = 0;

function check(name, ok, detail) {
  if (ok) {
    passed++;
    console.log(`  ok   ${name}`);
  } else {
    failed++;
    console.log(`  FAIL ${name}`);
    if (detail !== undefined) console.log("       " + JSON.stringify(detail).slice(0, 1500));
  }
}

async function runCli(side, args, { bin = "/tools/ppm", env = {} } = {}) {
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : [bin, ...args];
  const proc = Bun.spawn(cmd, {
    env: {
      PATH: "/tools:/usr/bin",
      HOME: "/scratch/home",
      SHELL: "/bin/bash",
      PPM_HOME: HOMES.ts,
      PPM_RS_HOME: HOMES.rs,
      PPM_RS_PORT: process.env.PPM_RS_PORT || "8483",
      ...env,
    },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    proc.kill("SIGKILL"); // by handle: the one child this call started
  }, TIMEOUT_MS);
  const started = Date.now();
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
  // On a help page (`--help`, `-h`, or a short cluster holding h), `ppm status --runs` and the other Rust-only help
  // lines of that family (docs/deviations.md) are left out of what is compared.
  const asksHelp = args.some((a) => a === "--help" || /^-[^-]*h/.test(a)) || args[0] === "help";
  const page = (t) => (side === "rs" && asksHelp ? dropRustOnlyHelp(quiet(t), helpFamily(args)) : quiet(t));
  return { exitCode, stdout: page(stdout), stderr: page(stderr), timedOut, ms: Date.now() - started };
}

// The root help is a table the Rust CLI prints from its own text until the root-help table lands, so its
// bytes only count when the two sides already agree on `ppm --help`; until then a root help is compared by
// what surrounds it: the exit code, the stream it goes to, and everything else on both streams.
const ROOT_USAGE = "Usage: ppm [options] [command]";
// Commands TS has that this binary does not yet (`console-host` until its branch lands) are rows of the TS
// root help the Rust one cannot have; they are taken out of the TS page before the two are compared.
const commandNames = (page) => {
  const lines = page.split("\n");
  const at = lines.indexOf("Commands:");
  if (at < 0) return [];
  return lines
    .slice(at + 1)
    .filter((l) => /^ {2}\S/.test(l))
    .map((l) => l.trim().split(/\s+/)[0])
    .filter((n) => n !== "help");
};
const withoutRows = (page, names) => {
  const out = [];
  let skipping = false;
  for (const l of page.split("\n")) {
    if (/^ {2}\S/.test(l)) skipping = names.includes(l.trim().split(/\s+/)[0]);
    else if (!/^ {3,}\S/.test(l)) skipping = false;
    if (!skipping) out.push(l);
  }
  return out.join("\n");
};
const rootPages = { ts: await runCli("ts", ["--help"]), rs: await runCli("rs", ["--help"]) };
const rsRootNames = new Set(commandNames(rootPages.rs.stdout));
const pendingCommands = commandNames(rootPages.ts.stdout).filter((n) => !rsRootNames.has(n));
const dropPending = (r) => ({ ...r, stdout: withoutRows(r.stdout, pendingCommands), stderr: withoutRows(r.stderr, pendingCommands) });
const rootEqual = dropPending(rootPages.ts).stdout === rootPages.rs.stdout;
console.log(`(root help bytes ${rootEqual ? "are" : "are not yet"} equal on this branch: ${rootEqual ? "compared exactly" : "compared by shape"}; commands only TS has: ${pendingCommands.join(", ") || "none"})`);
const shape = (r) => ({
  exitCode: r.exitCode,
  outHelp: r.stdout.startsWith(ROOT_USAGE),
  errHelp: r.stderr.startsWith(ROOT_USAGE),
  rest: (r.stdout.startsWith(ROOT_USAGE) ? "" : r.stdout) + "|" + (r.stderr.startsWith(ROOT_USAGE) ? "" : r.stderr),
});

async function same(args, opts) {
  const [ts, rs] = [await runCli("ts", args, opts), await runCli("rs", args, opts)];
  const label = `ppm ${args.join(" ")}`;
  const hasRootHelp = [ts, rs].some((r) => r.stdout.startsWith(ROOT_USAGE) || r.stderr.startsWith(ROOT_USAGE));
  const equal =
    !rs.timedOut &&
    !ts.timedOut &&
    (hasRootHelp && !rootEqual
      ? JSON.stringify(shape(ts)) === JSON.stringify(shape(rs))
      : hasRootHelp
        ? dropPending(ts).exitCode === rs.exitCode && dropPending(ts).stdout === rs.stdout && dropPending(ts).stderr === rs.stderr
        : ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr);
  check(`${label}: stdout, stderr and exit code equal (exit ${ts.exitCode})`, equal, { ts, rs });
  return { ts, rs };
}

// ---------------------------------------------------------------------------
console.log("# phase 1: a first word that names no command");
for (const args of [
  ["no-such-command"],
  ["sttus"],
  ["zzzzzz"],
  ["no-such-command", "-x"],
  ["no-such-command", "extra", "words"],
  ["--", "no-such-command"],
  ["--profile", "dev", "no-such-command"],
  ["--instance", "1", "no-such-command"],
]) {
  await same(args);
}
// the word check is the same under the server binary's own name
await same(["no-such-command"], { bin: "/tools/ppm-server" });
await same(["no-such-command", "--help"], { bin: "/tools/ppm-server" });

console.log("# phase 2: options first");
for (const args of [["-x"], ["-x", "no-such-command"], ["--minimal"], ["--versio"], ["--hel"]]) {
  await same(args);
}

console.log("# phase 3: root options after an unknown word");
for (const args of [
  ["no-such-command", "--help"],
  ["no-such-command", "-h"],
  ["no-such-command", "--version"],
  ["no-such-command", "-V"],
  ["no-such-command", "--help", "--version"],
  ["-x", "--help"],
  ["-x", "--version"],
  ["--help", "-x"],
]) {
  await same(args);
}

console.log("# phase 4: help for a command that does not exist, and bare ppm");
// `help <x>` and a bare `ppm` are answered by `run_parsed` (root help on stderr, exit 1). Until the root-help
// table lands that path still prints the old text on stdout, so these wait for it, as p15-cli-help.mjs's
// pending families do; PPM_GUARD_STRICT=1 fails the run while they wait.
const NEEDS_ROOT_TABLE = [["help", "no-such-command"], ["help", "help"], ["help", "no-such-command", "extra"], []];
if (rootEqual || process.env.PPM_GUARD_STRICT === "1") {
  for (const args of NEEDS_ROOT_TABLE) await same(args);
} else {
  console.log(`PENDING (root-help table): ${NEEDS_ROOT_TABLE.map((a) => "ppm " + a.join(" ")).join("; ")}`);
}
await same(["--help"]);
await same(["help"]);
await same(["-V"]);
await same(["--version"]);

console.log("# phase 5: nothing starts a server");
{
  const r = await runCli("rs", ["no-such-command"]);
  check(
    "an unknown word ends at once, silent on stdout, with no server boot line",
    !r.timedOut && r.ms < 10000 && r.exitCode === 1 && r.stdout === "" && !/restart-news|listening|\[serve/i.test(r.stderr),
    r,
  );
}

console.log("# phase 6: a command Rust has not got yet ends like any unknown word, never in a server");
{
  // `console-host` is on its own branch. Until it lands the word is unknown to Rust; once it lands the
  // page must be Commander's own, byte for byte.
  const [ts, rs] = [await runCli("ts", ["console-host", "--help"]), await runCli("rs", ["console-host", "--help"])];
  if (rs.stdout.startsWith("Usage: ppm console-host")) {
    check("console-host --help matches TS", !rs.timedOut && ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr, { ts, rs });
  } else {
    // Not landed: Rust treats the word like any unknown one, so `--help` after it is the root help
    // (exit 0, stdout), and no server starts.
    check(
      "console-host --help (command not landed): the root help, bounded, nothing on stderr",
      !rs.timedOut && rs.exitCode === 0 && rs.stdout.startsWith(ROOT_USAGE) && rs.stderr === "",
      rs,
    );
    const bare = await runCli("rs", ["console-host"]);
    check(
      "console-host (command not landed): an unknown command, bounded, nothing on stdout",
      !bare.timedOut && bare.exitCode === 1 && bare.stdout === "" && bare.stderr.startsWith("error: unknown command 'console-host'"),
      bare,
    );
  }
}

console.log("# phase 7: extension aliases keep their precedence");
function fixture(side) {
  const dir = `${HOMES[side]}/extensions/node_modules/guard.demo`;
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    `${dir}/package.json`,
    JSON.stringify({
      name: "guard.demo",
      version: "1.0.0",
      main: "index.js",
      contributes: {
        cli: [{ name: "guardhello", command: "guard.run", description: "Say hello from guard" }],
        commands: [{ command: "guard.run" }],
      },
    }),
  );
  writeFileSync(`${HOMES[side]}/extensions/package.json`, JSON.stringify({ dependencies: { "guard.demo": "1.0.0" } }));
}
for (const side of SIDES) fixture(side);
{
  // The alias, its `--help` passed through to the extension, and a built-in beside it.
  await same(["guardhello"]);
  await same(["guardhello", "--help"]);
  await same(["guardhello", "-h", "--version", "x"]);
  await same(["guardhello", "--", "x"]);
  // A typo of the alias is suggested, a typo of a built-in still is, and an alias in force does not
  // change where a root option counts after an unknown word (only a known command word stops it).
  await same(["guardhelo"]);
  await same(["sttus"]);
  await same(["no-such-command", "--help"]);
  await same(["no-such-command", "--version"]);
  // (`-x --help` with an alias in force is left out: TS leaves the alias rows off a help whose first
  // word is an option, Rust lists them; see docs/deviations.md.)
  await same(["--versio"]);
  // `help <x>` shows the root help on stderr, aliases included; the lines are laid out per side, so
  // compare the status, stdout and the alias line itself.
  if (rootEqual || process.env.PPM_GUARD_STRICT === "1") {
  const [ts, rs] = [await runCli("ts", ["help", "no-such-command"]), await runCli("rs", ["help", "no-such-command"])];
  const aliasLine = (t) => t.split("\n").find((l) => l.trimStart().startsWith("guardhello [args...]"));
  check(
    "help <unknown> with an alias: stderr root help lists it, exit and stdout equal",
    !rs.timedOut && ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && aliasLine(ts.stderr) !== undefined && aliasLine(rs.stderr) !== undefined,
    { ts, rs },
  );
  }
}

console.log("# phase 8: leaf pages that had no --help of their own");
for (const args of [
  ["config", "get", "--help"],
  ["config", "get", "-h"],
  ["config", "get", "port", "--help"],
  ["config", "set", "--help"],
  ["config", "set", "port", "9090", "-h"],
  ["autostart", "enable", "--help"],
  ["autostart", "enable", "--port", "9000", "--help"],
  ["autostart", "disable", "--help"],
  ["autostart", "disable", "-h"],
  ["autostart", "status", "--help"],
  ["autostart", "status", "--json", "-h"],
]) {
  await same(args);
}

console.log("# phase 8b: --help as the value of an option is a value, not a help flag");
{
  // Commander reads `--name --help` as name = "--help" and runs the command: here it adds a project of that
  // name (to each side's own scratch registry), while a genuine trailing `--help` still shows the page.
  const dir = "/scratch/guard-proj";
  mkdirSync(dir, { recursive: true });
  const init = Bun.spawnSync(["git", "init", "-q", dir], { env: { PATH: "/usr/bin", HOME: "/scratch/home" } });
  check("the scratch project is a git repository", init.exitCode === 0, init.stderr.toString());
  await same(["projects", "add", dir, "--name", "x", "--help"]);
  await same(["projects", "add", dir, "--name=x", "--help"]);
  await same(["projects", "add", "--help", dir]);
  // A short cluster is help only when what remains is exactly `-h` (`-ah`); otherwise it is an unknown option.
  const cluster = await same(["status", "-ah"]);
  check("status -ah shows the page, exit 0", cluster.rs.exitCode === 0 && cluster.rs.stdout.includes("Usage: ppm status"), cluster.rs);
  const bad1 = await same(["status", "-hxyz"]);
  check("status -hxyz: unknown option '-hxyz', exit 1", bad1.rs.exitCode === 1 && bad1.rs.stderr.includes("error: unknown option '-hxyz'"), bad1.rs);
  const bad2 = await same(["status", "-ahx"]);
  check("status -ahx: unknown option '-hx', exit 1", bad2.rs.exitCode === 1 && bad2.rs.stderr.includes("error: unknown option '-hx'"), bad2.rs);
  await same(["status", "-ax"]);
  const added = await same(["projects", "add", dir, "--name", "--help"]);
  check("--help as the name added a project (no page printed)", added.rs.exitCode === 0 && !added.rs.stdout.includes("Usage:"), added.rs);
  // The skills listing names this side's skill roots (a path in TS, `embedded:` in Rust), so only the
  // outcome is paired: both list, neither shows the page.
  const [tsSkills, rsSkills] = [
    await runCli("ts", ["skills", "list", "--project", "--help"]),
    await runCli("rs", ["skills", "list", "--project", "--help"]),
  ];
  check(
    "skills list --project --help: both run the listing (exit equal, no page)",
    !rsSkills.timedOut && tsSkills.exitCode === rsSkills.exitCode && !tsSkills.stdout.includes("Usage:") && !rsSkills.stdout.includes("Usage:"),
    { ts: tsSkills, rs: rsSkills },
  );
}

console.log("# phase 9: every leaf page, and every group below the first level");
// The command tree is read from TS's own help pages (Commander's `Commands:` section), so a command added to
// TS shows up here with no list to update. First-level groups are p15-cli-help.mjs's; they are compared here
// only once the two root helps agree (the root-help table has landed).
const subcommands = (page) => {
  const lines = page.split("\n");
  const at = lines.indexOf("Commands:");
  if (at < 0) return [];
  const names = [];
  for (const l of lines.slice(at + 1)) {
    if (/^\S/.test(l)) break;
    const m = /^ {2}(\S+)/.exec(l);
    if (m && m[1] !== "help") names.push(m[1]);
  }
  return names;
};
const leafPaths = [];
{
  const walk = async (path) => {
    const ts = await runCli("ts", [...path, "--help"]);
    const subs = subcommands(ts.stdout);
    leafPaths.push({ path, group: subs.length > 0, page: ts });
    for (const sub of subs) await walk([...path, sub]);
  };
  const root = await runCli("ts", ["--help"]);
  for (const name of subcommands(root.stdout)) if (name !== "console-host") await walk([name]);
}
check("the TS tree has its leaves", leafPaths.filter((e) => !e.group).length > 150, leafPaths.length);
let compared = 0;
for (const { path, group, page } of leafPaths) {
  if (group && path.length === 1 && !rootEqual) continue;
  const rs = await runCli("rs", [...path, "--help"]);
  compared++;
  check(
    "ppm " + path.join(" ") + " --help",
    !rs.timedOut && rs.exitCode === page.exitCode && rs.stdout === page.stdout && rs.stderr === page.stderr,
    { ts: page, rs },
  );
}
console.log("(" + compared + " pages compared)");

// `ppm status --runs` is Rust-only (ppm/85, docs/deviations.md): the reference's `status` has no such option.
{
  const ts = await runCli("ts", ["status", "--runs"]);
  check("the reference has no `status --runs`", ts.exitCode === 1 && ts.stderr.includes("unknown option '--runs'"), ts);
  const text = await runCli("rs", ["status", "--runs"]);
  check("`status --runs` reads the run log", text.exitCode === 0 && /No server runs recorded yet\.|Server runs \(\d+\), oldest first:/.test(text.stdout), text);
  const json = await runCli("rs", ["status", "--runs", "--json"]);
  let runs = null;
  try { runs = JSON.parse(json.stdout).runs; } catch {}
  check("`status --runs --json` prints the runs", json.exitCode === 0 && Array.isArray(runs), json);
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
