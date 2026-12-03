// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b4):
//   - `ppm backup [--json]` (human banner + JSON no-banner)
//   - `ppm restore [--list] [--force] [--json] [backup]` (list isolation, AI chat refusal vs --list, restore round-trip)
//   - Unified `--profile` parser (`--profile dev`, `--profile=default` overriding `PPM_PROFILE=dev`,
//     whitespace rejection, and conflicting global vs subcommand profile refusal on Rust).
// Strictly isolated inside `bwrap --unshare-all` with scratch homes.
import { existsSync } from "node:fs";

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

// Rust ops-gaps preserved behavior: subcommand `--profile` works and conflicting global+subcommand is refused
{
  const subOk = await runCli("rs", ["backup", "--profile", "dev", "--json"]);
  let subParsed = null;
  try {
    subParsed = JSON.parse(subOk.stdout);
  } catch {}
  const conflict = await runCli("rs", ["--profile", "dev", "backup", "--profile", "prod"]);
  const envConflict = await runCli("rs", ["backup", "--profile", "default"], { PPM_PROFILE: "dev" });
  check(
    "rs: ops-gaps subcommand --profile works and conflicting profiles are refused",
    subOk.exitCode === 0 &&
      subParsed !== null &&
      subParsed.path.includes("ppm.dev-") &&
      conflict.exitCode !== 0 &&
      conflict.stderr.includes("Two profiles were given") &&
      envConflict.exitCode !== 0 &&
      envConflict.stderr.includes("Two profiles were given"),
    { subOk, conflict, envConflict },
  );
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
