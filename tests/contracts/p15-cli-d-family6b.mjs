// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 6 (part 2): `ppm system`
//   processes, process, kill, signal, resources, services, service.
// Every case runs the same command through both binaries and compares exit code, stdout and stderr
// (minus the per-binary "→ …" / "[config]" notices and the side's own home). Phase 1 has no server:
// every command either fails on its arguments or says the Task Manager lives in the running PPM.
// Phase 2 runs both CLIs against a live server of their own side. The process table and the machine's
// figures differ between two servers, so what they print is compared by shape (columns, labels,
// counts); what is deterministic (errors, a pid that is not running, a `sleep` this script starts,
// signals and kill of it) is compared exactly.
import { mkdirSync } from "node:fs";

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
  // A command that never answers fails its case instead of holding the whole run.
  const timer = setTimeout(() => proc.kill(9), 120_000);
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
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

// ---- how a result is read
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
// A JSON value reduced to its shape: keys and types, arrays by their first element.
function shapeOf(v) {
  if (Array.isArray(v)) return v.length ? [shapeOf(v[0])] : [];
  if (v && typeof v === "object") return Object.fromEntries(Object.keys(v).sort().map((k) => [k, shapeOf(v[k])]));
  return v === null ? "null" : typeof v;
}
// What a table or a block of labelled lines has in common between two machines' answers.
function lineShape(text) {
  return text
    .split("\n")
    .map((l) => l.replace(/[0-9][0-9,.]*/g, "#"))
    .map((l) => (l.startsWith("|") ? l.split("|").map((c) => c.trim()).filter(Boolean)[0] : l));
}
const tableHead = (text) => {
  const lines = text.split("\n");
  const i = lines.findIndex((l) => l.startsWith("| "));
  return i < 0 ? null : lines[i].split("|").map((c) => c.trim()).filter(Boolean);
};
const bodyRows = (text) => text.split("\n").filter((l) => l.startsWith("| ")).length - 1;

const exact = (ts, rs) =>
  rs !== undefined && ts.exitCode === rs.exitCode && canonical(ts.stdout) === canonical(rs.stdout) && ts.stderr === rs.stderr;

function sameShape(kind) {
  return (ts, rs) => {
    if (!rs || ts.exitCode !== rs.exitCode || ts.stderr !== rs.stderr) return false;
    // A command that failed (a host without systemd, say) has no shape to compare: its words are.
    if (ts.exitCode !== 0) return exact(ts, rs);
    if (kind === "json") {
      try {
        return JSON.stringify(shapeOf(JSON.parse(ts.stdout))) === JSON.stringify(shapeOf(JSON.parse(rs.stdout)));
      } catch {
        return false;
      }
    }
    if (kind === "table") {
      return (
        JSON.stringify(tableHead(ts.stdout)) === JSON.stringify(tableHead(rs.stdout)) &&
        bodyRows(ts.stdout) === bodyRows(rs.stdout) &&
        JSON.stringify(ts.stdout.split("\n").at(-2).replace(/\d+/g, "#")) === JSON.stringify(rs.stdout.split("\n").at(-2).replace(/\d+/g, "#"))
      );
    }
    // "lines": the same labels in the same order, digits masked.
    return JSON.stringify(lineShape(ts.stdout).map((l) => l.replace(/[^A-Za-z:%*!]/g, "").slice(0, 8))) ===
      JSON.stringify(lineShape(rs.stdout).map((l) => l.replace(/[^A-Za-z:%*!]/g, "").slice(0, 8)));
  };
}

// =========================================================================
const AI = { PPM_AI_CHAT: "1" };
const NOT_RUNNING = "999999999";

async function offlineScenario(side) {
  const out = [];
  const run = async (label, args, env) => out.push([label, await runCli(side, args, env), exact]);
  await run("processes", ["system", "processes"]);
  await run("processesSortBad", ["system", "processes", "--sort", "disk"]);
  await run("processesLimitZero", ["system", "processes", "-n", "0"]);
  await run("processesLimitText", ["system", "processes", "-n", "abc"]);
  await run("processesLimitFraction", ["system", "processes", "--limit", "1.5"]);
  await run("processesLimitSign", ["system", "processes", "-n", "+5"]);
  await run("processDetailsText", ["system", "process", "abc"]);
  await run("processDetailsZero", ["system", "process", "0"]);
  await run("processDetails", ["system", "process", "1"]);
  await run("killText", ["system", "kill", "abc"]);
  await run("killNegative", ["system", "kill", "-1"]);
  await run("kill", ["system", "kill", "1"]);
  await run("killAi", ["system", "kill", "1"], AI);
  await run("killAiBlankName", ["system", "kill", "1", "--expect-name", "  "], AI);
  await run("signalBad", ["system", "signal", "1", "FOO"]);
  await run("signalBadPid", ["system", "signal", "abc", "TERM"]);
  await run("signalBadBoth", ["system", "signal", "abc", "FOO"]);
  await run("signal", ["system", "signal", "1", "sigterm"]);
  await run("signalSigOnly", ["system", "signal", "1", "SIG"]);
  await run("resources", ["system", "resources"]);
  await run("services", ["system", "services"]);
  await run("service", ["system", "service", "sshd.service"]);
  await run("serviceAction", ["system", "service", "stop", "sshd.service"]);
  await run("serviceBadAction", ["system", "service", "dance", "sshd.service"]);
  await run("serviceBothScopes", ["system", "services", "--user", "--system"]);
  return out;
}

// One `sleep` this script starts, so a kill and a signal have a target both servers can see.
async function withSleeper(fn) {
  const proc = Bun.spawn(["/usr/bin/sleep", "300"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
  try {
    return await fn(proc.pid);
  } finally {
    try {
      proc.kill(9);
    } catch {}
  }
}

async function liveScenario(side) {
  const out = [];
  const add = (label, r, how = exact) => out.push([label, r, how]);
  const run = async (label, args, env, how) => add(label, await runCli(side, args, env), how);

  await run("processesJson", ["system", "processes", "--json"], {}, sameShape("json"));
  await run("processesTable", ["system", "processes", "-n", "3"], {}, sameShape("table"));
  await run("processesCpuTable", ["system", "processes", "--sort", "cpu", "-n", "2"], {}, sameShape("table"));
  await run("processesCpuJson", ["system", "processes", "--sort", "cpu", "-n", "1", "--json"], {}, sameShape("json"));
  // (a filter that matches nothing cannot be asked for: its text is in the CLI's own command line)
  await run("processesNoMatchJson", ["system", "processes", "--filter", "no-such-process-name-zzz", "--json"], {}, sameShape("json"));
  await run("resources", ["system", "resources"], {}, sameShape("lines"));
  await run("resourcesJson", ["system", "resources", "--json"], {}, sameShape("json"));
  await run("processNotRunning", ["system", "process", NOT_RUNNING]);
  await run("killNotRunning", ["system", "kill", NOT_RUNNING]);
  await run("killForceNotRunning", ["system", "kill", NOT_RUNNING, "--force"]);
  await run("signalNotRunning", ["system", "signal", NOT_RUNNING, "TERM"]);
  await run("killAiNoName", ["system", "kill", NOT_RUNNING], AI);
  await run("killAiNotRunning", ["system", "kill", NOT_RUNNING, "--expect-name", "sleep"], AI);
  await run("services", ["system", "services"], {}, sameShape("table"));
  await run("servicesFilterNone", ["system", "services", "--filter", "no-such-unit-zzz"]);
  await run("servicesJson", ["system", "services", "--json"], {}, sameShape("json"));
  await run("serviceMissing", ["system", "service", "no-such-unit-zzz.service"]);
  await run("serviceMissingUser", ["system", "service", "--user", "no-such-unit-zzz.service"]);
  await run("serviceStopMissing", ["system", "service", "stop", "no-such-unit-zzz.service"]);
  await run("serviceBadAction", ["system", "service", "dance", "x.service"]);

  // A process this script owns: pid masked, everything else exact.
  await withSleeper(async (pid) => {
    const mask = (r) => ({ ...r, stdout: r.stdout.replaceAll(String(pid), "<pid>"), stderr: r.stderr.replaceAll(String(pid), "<pid>") });
    const runPid = async (label, args, env, how) => add(label, mask(await runCli(side, args, env)), how);
    // The filter text is in the CLI's own command line too, so two rows match: take the sleeper.
    add("sleeperFind", await runCli(side, ["system", "processes", "--filter", String(pid), "--json"]), (ts, rs) => {
      if (!rs || ts.exitCode !== rs.exitCode) return false;
      const row = (r) => {
        const p = JSON.parse(r.stdout).processes.find((x) => x.name === "sleep");
        return p && JSON.stringify([p.name, p.command, p.ppm, p.protected, typeof p.startedAt, typeof p.ramMB]);
      };
      return Boolean(row(ts)) && row(ts) === row(rs);
    });
    await runPid("sleeperDetails", ["system", "process", String(pid)], {}, sameShape("lines"));
    await runPid("signalWrongName", ["system", "signal", String(pid), "STOP", "--expect-name", "not-sleep"]);
    await runPid("signalStop", ["system", "signal", String(pid), "stop", "--expect-name", "sleep"]);
    await runPid("signalCont", ["system", "signal", String(pid), "SIGCONT"]);
    await runPid("signalAiNoName", ["system", "signal", String(pid), "CONT"], AI);
    await runPid("killWrongName", ["system", "kill", String(pid), "--expect-name", "not-sleep"]);
    await runPid("killTerm", ["system", "kill", String(pid), "--expect-name", "sleep"]);
    await runPid("killGone", ["system", "kill", String(pid)]);
  });
  await withSleeper(async (pid) => {
    const mask = (r) => ({ ...r, stdout: r.stdout.replaceAll(String(pid), "<pid>"), stderr: r.stderr.replaceAll(String(pid), "<pid>") });
    add("killForce", mask(await runCli(side, ["system", "kill", String(pid), "--force"])));
  });
  await withSleeper(async (pid) => {
    const mask = (r) => ({ ...r, stdout: r.stdout.replaceAll(String(pid), "<pid>"), stderr: r.stderr.replaceAll(String(pid), "<pid>") });
    add("killTree", mask(await runCli(side, ["system", "kill", String(pid), "--tree", "--expect-name", "sleep"], AI)));
  });
  return out;
}

function compare(phase, tsRows, rsRows) {
  for (let i = 0; i < tsRows.length; i++) {
    const [label, ts, how] = tsRows[i];
    const rs = rsRows[i] && rsRows[i][0] === label ? rsRows[i][1] : undefined;
    check(`${phase} ${label}`, how(ts, rs), { ts, rs });
  }
  check(`${phase}: same number of cases`, tsRows.length === rsRows.length, { ts: tsRows.length, rs: rsRows.length });
}

mkdirSync("/scratch/proj", { recursive: true });

console.log("# phase 1: no server");
{
  const ts = await offlineScenario("ts");
  const rs = await offlineScenario("rs");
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
    live[side] = await liveScenario(side);
  } finally {
    proc.kill();
    await proc.exited;
  }
}
compare("live", live.ts, live.rs);

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
