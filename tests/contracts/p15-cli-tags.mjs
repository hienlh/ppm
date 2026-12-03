// Paired TS (b22b8718) == Rust contract for p15-cli Slice (c) `tags *` commands:
//   list [-p] [--json], add <name> [-p] [--color], rename <tag> <newName> [-p], remove <tag> [-p].
// Exercises BOTH offline direct-fallback mode and live running-server HTTP mode, CWD auto-detection
// (nested subdir), case-insensitive & numeric ID resolution, invalid color/missing tag/unregistered CWD
// errors, cross-DB AI-chat refusal, and strict --instance refusal.
import { existsSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8517),
  rs: Number(process.env.PPM_RS_PORT || 8515),
};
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
  return {
    exitCode,
    stdout: stripAnsi(stdout),
    stderr: stripAnsi(stderr),
  };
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
  const args = ["__serve__", String(port), "127.0.0.1"];
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, {
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// =========================================================================
// 1. Offline mode: unregistered errors, seeded defaults, add/rename/remove, CWD resolve
// =========================================================================
const offlineSnapshots = {};
for (const side of SIDES) {
  // Missing DB / unregistered project -> exit 1 without creating DB
  const noProj = await runCli(side, ["tags", "list", "-p", "nope", "--json"]);
  check(
    `${side}: tags list -p nope exits 1 with Project not found`,
    noProj.exitCode === 1 && noProj.stderr.includes("Project not found: nope"),
    noProj,
  );
  const noCwd = await runCli(side, ["tags", "list"], { cwd: "/scratch/work/outside" });
  check(
    `${side}: tags list outside registered project exits 1`,
    noCwd.exitCode === 1 && noCwd.stderr.includes("Not in a registered project directory"),
    noCwd,
  );
  const dbName = side === "ts" ? "ppm.db" : "ppm-rs.db";
  if (side === "rs") {
    check(
      `rs: read-only tags lookup did not create missing DB`,
      !existsSync(join(HOMES.rs, dbName)),
      join(HOMES.rs, dbName),
    );
  }

  // Register scratch project via CLI
  const addedProj = await runCli(side, ["projects", "add", "/scratch/work/app", "-n", "app"]);
  check(`${side}: projects add app succeeds`, addedProj.exitCode === 0, addedProj);

  // List seeded tags from nested CWD (no -p)
  const listJson1 = await runCli(side, ["tags", "list", "--json"], { cwd: "/scratch/work/app/nested/sub" });
  let parsed1 = null;
  try { parsed1 = JSON.parse(listJson1.stdout); } catch {}
  check(
    `${side}: tags list --json auto-detects project from nested CWD with no banner`,
    listJson1.exitCode === 0 && Array.isArray(parsed1?.tags) && parsed1.tags.length === 4,
    listJson1,
  );

  // Human list includes banner and formatted rows
  const listHuman = await runCli(side, ["tags", "list", "-p", "app"]);
  check(
    `${side}: tags list human output prints banner and tag rows`,
    listHuman.exitCode === 0 && listHuman.stdout.includes("PPM v") && listHuman.stdout.includes("Todo") && listHuman.stdout.includes("0 chats"),
    listHuman,
  );

  // Invalid color refused before write
  const badColor = await runCli(side, ["tags", "add", "Urgent", "-p", "app", "--color", "nothex"]);
  check(
    `${side}: tags add invalid color exits 1`,
    badColor.exitCode === 1 && badColor.stderr.includes('"nothex" is not a colour: give #rrggbb'),
    badColor,
  );

  // Offline add with custom hex (uppercase without #) -> normalized lowercase #ef4444
  const addTag = await runCli(side, ["tags", "add", "Urgent", "-p", "app", "--color", "EF4444"]);
  check(
    `${side}: offline tags add prints direct-write notice and Added`,
    addTag.exitCode === 0 && addTag.stdout.includes("Added: Urgent (") && addTag.stderr.includes("written directly"),
    addTag,
  );

  // Rename by case-insensitive name
  const renTag = await runCli(side, ["tags", "rename", "urgent", "Critical", "-p", "/scratch/work/app"]);
  check(
    `${side}: offline tags rename by case-insensitive name and project path`,
    renTag.exitCode === 0 && renTag.stdout.includes("Renamed: Urgent → Critical") && renTag.stderr.includes("written directly"),
    renTag,
  );

  // Find numeric ID of Critical and remove by ID
  const afterRen = JSON.parse((await runCli(side, ["tags", "list", "-p", "app", "--json"])).stdout);
  const crit = afterRen.tags.find((t) => t.name === "Critical");
  check(`${side}: renamed tag Critical has normalized #ef4444 color`, crit?.color === "#ef4444", crit);

  const remTag = await runCli(side, ["tags", "remove", String(crit.id), "-p", "app"]);
  check(
    `${side}: offline tags remove by numeric ID`,
    remTag.exitCode === 0 && remTag.stdout.includes("Removed: Critical"),
    remTag,
  );

  // Missing tag error
  const missingTag = await runCli(side, ["tags", "remove", "ghost", "-p", "app"]);
  check(
    `${side}: tags remove missing exits 1`,
    missingTag.exitCode === 1 && missingTag.stderr.includes('No tag "ghost" in project app'),
    missingTag,
  );

  // Cross-DB AI-chat refusal & strict --instance refusal must NOT write
  const crossDb = await runCli(side, ["tags", "add", "Blocked", "-p", "app"], {
    env: { PPM_AI_CHAT: "1", PPM_ASSISTANT_DB: "/scratch/other.db" },
  });
  check(
    `${side}: cross-DB AI-chat tags add refused`,
    crossDb.exitCode === 1 && crossDb.stderr.includes("other.db"),
    crossDb,
  );
  const badInst = await runCli(side, ["--instance", "999999", "tags", "add", "Blocked2", "-p", "app"]);
  check(
    `${side}: strict --instance mismatch refused without offline fallback`,
    badInst.exitCode === 1 && badInst.stderr.includes("999999"),
    badInst,
  );

  const finalOffline = JSON.parse((await runCli(side, ["tags", "list", "-p", "app", "--json"])).stdout);
  offlineSnapshots[side] = finalOffline.tags.map((t) => ({ name: t.name, color: t.color }));
}
check(
  "TS == RS offline tag list parity after add/rename/remove/refusals",
  JSON.stringify(offlineSnapshots.rs) === JSON.stringify(offlineSnapshots.ts),
  offlineSnapshots,
);

// =========================================================================
// 2. Live running-server mode (HTTP discovery -> Bearer auth -> live routes)
// =========================================================================
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`);
      return r.ok;
    });
    check(`${side}: live server started on ${PORTS[side]}`, Boolean(ready));
  }

  const liveSnapshots = {};
  for (const side of SIDES) {
    // Live add (default color)
    const addLive = await runCli(side, ["tags", "add", "Hotfix", "-p", "app"]);
    check(
      `${side}: live tags add hits running server (stderr target line, no direct-write)`,
      addLive.exitCode === 0 &&
        addLive.stdout.includes("Added: Hotfix (") &&
        addLive.stderr.includes(`at 127.0.0.1:${PORTS[side]}`) &&
        !addLive.stderr.includes("written directly"),
      addLive,
    );

    // Live rename
    const renLive = await runCli(side, ["tags", "rename", "hotfix", "P0", "-p", "app"]);
    check(
      `${side}: live tags rename succeeds`,
      renLive.exitCode === 0 &&
        renLive.stdout.includes("Renamed: Hotfix → P0") &&
        renLive.stderr.includes(`at 127.0.0.1:${PORTS[side]}`),
      renLive,
    );

    // Live list --json (from nested CWD)
    const listLive = await runCli(side, ["tags", "list", "--json"], { cwd: "/scratch/work/app/nested" });
    const parsedLive = JSON.parse(listLive.stdout);
    liveSnapshots[side] = parsedLive.tags.map((t) => ({ name: t.name, color: t.color }));
    check(
      `${side}: live tags list --json includes P0 with default #6b7280`,
      listLive.exitCode === 0 && liveSnapshots[side].some((t) => t.name === "P0" && t.color === "#6b7280"),
      liveSnapshots[side],
    );

    // Live remove
    const remLive = await runCli(side, ["tags", "remove", "P0", "-p", "app"]);
    check(
      `${side}: live tags remove succeeds`,
      remLive.exitCode === 0 && remLive.stdout.includes("Removed: P0"),
      remLive,
    );
  }
  check(
    "TS == RS live tag list parity",
    JSON.stringify(liveSnapshots.rs) === JSON.stringify(liveSnapshots.ts),
    liveSnapshots,
  );
} finally {
  for (const side of SIDES) {
    try { servers[side]?.kill("SIGTERM"); } catch {}
  }
  for (const side of SIDES) {
    try { await servers[side]?.exited; } catch {}
  }
}

console.log(`p15-cli-tags: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
