// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b3) `logs` commands:
//   logs [-n|--tail] [-f|--follow] [-l|--level] [--clear],
//   logs issues [--dismissed] [--json], logs issues auto <on|off>,
//   logs issues dismiss <id>, logs issues undismiss [id|--all],
//   logs report draft (missing issue validation + offline refusal).
import { appendFileSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8495),
  rs: Number(process.env.PPM_RS_PORT || 8497),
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

async function runCli(side, args, extraEnv = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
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

// =========================================================================
// 1. Offline `ppm logs` (missing, empty, level filter, tail, follow, clear)
//    + offline refusal for `logs issues` / `logs report draft`
// =========================================================================
for (const side of SIDES) {
  const home = HOMES[side];
  const logFile = join(home, "ppm.log");
  rmSync(logFile, { force: true });

  const missingRes = await runCli(side, ["logs"]);
  check(
    `${side}: logs reports missing log file`,
    missingRes.exitCode === 0 && missingRes.stdout.includes("No log file found. Start PPM daemon first."),
    missingRes,
  );

  writeFileSync(logFile, "   \n");
  const emptyRes = await runCli(side, ["logs"]);
  check(
    `${side}: logs reports empty log file`,
    emptyRes.exitCode === 0 && emptyRes.stdout.includes("Log file is empty."),
    emptyRes,
  );

  const sampleLog = [
    "orphan continuation line before first record",
    "[2026-12-03T10:00:00.000Z] [DEBUG] [chat] debug detail",
    "  debug continuation",
    "[2026-12-03T10:00:01.000Z] [INFO] [server] info boot",
    "[2026-12-03T10:00:02.000Z] [WARN] [server] warn slow query",
    "  at query.ts:42",
    "[2026-12-03T10:00:03.000Z] [ERROR] [tunnel] tunnel dropped",
    "[2026-12-03T10:00:04.000Z] [FATAL] [server] fatal crash",
  ].join("\n") + "\n";
  writeFileSync(logFile, sampleLog);

  const badLevel = await runCli(side, ["logs", "--level", "bogus"]);
  check(
    `${side}: logs --level bogus exits 1 with valid levels list`,
    badLevel.exitCode !== 0 &&
      badLevel.stderr.includes('Unknown level "bogus"') &&
      badLevel.stderr.includes("debug, info, warn, error, fatal"),
    badLevel,
  );

  const warnRes = await runCli(side, ["logs", "--level", "WARN"]);
  check(
    `${side}: logs --level WARN filters out orphan/debug/info and preserves warn continuation`,
    warnRes.exitCode === 0 &&
      !warnRes.stdout.includes("orphan continuation") &&
      !warnRes.stdout.includes("debug detail") &&
      !warnRes.stdout.includes("debug continuation") &&
      !warnRes.stdout.includes("info boot") &&
      warnRes.stdout.includes("warn slow query") &&
      warnRes.stdout.includes("at query.ts:42") &&
      warnRes.stdout.includes("tunnel dropped") &&
      warnRes.stdout.includes("fatal crash"),
    warnRes,
  );

  const tailRes = await runCli(side, ["logs", "-n", "3", "-l", "warn"]);
  check(
    `${side}: logs -n 3 -l warn shows the last 2 filtered records (plus trailing newline slot)`,
    tailRes.exitCode === 0 &&
      !tailRes.stdout.includes("warn slow query") &&
      !tailRes.stdout.includes("at query.ts:42") &&
      tailRes.stdout.includes("tunnel dropped") &&
      tailRes.stdout.includes("fatal crash"),
    tailRes,
  );
  const tailTwo = await runCli(side, ["logs", "-n", "2", "-l", "warn"]);
  check(
    `${side}: logs -n 2 -l warn matches trailing-newline split parity (fatal crash only)`,
    tailTwo.exitCode === 0 &&
      !tailTwo.stdout.includes("tunnel dropped") &&
      tailTwo.stdout.includes("fatal crash"),
    tailTwo,
  );

  // Signed --tail=+2 and --tail=-2 on 5 lines a..e without trailing newline (JS slice(-lines))
  writeFileSync(logFile, "a\nb\nc\nd\ne");
  const tailPlus = await runCli(side, ["logs", "--tail=+2"]);
  const tailMinus = await runCli(side, ["logs", "--tail=-2"]);
  const plusLines = tailPlus.stdout.trim().split("\n").slice(-2).join(",");
  const minusLines = tailMinus.stdout.trim().split("\n").slice(-3).join(",");
  check(
    `${side}: logs --tail=+2 prints d,e and --tail=-2 prints c,d,e`,
    tailPlus.exitCode === 0 &&
      tailMinus.exitCode === 0 &&
      plusLines === "d,e" &&
      !tailPlus.stdout.includes("\nc\n") &&
      minusLines === "c,d,e" &&
      !tailMinus.stdout.includes("\nb\n"),
    { tailPlus, tailMinus, plusLines, minusLines },
  );

  // ECMAScript parseInt leading whitespace parity: U+FEFF is trimmed (+2 -> d,e); U+0085 is NOT (-2 -> NaN -> all 5)
  const tailBomPlus = await runCli(side, ["logs", "--tail=\uFEFF+2"]);
  const tailNelMinus = await runCli(side, ["logs", "--tail=\u0085-2"]);
  const bomBody = tailBomPlus.stdout
    .split("\n")
    .filter((l) => /^[a-e]$/.test(l))
    .join(",");
  const nelBody = tailNelMinus.stdout
    .split("\n")
    .filter((l) => /^[a-e]$/.test(l))
    .join(",");
  check(
    `${side}: logs --tail=\\uFEFF+2 prints d,e and --tail=\\u0085-2 prints a,b,c,d,e`,
    tailBomPlus.exitCode === 0 &&
      tailNelMinus.exitCode === 0 &&
      bomBody === "d,e" &&
      nelBody === "a,b,c,d,e",
    { tailBomPlus, tailNelMinus, bomBody, nelBody },
  );

  // 60 lines without trailing newline: omitted --tail defaults to 50 (L11..L60), --tail= passes "" -> NaN -> all 60 (L01..L60)
  const sixtyLines = Array.from({ length: 60 }, (_, idx) => `L${String(idx + 1).padStart(2, "0")}`).join("\n");
  writeFileSync(logFile, sixtyLines);
  const tailDefault = await runCli(side, ["logs"]);
  const tailEmpty = await runCli(side, ["logs", "--tail="]);
  const defaultMatches = tailDefault.stdout.split("\n").filter((l) => /^L\d\d$/.test(l));
  const emptyMatches = tailEmpty.stdout.split("\n").filter((l) => /^L\d\d$/.test(l));
  check(
    `${side}: 60-line file omitted --tail prints 50 (L11..L60) while --tail= prints all 60 (L01..L60)`,
    tailDefault.exitCode === 0 &&
      tailEmpty.exitCode === 0 &&
      defaultMatches.length === 50 &&
      defaultMatches[0] === "L11" &&
      defaultMatches[49] === "L60" &&
      emptyMatches.length === 60 &&
      emptyMatches[0] === "L01" &&
      emptyMatches[59] === "L60",
    {
      defaultCount: defaultMatches.length,
      defaultFirst: defaultMatches[0],
      defaultLast: defaultMatches[defaultMatches.length - 1],
      emptyCount: emptyMatches.length,
      emptyFirst: emptyMatches[0],
      emptyLast: emptyMatches[emptyMatches.length - 1],
    },
  );

  // Invalid UTF-8 byte renders U+FFFD and continues to valid lines after it
  writeFileSync(logFile, Buffer.from([0x62, 0x61, 0x64, 0xff, 0x62, 0x79, 0x74, 0x65, 0x0a, ...Buffer.from("valid-after-bad-utf8\n")]));
  const lossyRes = await runCli(side, ["logs"]);
  check(
    `${side}: logs renders invalid UTF-8 as U+FFFD and continues reading valid lines`,
    lossyRes.exitCode === 0 &&
      lossyRes.stdout.includes("\uFFFD") &&
      lossyRes.stdout.includes("valid-after-bad-utf8"),
    lossyRes,
  );

  // ppm-rs only (ppm/85, docs/deviations.md): `--source`, `--since`, `--grep` keep whole records,
  // and every printed line has its secrets masked. The reference has none of these options.
  if (side === "rs") {
    writeFileSync(logFile, sampleLog);
    const bySource = await runCli(side, ["logs", "--source", "tunnel"]);
    check(
      `${side}: logs --source tunnel keeps only that area's records`,
      bySource.exitCode === 0 && bySource.stdout.includes("tunnel dropped") && !bySource.stdout.includes("info boot"),
      bySource,
    );
    const byGrep = await runCli(side, ["logs", "--grep", "QUERY.TS"]);
    check(
      `${side}: logs --grep matches any case and keeps the whole record`,
      byGrep.exitCode === 0 && byGrep.stdout.includes("warn slow query") && byGrep.stdout.includes("at query.ts:42") &&
        !byGrep.stdout.includes("tunnel dropped"),
      byGrep,
    );
    const bySince = await runCli(side, ["logs", "--since=2026-12-03T10:00:03Z"]);
    check(
      `${side}: logs --since drops older records`,
      bySince.exitCode === 0 && bySince.stdout.includes("tunnel dropped") && bySince.stdout.includes("fatal crash") &&
        !bySince.stdout.includes("warn slow query"),
      bySince,
    );
    const none = await runCli(side, ["logs", "--grep", "no-such-text-anywhere"]);
    check(`${side}: logs --grep with no match says so`, none.exitCode === 0 && none.stdout.includes("No log lines match."), none);
    const badSource = await runCli(side, ["logs", "--source", "bogus"]);
    check(
      `${side}: logs --source bogus exits 1 naming the areas`,
      badSource.exitCode !== 0 && badSource.stderr.includes('Unknown source "bogus"') && badSource.stderr.includes("tunnel"),
      badSource,
    );
    const badSince = await runCli(side, ["logs", "--since", "yesterday-ish"]);
    check(`${side}: logs --since with a bad time exits 1`, badSince.exitCode !== 0 && badSince.stderr.includes("--since"), badSince);
    writeFileSync(logFile, "[2026-12-03T10:00:05.000Z] [WARN] [proxy] retry with password=hunter2 and Authorization: Bearer abc.def\n");
    const masked = await runCli(side, ["logs"]);
    check(
      `${side}: logs masks secrets in what it prints`,
      masked.exitCode === 0 && masked.stdout.includes("retry with") && !masked.stdout.includes("hunter2") && !masked.stdout.includes("abc.def"),
      masked,
    );
  }

  // Restore sampleLog for follow + shrink + clear tests
  writeFileSync(logFile, sampleLog);

  // `--follow` with `--level error`: streams newly appended error + continuation, skips info
  {
    const cmd =
      side === "ts"
        ? ["/tools/bun", "/oracle/src/index.ts", "logs", "-f", "-l", "error"]
        : ["/tools/ppm-server", "logs", "-f", "-l", "error"];
    const proc = Bun.spawn(cmd, {
      env: baseEnv(),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    await Bun.sleep(350);
    appendFileSync(
      logFile,
      "[2026-12-03T10:00:05.000Z] [INFO] [server] follow-skip-info\n" +
        "[2026-12-03T10:00:06.000Z] [ERROR] [server] follow-hit-error\n" +
        "  follow-stack-frame\n",
    );
    await Bun.sleep(450);
    try {
      proc.kill("SIGTERM");
    } catch {}
    const out = stripAnsi(await new Response(proc.stdout).text());
    await Promise.race([proc.exited, Bun.sleep(2000)]);
    check(
      `${side}: logs -f -l error streams appended error + continuation and skips info`,
      out.includes("Following logs") &&
        !out.includes("follow-skip-info") &&
        out.includes("follow-hit-error") &&
        out.includes("follow-stack-frame"),
      { out },
    );
  }

  // `--follow` across `--clear` shrink: preserves prior lastSize and only emits once file exceeds it
  {
    const initialBody = "x".repeat(80) + "\n";
    writeFileSync(logFile, initialBody);
    const cmd =
      side === "ts"
        ? ["/tools/bun", "/oracle/src/index.ts", "logs", "-f"]
        : ["/tools/ppm-server", "logs", "-f"];
    const proc = Bun.spawn(cmd, {
      env: baseEnv(),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    await Bun.sleep(350);
    // Shrink via --clear, then write fewer bytes than initialBody.length (81) -> MUST NOT emit
    await runCli(side, ["logs", "--clear"]);
    appendFileSync(logFile, "SHORT_BELOW_OLD_SIZE\n");
    await Bun.sleep(350);
    // Now grow past 81 bytes -> only the bytes past offset 81 emit
    appendFileSync(logFile, "P".repeat(70) + "PAST_OLD_SIZE_MARKER\n");
    await Bun.sleep(450);
    try {
      proc.kill("SIGTERM");
    } catch {}
    const out = stripAnsi(await new Response(proc.stdout).text());
    await Promise.race([proc.exited, Bun.sleep(2000)]);
    check(
      `${side}: logs -f keeps lastSize after --clear shrink and resumes only past prior length`,
      out.includes("Following logs") &&
        !out.includes("SHORT_BELOW_OLD_SIZE") &&
        out.includes("PAST_OLD_SIZE_MARKER"),
      { out },
    );
  }

  const clearRes = await runCli(side, ["logs", "--clear"]);
  check(
    `${side}: logs --clear truncates ppm.log`,
    clearRes.exitCode === 0 &&
      clearRes.stdout.includes("Logs cleared.") &&
      readFileSync(logFile, "utf8") === "",
    clearRes,
  );

  // Offline `logs issues` and `logs report draft` MUST refuse when no PPM runs
  const offIssues = await runCli(side, ["logs", "issues"]);
  check(
    `${side}: offline logs issues refuses without running server`,
    offIssues.exitCode !== 0 && offIssues.stderr.includes("The Logs window's issues live in the running PPM"),
    offIssues,
  );
  const offDraft = await runCli(side, ["logs", "report", "draft", "iss-demo-1"]);
  check(
    `${side}: offline logs report draft refuses without running server`,
    offDraft.exitCode !== 0 && offDraft.stderr.includes("The Logs window's issues live in the running PPM"),
    offDraft,
  );
}

// =========================================================================
// 2. Live running-server `logs issues *` & `logs report draft`
// =========================================================================
for (const side of SIDES) {
  const port = PORTS[side];
  const home = HOMES[side];
  mkdirSync(home, { recursive: true });
  await runCli(side, ["config", "set", "host", "127.0.0.1"]);
  await runCli(side, ["config", "set", "port", String(port)]);
  await runCli(side, ["config", "set", "tunnel.enabled", "false"]);

  // Seed ppm.log with a recent ERROR and matching logs-issues.json (auto: false -> zero AI calls)
  const now = Date.now();
  const iso = new Date(now).toISOString();
  writeFileSync(
    join(home, "ppm.log"),
    `[${iso}] [ERROR] [server] database lock timeout\n[${iso}] [ERROR] [server] database lock timeout\n`,
  );
  writeFileSync(
    join(home, "logs-issues.json"),
    JSON.stringify(
      {
        version: 1,
        auto: false,
        issues: [
          {
            id: "iss-demo-1",
            cls: "bug",
            title: "Database lock timeout",
            area: "Server",
            why: "Repeated lock timeouts in fixture.",
            fingerprints: ["server|server|error|database lock timeout"],
            createdAt: now - 1000,
            lastSeen: now,
          },
        ],
        dismissed: {},
        skipped: {},
        analyzedAt: now,
        attemptedAt: now,
      },
      null,
      2,
    ),
  );

  const srv = startLiveServer(side, port);
  try {
    const healthy = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`);
      return r.ok;
    }, 10_000);
    check(`${side}: live server answers /api/health on ${port}`, Boolean(healthy));

    const issuesJson = await runCli(side, ["logs", "issues", "--json"]);
    let parsed = null;
    try {
      parsed = JSON.parse(issuesJson.stdout);
    } catch {}
    check(
      `${side}: logs issues --json returns pure JSON with seeded iss-demo-1`,
      issuesJson.exitCode === 0 &&
        parsed?.auto === false &&
        Array.isArray(parsed?.issues) &&
        parsed.issues.some((i) => i.id === "iss-demo-1" && i.count >= 2 && i.dismissed === false),
      { exitCode: issuesJson.exitCode, stdout: issuesJson.stdout.slice(0, 400), stderr: issuesJson.stderr },
    );

    const issuesTable = await runCli(side, ["logs", "issues"]);
    check(
      `${side}: logs issues prints table and summary line`,
      issuesTable.exitCode === 0 &&
        issuesTable.stdout.includes("iss-demo-1") &&
        issuesTable.stdout.includes("Database lock timeout") &&
        issuesTable.stdout.includes("auto off"),
      issuesTable,
    );

    const autoBad = await runCli(side, ["logs", "issues", "auto", "maybe"]);
    check(
      `${side}: logs issues auto maybe exits 1`,
      autoBad.exitCode !== 0 && autoBad.stderr.includes("Use on or off"),
      autoBad,
    );

    const autoOn = await runCli(side, ["logs", "issues", "auto", "on"]);
    const autoOff = await runCli(side, ["logs", "issues", "auto", "off"]);
    check(
      `${side}: logs issues auto on / off toggles cleanly`,
      autoOn.exitCode === 0 &&
        autoOn.stdout.includes("Automatic sorting on") &&
        autoOff.exitCode === 0 &&
        autoOff.stdout.includes("Automatic sorting off"),
      { autoOn, autoOff },
    );

    const dismissMissing = await runCli(side, ["logs", "issues", "dismiss", "no-such-id"]);
    check(
      `${side}: logs issues dismiss missing returns error`,
      dismissMissing.exitCode !== 0 && dismissMissing.stderr.includes("No such issue"),
      dismissMissing,
    );

    const dismissOk = await runCli(side, ["logs", "issues", "dismiss", "iss-demo-1"]);
    const afterDismissDefault = await runCli(side, ["logs", "issues"]);
    const afterDismissAll = await runCli(side, ["logs", "issues", "--dismissed"]);
    check(
      `${side}: logs issues dismiss hides issue until --dismissed is passed`,
      dismissOk.exitCode === 0 &&
        dismissOk.stdout.includes("Issue iss-demo-1 dismissed") &&
        afterDismissDefault.exitCode === 0 &&
        afterDismissDefault.stdout.includes("No issues (dismissed ones are hidden; --dismissed shows them).") &&
        afterDismissAll.exitCode === 0 &&
        afterDismissAll.stdout.includes("iss-demo-1") &&
        afterDismissAll.stdout.includes("bug (dismissed)"),
      { dismissOk, afterDismissDefault, afterDismissAll },
    );

    const undismissNone = await runCli(side, ["logs", "issues", "undismiss"]);
    const undismissBoth = await runCli(side, ["logs", "issues", "undismiss", "iss-demo-1", "--all"]);
    check(
      `${side}: logs issues undismiss validates mutually exclusive id / --all`,
      undismissNone.exitCode !== 0 &&
        undismissNone.stderr.includes("Name one issue, or pass --all") &&
        undismissBoth.exitCode !== 0 &&
        undismissBoth.stderr.includes("Name one issue, or pass --all"),
      { undismissNone, undismissBoth },
    );

    const undismissOne = await runCli(side, ["logs", "issues", "undismiss", "iss-demo-1"]);
    const afterUndismissOne = await runCli(side, ["logs", "issues"]);
    check(
      `${side}: logs issues undismiss <id> restores issue`,
      undismissOne.exitCode === 0 &&
        undismissOne.stdout.includes("Issue iss-demo-1 is back") &&
        afterUndismissOne.stdout.includes("iss-demo-1"),
      { undismissOne, afterUndismissOne },
    );

    await runCli(side, ["logs", "issues", "dismiss", "iss-demo-1"]);
    const undismissAll = await runCli(side, ["logs", "issues", "undismiss", "--all"]);
    const afterUndismissAll = await runCli(side, ["logs", "issues"]);
    check(
      `${side}: logs issues undismiss --all restores all dismissed issues`,
      undismissAll.exitCode === 0 &&
        undismissAll.stdout.includes("Every dismissed issue is back") &&
        afterUndismissAll.stdout.includes("iss-demo-1"),
      { undismissAll, afterUndismissAll },
    );

    const draftMissing = await runCli(side, ["logs", "report", "draft", "does-not-exist"]);
    check(
      `${side}: logs report draft rejects unknown issue ID`,
      draftMissing.exitCode !== 0 &&
        draftMissing.stderr.includes("No issue does-not-exist"),
      draftMissing,
    );
  } finally {
    try {
      srv.kill("SIGTERM");
    } catch {}
    await Promise.race([srv.exited, Bun.sleep(3000)]);
  }
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
