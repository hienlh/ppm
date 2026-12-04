// Paired TS (76b70b9d1) == Rust contract for `ppm console-host status | off` on a host with no Console Host
// service (everything but Windows): the status the CLI prints, `off`'s refusal, the path counts read from the
// PPM folder, the `--json` shape, every help page, and the same commands through a running PPM, with an AI chat's
// refusal and an endpoint no PPM answers for. Exit code, stdout and stderr must be byte-identical after the side's
// own paths, the banner version and the server's port are normalised.
import { mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8525),
  rs: Number(process.env.PPM_RS_PORT || 8523),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const DB_FILES = { ts: "ppm.db", rs: "ppm-rs.db" };
const SIDES = ["ts", "rs"];

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log("PASS " + label);
  } else {
    failed++;
    console.error("FAIL " + label, detail === undefined ? "" : typeof detail === "string" ? detail : JSON.stringify(detail, null, 1));
  }
}

function norm(side, text) {
  return String(text ?? "")
    .replaceAll("/scratch/reference", "<HOME>")
    .replaceAll("/scratch/rust", "<HOME>")
    .replace(/PPM v\d+\.\d+\.\d+\S*/g, "PPM v<V>")
    .replace(/ppm(-rs)?\.db/g, "<DB>")
    .replace(/^\[(db|config)\] .*\n/gm, "")
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<P>");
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

async function runCli(side, args, { env = {} } = {}) {
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, { cwd: "/oracle", env: baseEnv(env), stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

/** The same argv on both sides; every output and the exit code must match. */
async function pair(label, args, { env, expect } = {}) {
  const out = {};
  for (const side of SIDES) {
    const r = await runCli(side, args, { env });
    out[side] = { exitCode: r.exitCode, stdout: norm(side, r.stdout), stderr: norm(side, r.stderr) };
  }
  const same = out.ts.exitCode === out.rs.exitCode && out.ts.stdout === out.rs.stdout && out.ts.stderr === out.rs.stderr;
  const expected = expect ? expect(out.ts) : true;
  check(label + (expected ? "" : " [oracle did not do what the case expects]"), same && expected, same ? out.ts : out);
  return out;
}

const ok = (r) => r.exitCode === 0;
const fails = (r) => r.exitCode === 1;

const statsFile = (side) => join(HOMES[side], "console-host-paths.json");
/** `text` is a string or raw bytes (a Buffer), written as it is to each side's file. */
function writeStats(text) {
  for (const side of SIDES) {
    mkdirSync(HOMES[side], { recursive: true });
    if (text === null) rmSync(statsFile(side), { force: true });
    else writeFileSync(statsFile(side), text);
  }
}

// ---- 1. no PPM running -------------------------------------------------------------------------------------------------

writeStats(null);
await pair("status: no PPM, no counts yet", ["console-host", "status"], {
  expect: (r) => ok(r) && r.stderr.includes("No PPM is running; asked the service directly") && r.stdout.includes("not available on this platform"),
});
await pair("status --json: no PPM", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).supported === false,
});
await pair("off: no PPM", ["console-host", "off"], {
  expect: (r) => fails(r) && r.stderr.includes("Could not switch the service off: the service is not running"),
});

const stats = JSON.stringify({
  counts: { direct: 3, "direct-window": 1, relay: 2, legacy: 1, blocked: 7 },
  fallbacks: 4,
  last: { path: "relay", at: "2026-12-01T07:00:00.000Z", reason: "r".repeat(120) },
});
writeStats(stats);
await pair("status: no PPM, with counts", ["console-host", "status"], {
  expect: (r) => ok(r) && r.stdout.includes("Openings:       Tailscale 4, through PPM 2, old path 1, blocked 7") && r.stdout.includes("Old path used:  4 time(s)"),
});
await pair("status --json: no PPM, with counts (the reason is capped at 80)", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).paths.last.reason.length === 80,
});
// Junk in the file is dropped field by field, a file that is not JSON reads as no counts.
writeStats(JSON.stringify({ counts: { direct: -1, relay: 2.5, legacy: "x", blocked: 9007199254740992, "direct-window": 5 }, fallbacks: 1.5, last: { path: "nope", at: "t" } }));
await pair("status --json: no PPM, junk counts", ["console-host", "status", "--json"], { expect: ok });
writeStats(JSON.stringify({ counts: { relay: 1 }, last: { path: "legacy", at: "2026-12-02T00:00:00.000Z" } }));
await pair("status --json: no PPM, a partial file and a last without a reason", ["console-host", "status", "--json"], { expect: ok });
writeStats("{not json");
await pair("status: no PPM, a file that is not JSON", ["console-host", "status"], { expect: ok });
// Raw file fixtures: what `readFileSync(file, "utf8")` and the engine's `JSON.parse` make of the bytes.
const counts = (c) => JSON.stringify({ counts: c });
writeStats('{"counts":{"direct":1e1,"direct-window":1.0,"relay":-0,"legacy":2.5,"blocked":1E+1},"fallbacks":1e0}');
await pair("status --json: whole numbers written as 1e1, 1.0, -0 and 1E+1", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).paths.counts.direct === 10 && JSON.parse(r.stdout).paths.counts["direct-window"] === 1 && JSON.parse(r.stdout).paths.counts.blocked === 10,
});
writeStats('{"counts":{"direct":1e400,"relay":3},"fallbacks":2}');
await pair("status --json: a count of 1e400 (Infinity) drops that count, not the file", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).paths.counts.relay === 3 && JSON.parse(r.stdout).paths.fallbacks === 2,
});
writeStats(JSON.stringify({ counts: { direct: 2 }, last: { path: "relay", at: "x", reason: "\u{1F600}".repeat(50) } }));
await pair("status --json: a reason of 50 emoji is cut to 40 (80 UTF-16 units)", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && [...JSON.parse(r.stdout).paths.last.reason].length === 40,
});
writeStats(JSON.stringify({ counts: { direct: 2 }, last: { path: "relay", at: "x", reason: "a".repeat(79) + "\u{1F600}" } }));
{
  // One-sided (docs/deviations.md): JS keeps the lone high surrogate and `JSON.stringify` escapes it as `\\ud83d`;
  // a Rust string cannot hold one, so ppm-rs prints U+FFFD in its place. Everything else is identical.
  const raw = { ts: await runCli("ts", ["console-host", "status", "--json"]), rs: await runCli("rs", ["console-host", "status", "--json"]) };
  const ts = { ...raw.ts, stdout: norm("ts", raw.ts.stdout) }, rs = { ...raw.rs, stdout: norm("rs", raw.rs.stdout) };
  const head = '"' + "a".repeat(79);
  check("status --json: a reason cut inside a surrogate pair (known one-sided difference)",
    ts.exitCode === 0 && rs.exitCode === 0 &&
      ts.stdout.includes(head + "\\ud83d\"") && rs.stdout.includes(head + "\uFFFD\"") &&
      ts.stdout.replace("\\ud83d", "\uFFFD") === rs.stdout,
    { ts: ts.stdout, rs: rs.stdout });
}
writeStats(Buffer.concat([Buffer.from('{"note":"'), Buffer.from([0xff, 0xfe]), Buffer.from('","counts":{"direct":7},"fallbacks":3}')]));
await pair("status --json: bytes that are not UTF-8 in an unrelated string keep the counts", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).paths.counts.direct === 7,
});
writeStats(Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(counts({ direct: 5 }))]));
await pair("status --json: a file that starts with a byte order mark", ["console-host", "status", "--json"], { expect: ok });
writeStats(Buffer.concat([Buffer.from('{"counts":{"direct":4},"last":{"path":"relay","at":"'), Buffer.from([0xc3]), Buffer.from('"}}')]));
await pair("status --json: a truncated UTF-8 sequence inside a kept string", ["console-host", "status", "--json"], { expect: ok });
writeStats('{"counts":{"direct":3},"counts":{"relay":4}}');
await pair("status --json: a repeated key, the last one wins", ["console-host", "status", "--json"], { expect: ok });
writeStats('{"counts":{"direct":9007199254740991,"relay":9007199254740992,"legacy":9007199254740993,"blocked":18446744073709551616}}');
await pair("status --json: the largest safe integer is kept, the next ones are not", ["console-host", "status", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).paths.counts.direct === 9007199254740991 && JSON.parse(r.stdout).paths.counts.relay === 0,
});
writeStats(null);
writeStats(stats);

// Inside an AI chat (`PPM_AI_CHAT=1`) a read still works and the emergency off is refused only by the server's rules.
const chat = { PPM_AI_CHAT: "1" };
await pair("status: no PPM, in an AI chat", ["console-host", "status"], { env: chat, expect: ok });
await pair("off: no PPM, in an AI chat", ["console-host", "off"], { env: chat, expect: fails });

// ---- 2. help and usage errors -----------------------------------------------------------------------------------------

{
  const names = (page) => {
    const lines = page.split("\n");
    return lines.slice(lines.indexOf("Commands:") + 1).filter((l) => /^  \S/.test(l)).map((l) => l.trim().split(/\s+/)[0]).filter((n) => n !== "help");
  };
  const group = await pair("console-host --help", ["console-host", "--help"], { expect: ok });
  await pair("console-host -h", ["console-host", "-h"], { expect: ok });
  await pair("console-host help", ["console-host", "help"], { expect: ok });
  await pair("console-host (no subcommand)", ["console-host"], {});
  const subs = names(group.ts.stdout);
  check("the TS console-host help lists status and off", subs.join() === "status,off", group.ts.stdout);
  for (const sub of subs) {
    await pair("console-host " + sub + " --help", ["console-host", sub, "--help"], { expect: ok });
    await pair("console-host help " + sub, ["console-host", "help", sub], { expect: ok });
  }
  await pair("console-host: an unknown subcommand", ["console-host", "nope"], { expect: fails });
  await pair("console-host: a near miss gets a suggestion", ["console-host", "statu"], { expect: fails });
  await pair("console-host status: an unknown option", ["console-host", "status", "--nope"], { expect: fails });
  await pair("console-host off: a stray argument", ["console-host", "off", "now"], { expect: fails });
}

// ---- 3. with a PPM running ---------------------------------------------------------------------------------------------

function startLiveServer(side, port) {
  const args = ["__serve__", String(port), "127.0.0.1"];
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, { env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }), stdin: "ignore", stdout: "ignore", stderr: "pipe" });
}
async function waitFor(fn, timeoutMs = 15_000, stepMs = 100) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await fn()) return true;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return false;
}
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => (await fetch("http://127.0.0.1:" + PORTS[side] + "/api/health")).status < 500);
    check(side + ": live server started on " + PORTS[side], ready);
  }
  const through = (r) => r.stderr.includes("127.0.0.1:<P>") && !r.stderr.includes("asked the service directly");
  await pair("live status", ["console-host", "status"], {
    expect: (r) => ok(r) && through(r) && r.stdout.includes("Service:        not available on this platform"),
  });
  await pair("live status --json", ["console-host", "status", "--json"], { expect: (r) => ok(r) && through(r) && JSON.parse(r.stdout).paths.counts.blocked === 7 });
  await pair("live off", ["console-host", "off"], {
    expect: (r) => fails(r) && through(r) && r.stderr.includes("Could not switch the service off: the service is not running"),
  });
  await pair("live status, in an AI chat", ["console-host", "status"], { env: chat, expect: (r) => ok(r) && through(r) });
  await pair("live off, in an AI chat (a write the CLI refuses)", ["console-host", "off"], { env: chat, expect: fails });
} finally {
  for (const side of SIDES) {
    try { servers[side]?.kill("SIGTERM"); } catch {}
  }
  for (const side of SIDES) {
    try { await servers[side]?.exited; } catch {}
  }
}

// ---- 4. an endpoint no PPM answers for -----------------------------------------------------------------------------------
// A file naming a live process and a port whose listener is not a PPM: the CLI cannot prove who answers, so it
// refuses to send anything, and says so (`ServerRefusedError`), instead of writing or asking the pipe itself.
{
  const standIn = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response("not a PPM", { status: 404 }) });
  const files = SIDES.map((side) => join(HOMES[side], "server-endpoint." + DB_FILES[side] + "." + process.pid + ".json"));
  try {
    SIDES.forEach((side, i) => {
      writeFileSync(
        files[i],
        JSON.stringify({
          pid: process.pid,
          baseUrl: "http://127.0.0.1:" + standIn.port,
          instanceId: "stand-in",
          dbFile: DB_FILES[side],
          version: "0.0.0",
          startedAt: new Date().toISOString(),
        }),
        { mode: 0o600 },
      );
    });
    await pair("off: an endpoint that cannot be proven", ["console-host", "off"], {
      expect: (r) => fails(r) && r.stderr.includes("Could not switch the service off:") && !r.stderr.includes("asked the service directly"),
    });
    // Known difference (docs/deviations.md): the reference lets this error escape the action, so the runtime prints its
    // uncaught-error report (source excerpt, `error: <message>`, stack, runtime banner); Rust prints `Error: <message>`.
    // Message and exit code are the same.
    const ts = await runCli("ts", ["console-host", "status"]);
    const rs = await runCli("rs", ["console-host", "status"]);
    const message = (side, text) => {
      const m = norm(side, text).replace(/\x1b\[\d+m/g, "").match(/^(?:error|Error): (.*)$/m);
      return m ? m[1] : null;
    };
    const tsMessage = message("ts", ts.stderr);
    check("status: an endpoint that cannot be proven — same message and exit code, TS adds the runtime's report (deviation)",
      ts.exitCode === 1 && rs.exitCode === 1 && tsMessage !== null && tsMessage.includes("did not prove it holds") &&
        tsMessage === message("rs", rs.stderr) && norm("ts", ts.stdout) === norm("rs", rs.stdout) && norm("rs", rs.stderr).split("\n").filter(Boolean).length === 1,
      { ts, rs });
  } finally {
    for (const f of files) rmSync(f, { force: true });
    standIn.stop(true);
  }
}

console.log("p15-cli-console-host: " + passed + " passed, " + failed + " failed");
process.exit(failed ? 1 : 0);
