// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b4):
//   - `ppm backup [--json]` (human banner + JSON no-banner)
//   - `ppm restore [--list] [--force] [--json] [backup]` (list isolation, AI chat refusal vs --list, restore round-trip)
//   - Unified `--profile` parser (`--profile dev`, `--profile=default` overriding `PPM_PROFILE=dev`,
//     whitespace rejection); `backup`/`restore` take no `--profile` of their own.
//   - Unknown options and surplus operands refused up front with Commander's wording (a mistyped
//     `restore --lsit` must not restore), checked against a sentinel DB and snapshot list.
//   - `autostart enable` honours the profile chosen before the command and refuses a different
//     one (stub systemctl/loginctl, scratch HOME).
// Strictly isolated inside `bwrap --unshare-all` with scratch homes.
import { chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";

const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail));
  }
}

function stripAnsi(s) {
  return String(s ?? "").replace(ANSI_RE, "");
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

async function runCli(side, args, extraEnv = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    cwd: "/oracle",
    env: Object.fromEntries(Object.entries(baseEnv(extraEnv)).filter(([, v]) => v !== null)),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return {
    exitCode,
    stdout: stripAnsi(stdout),
    stderr: stripAnsi(stderr),
  };
}

for (const side of SIDES) {
  const defaultStem = side === "ts" ? "ppm-" : "ppm-rs-";

  // Seed default (port=8501) and dev (port=8503) DBs
  const s1 = await runCli(side, ["config", "set", "port", "8501"]);
  const s2 = await runCli(side, ["--profile", "dev", "config", "set", "port", "8503"]);
  check(`${side}: seeded default and dev DBs`, s1.exitCode === 0 && s2.exitCode === 0, { s1, s2 });

  // `ppm backup --json` (no banner, valid JSON, file exists)
  const bj = await runCli(side, ["backup", "--json"]);
  let bjParsed = null;
  try {
    bjParsed = JSON.parse(bj.stdout);
  } catch {}
  check(
    `${side}: backup --json outputs pure JSON with existing default snapshot`,
    bj.exitCode === 0 &&
      !bj.stdout.includes("PPM v") &&
      bjParsed !== null &&
      typeof bjParsed.path === "string" &&
      bjParsed.path.includes(defaultStem) &&
      existsSync(bjParsed.path) &&
      bjParsed.bytes > 0 &&
      Array.isArray(bjParsed.pruned),
    { bj, bjParsed },
  );

  // `ppm backup` human prints banner + Snapshot written + integrity verified
  const bh = await runCli(side, ["backup"]);
  check(
    `${side}: backup human prints banner, Snapshot written, integrity verified`,
    bh.exitCode === 0 &&
      bh.stdout.includes("PPM v") &&
      bh.stdout.includes("Snapshot written") &&
      bh.stdout.includes("integrity verified"),
    bh,
  );

  // `ppm --profile dev backup --json` targets ppm.dev- stem
  const devB = await runCli(side, ["--profile", "dev", "backup", "--json"]);
  let devBParsed = null;
  try {
    devBParsed = JSON.parse(devB.stdout);
  } catch {}
  check(
    `${side}: --profile dev backup --json writes ppm.dev- snapshot`,
    devB.exitCode === 0 &&
      devBParsed !== null &&
      typeof devBParsed.path === "string" &&
      devBParsed.path.includes("ppm.dev-") &&
      existsSync(devBParsed.path),
    { devB, devBParsed },
  );

  // `PPM_PROFILE=dev ppm --profile=default backup --json` overrides env and targets default stem
  const defOverride = await runCli(
    side,
    ["--profile=default", "backup", "--json"],
    { PPM_PROFILE: "dev" },
  );
  let defOverParsed = null;
  try {
    defOverParsed = JSON.parse(defOverride.stdout);
  } catch {}
  check(
    `${side}: --profile=default overrides PPM_PROFILE=dev on backup`,
    defOverride.exitCode === 0 &&
      defOverParsed !== null &&
      typeof defOverParsed.path === "string" &&
      defOverParsed.path.includes(defaultStem) &&
      !defOverParsed.path.includes("ppm.dev-"),
    { defOverride, defOverParsed },
  );

  // `ppm restore --list --json` lists only default stem; `--profile dev` lists only ppm.dev-
  const listDef = await runCli(side, ["restore", "--list", "--json"]);
  const listDev = await runCli(side, ["--profile", "dev", "restore", "--list", "--json"]);
  let arrDef = null;
  let arrDev = null;
  try {
    arrDef = JSON.parse(listDef.stdout);
  } catch {}
  try {
    arrDev = JSON.parse(listDev.stdout);
  } catch {}
  check(
    `${side}: restore --list --json isolates default vs dev snapshots with no banner`,
    listDef.exitCode === 0 &&
      listDev.exitCode === 0 &&
      !listDef.stdout.includes("PPM v") &&
      Array.isArray(arrDef) &&
      arrDef.length >= 1 &&
      arrDef.every((e) => e.name.startsWith(defaultStem)) &&
      Array.isArray(arrDev) &&
      arrDev.length >= 1 &&
      arrDev.every((e) => e.name.startsWith("ppm.dev-")) &&
      [...arrDef, ...arrDev].every((e) => /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(e.date)),
    { arrDef, arrDev },
  );

  // AI chat refusal on `ppm restore`, while `ppm restore --list` is allowed
  const aiDeny = await runCli(side, ["restore"], { PPM_AI_CHAT: "1" });
  const aiList = await runCli(side, ["restore", "--list", "--json"], { PPM_AI_CHAT: "1" });
  check(
    `${side}: PPM_AI_CHAT=1 refuses restore but allows restore --list`,
    aiDeny.exitCode !== 0 &&
      aiDeny.stderr.includes("Restore refused:") &&
      aiList.exitCode === 0,
    { aiDeny, aiList },
  );

  // Mutate default DB -> restore newest snapshot -> verify port restored to 8501 and dev DB untouched (8503)
  await runCli(side, ["config", "set", "port", "8599"]);
  const beforeRestore = await runCli(side, ["config", "get", "port"]);
  const rest = await runCli(side, ["restore", "--json"]);
  let restParsed = null;
  try {
    restParsed = JSON.parse(rest.stdout);
  } catch {}
  const afterRestore = await runCli(side, ["config", "get", "port"]);
  const devStillIntact = await runCli(side, ["--profile", "dev", "config", "get", "port"]);
  check(
    `${side}: restore --json restores default DB to 8501 without touching dev DB (8503)`,
    beforeRestore.stdout.includes("8599") &&
      rest.exitCode === 0 &&
      !rest.stdout.includes("PPM v") &&
      restParsed !== null &&
      typeof restParsed.restoredFrom === "string" &&
      afterRestore.stdout.includes("8501") &&
      devStillIntact.stdout.includes("8503"),
    { beforeRestore, rest, restParsed, afterRestore, devStillIntact },
  );

  // Whitespace-padded profile rejected (both --profile flag and PPM_PROFILE env)
  const wsFlag = await runCli(side, ["--profile", " dev ", "backup"]);
  const wsEnv = await runCli(side, ["backup"], { PPM_PROFILE: "   " });
  check(
    `${side}: rejects whitespace-padded --profile and PPM_PROFILE`,
    wsFlag.exitCode !== 0 &&
      wsFlag.stderr.includes("Invalid profile name") &&
      wsEnv.exitCode !== 0 &&
      wsEnv.stderr.includes("Invalid profile name"),
    { wsFlag, wsEnv },
  );
}

// `backup` and `restore` declare no `--profile` of their own (Commander refuses it), and refuse every
// unknown option / surplus operand BEFORE doing any work: a mistyped `--list` must not restore.
for (const side of SIDES) {
  const home = HOMES[side];
  const snapshots = () =>
    readdirSync(`${home}/backups`).filter((n) => n.endsWith(".db")).sort();
  await runCli(side, ["config", "set", "port", "8777"]);
  const before = snapshots();
  const cases = [
    [["backup", "--profile", "dev", "--json"], "error: unknown option '--profile'"],
    [["--profile", "dev", "backup", "--profile", "prod"], "error: unknown option '--profile'"],
    [["backup", "--foo"], "error: unknown option '--foo'"],
    [["backup", "extra"], "error: too many arguments for 'backup'. Expected 0 arguments but got 1."],
    [["restore", "--lsit"], "error: unknown option '--lsit'\n(Did you mean --list?)"],
    [["restore", "--list", "--jsno"], "error: unknown option '--jsno'\n(Did you mean --json?)"],
    [["restore", "-x"], "error: unknown option '-x'"],
    [["restore", "--json=1"], "error: unknown option '--json=1'\n(Did you mean --json?)"],
    [["restore", "a", "b"], "error: too many arguments for 'restore'. Expected 1 argument but got 2."],
    [["restore", "--force", "--lsit", "--json"], "error: unknown option '--lsit'\n(Did you mean --list?)"],
  ];
  const results = [];
  for (const [args, expected] of cases) {
    const r = await runCli(side, args);
    results.push({ args, exitCode: r.exitCode, stderr: r.stderr.trim(), stdout: r.stdout });
    check(
      `${side}: ${args.join(" ")} is refused up front`,
      r.exitCode === 1 && r.stderr.trim() === expected && r.stdout === "",
      { args, exitCode: r.exitCode, stderr: r.stderr, stdout: r.stdout },
    );
  }
  // Sentinel: nothing was snapshotted or restored by any of the refused commands.
  const after = snapshots();
  const portNow = await runCli(side, ["config", "get", "port"]);
  check(
    `${side}: refused backup/restore left the database and the snapshots alone`,
    JSON.stringify(before) === JSON.stringify(after) && portNow.stdout.includes("8777"),
    { before, after, portNow },
  );
  // An operand after `--` is a file name, never a flag: `restore -- --list` must not list and
  // `restore -- --force` must not force. Nothing is restored (the sentinel stays).
  for (const word of ["--list", "--force", "--json"]) {
    const r = await runCli(side, ["restore", "--", word]);
    check(
      `${side}: restore -- ${word} treats it as a snapshot name`,
      r.exitCode === 1 &&
        r.stderr.includes(`Backup not found: ${word}`) &&
        !r.stdout.includes("Snapshots in") &&
        !r.stdout.includes("No snapshots"),
      { exitCode: r.exitCode, stderr: r.stderr, stdout: r.stdout },
    );
  }
  const aiDash = await runCli(side, ["restore", "--", "--list"], { PPM_AI_CHAT: "1" });
  check(
    `${side}: restore -- --list from an AI chat is still a restore and is refused`,
    aiDash.exitCode === 1 && aiDash.stderr.includes("Restore refused:") && !aiDash.stdout.includes("Snapshots in"),
    aiDash,
  );
  const portAfterDash = await runCli(side, ["config", "get", "port"]);
  check(`${side}: no restore ran for the -- operands`, portAfterDash.stdout.includes("8777"), portAfterDash);
  // Help and version still answer, from any position.
  const help = await runCli(side, ["restore", "--lsit", "-h"]);
  const ver = await runCli(side, ["backup", "-V"]);
  check(
    `${side}: -h and -V answer even beside an unknown option`,
    help.exitCode === 0 &&
      help.stdout.includes("Usage: ppm restore [options] [backup]") &&
      ver.exitCode === 0 &&
      /^\d+\.\d+\.\d+/.test(ver.stdout.trim()),
    { help, ver },
  );
}

// `autostart enable` reads the profile chosen before the command (`--profile`, `PPM_PROFILE`) and
// refuses a different one given to `enable`. Driven through stub `systemctl`/`loginctl`: no real
// service manager is touched and the unit lands in a scratch HOME.
{
  mkdirSync("/scratch/stubs", { recursive: true });
  for (const name of ["systemctl", "loginctl"]) {
    writeFileSync(`/scratch/stubs/${name}`, "#!/bin/sh\nexit 0\n");
    chmodSync(`/scratch/stubs/${name}`, 0o755);
  }
  const profileOf = (home) => {
    const unit = `${home}/.config/systemd/user/ppm.service`;
    if (!existsSync(unit)) return "no-unit";
    const exec = readFileSync(unit, "utf8").split("\n").find((l) => l.startsWith("ExecStart=")) ?? "";
    const m = exec.match(/__supervise__\s+\d+\s+(\S+)(?:\s+(\S+))?/);
    return m && m[2] && !m[2].startsWith("--") ? m[2] : "default";
  };
  const autostartCases = [
    { name: "--profile dev autostart enable", args: ["--profile", "dev", "autostart", "enable"], env: {}, exit: 0, profile: "dev" },
    { name: "autostart enable --profile dev", args: ["autostart", "enable", "--profile", "dev"], env: {}, exit: 0, profile: "dev" },
    { name: "PPM_PROFILE=dev autostart enable", args: ["autostart", "enable"], env: { PPM_PROFILE: "dev" }, exit: 0, profile: "dev" },
    { name: "--profile=default overrides PPM_PROFILE=dev", args: ["--profile=default", "autostart", "enable"], env: { PPM_PROFILE: "dev" }, exit: 0, profile: "default" },
    { name: "autostart enable --profile=dev (inline value)", args: ["autostart", "enable", "--profile=dev"], env: {}, exit: 0, profile: "dev" },
    { name: "autostart enable --port=8123 --profile=dev", args: ["autostart", "enable", "--port=8123", "--profile=dev"], env: {}, exit: 0, profile: "dev" },
    { name: "--profile dev vs enable --profile=prod is refused", args: ["--profile", "dev", "autostart", "enable", "--profile=prod"], env: {}, exit: 1, profile: "no-unit", stderr: "Two profiles were given" },
    { name: "--profile dev vs enable --profile prod is refused", args: ["--profile", "dev", "autostart", "enable", "--profile", "prod"], env: {}, exit: 1, profile: "no-unit", stderr: "Two profiles were given" },
    { name: "PPM_PROFILE=dev vs enable --profile prod is refused", args: ["autostart", "enable", "--profile", "prod"], env: { PPM_PROFILE: "dev" }, exit: 1, profile: "no-unit", stderr: "Two profiles were given" },
  ];
  for (const side of SIDES) {
    const home = `/scratch/autostart-home-${side}`;
    for (const c of autostartCases) {
      rmSync(home, { recursive: true, force: true });
      mkdirSync(home, { recursive: true });
      const r = await runCli(side, c.args, { HOME: home, USER: "tester", PATH: "/scratch/stubs:/tools:/usr/bin", PPM_RS_HOME: null, PPM_HOME: null, ...c.env });
      const got = profileOf(home);
      check(
        `${side}: autostart profile: ${c.name}`,
        r.exitCode === c.exit && got === c.profile && (!c.stderr || r.stderr.includes(c.stderr)),
        { exitCode: r.exitCode, got, stderr: r.stderr, stdout: r.stdout },
      );
    }
  }
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
