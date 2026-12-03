// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 2:
//   notify (get, set, delay, ntfy set|remove|test, telegram chats|remove|connect, push test)
//   telegram-bot (get, set, remove, test)
//   ppmbot (get, set, token, chats, revoke, connect)
//   mcp (list, add, edit, remove, import)
//   accounts (list, add, pick, verify, rename, enable, disable, remove, settings)
// Every case runs the same command through both binaries and compares exit code, stdout and
// stderr (minus the per-binary "→ …" / "[config]" notices). Phase 1 has no server (the commands
// write the database directly), phase 2 runs against a live server of each side, phase 3 types a
// secret at a pseudo-terminal.
import { writeFileSync, mkdirSync } from "node:fs";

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
// What each binary prints besides the command's own answer differs by name only: the notice about
// how it reached the database ("→ …") and the log lines of the server code a command runs
// in-process ("[config] …", "[mcp] Added server …"), which the TS prints to stderr.
const quiet = (s) =>
  strip(s)
    .split("\n")
    .filter((l) => !l.startsWith("→ ") && !/^\[[a-z][a-z0-9-]*\] /.test(l))
    .join("\n");
// Rows carry their own timestamps; the two sides run a moment apart.
const stamps = (s) => s.replace(/\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d(\.\d+)?Z?/g, "<time>");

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
  return { exitCode, stdout: stamps(strip(stdout)), stderr: quiet(stderr) };
}

/** Runs `args` through both binaries and expects the same exit code, stdout and stderr. */
async function same(args, extraEnv = {}, label = "") {
  const ts = await runCli("ts", args, extraEnv);
  const rs = await runCli("rs", args, extraEnv);
  const ok = ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr;
  check(`ppm ${args.join(" ")}${label ? ` (${label})` : ""}`, ok, { ts, rs });
  return { ts, rs };
}

const AI = { PPM_AI_CHAT: "1" };

/**
 * The TS reference cannot run these without a server: its four (or two) concurrent first requests
 * race its own module initialisation and end in "Cannot access 'notificationRoutes' before
 * initialization" (and 'settingsRoutes' for ppmbot get). The Rust answers; phase 2 compares the
 * same commands against a live server, where the TS works.
 */
async function rustOnly(args, includes, label = "") {
  const rs = await runCli("rs", args);
  const ok = rs.exitCode === 0 && includes.every((t) => rs.stdout.includes(t));
  check(`rust-only: ppm ${args.join(" ")}${label ? ` (${label})` : ""}`, ok, rs);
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
  return Bun.spawn(command(side, args), {
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// =========================================================================
// Files the import cases read
// =========================================================================
const FIX = "/scratch/fixtures/mcp";
mkdirSync(FIX, { recursive: true });
const fixture = (name, text) => {
  const path = `${FIX}/${name}`;
  writeFileSync(path, text);
  return path;
};
const withSecrets = fixture(
  "servers.json",
  JSON.stringify({
    mcpServers: {
      alpha: { command: "node", args: ["a.js", "--flag"], env: { TOKEN: "s3cr3t", MODE: "x" } },
      beta: { type: "sse", url: "https://beta.example/mcp", headers: { Authorization: "Bearer zzz" } },
      gamma: { command: "bare" },
    },
  }),
);
const bareMap = fixture("bare.json", JSON.stringify({ delta: { command: "d" }, "10": { command: "ten" }, "2": { command: "two" } }));
const arrayForm = fixture("array.json", JSON.stringify([{ command: "first" }, { type: "http", url: "https://second" }]));
const empties = {
  emptyObject: fixture("empty-object.json", "{}"),
  emptyArray: fixture("empty-array.json", "[]"),
  emptyServers: fixture("empty-servers.json", '{"mcpServers":{}}'),
  scalar: fixture("scalar.json", '"x"'),
  nul: fixture("null.json", "null"),
  number: fixture("number.json", "7"),
  blank: fixture("blank.json", ""),
  bom: fixture("bom.json", "﻿{}"),
  trailing: fixture("trailing.json", '{"a":{"command":"c"}} x'),
  unterminated: fixture("unterminated.json", '{"mcpServers":{"a":'),
  single: fixture("single.json", "{'a':1}"),
  comma: fixture("comma.json", '{"a":{"command":"c"},}'),
  ident: fixture("ident.json", "abc"),
  badEscape: fixture("bad-escape.json", '{"a":"\\x"}'),
  duplicate: fixture("duplicate.json", '{"mcpServers":{"dup":{"command":"one"},"dup":{"command":"two"}}}'),
  nonServer: fixture("non-server.json", '{"mcpServers":{"odd":5}}'),
  invalidUtf8: (() => {
    const path = `${FIX}/invalid-utf8.json`;
    writeFileSync(path, Buffer.from([0x7b, 0x22, 0x61, 0x22, 0x3a, 0xff, 0x7d]));
    return path;
  })(),
};

// =========================================================================
// Phase 1 — no server: the commands write the database directly
// =========================================================================
console.log("# phase 1: direct");

// ---- notify ----
await rustOnly(["notify", "get"], ["done              on   Chat finished", "delay             60s", "telegram          on   no bot (ppm telegram-bot set)", "ntfy              on   not set up"]);
await rustOnly(["notify", "get", "--json"], ["\"delay_seconds\": 60", "\"pushDevices\": 0"]);
await same(["notify", "set", "done", "off"]);
await same(["notify", "set", "telegram", "off"]);
await same(["notify", "set", "ntfy", "on"]);
await rustOnly(["notify", "get"], ["done              off  Chat finished", "telegram          off", "ntfy              on "], "after switches");
await same(["notify", "set", "bogus", "on"]);
await same(["notify", "set", "done", "maybe"]);
await same(["notify", "set", "done", "ON"]);
await same(["notify", "set", "done", "on"]);
for (const event of ["approval_request", "question", "collab_approval", "schedule", "schedule_created", "jira", "design_review", "spec_review", "extension", "memory"]) {
  await same(["notify", "set", event, "off"]);
}
await rustOnly(["notify", "get"], ["memory            off  Low memory", "done              on   Chat finished"], "all events off");
for (const seconds of ["30", "0", "3600", "3601", "x", "-1", "1.5", "", "00007", "99999999999999999999999", "١٢", "1e3", " 5"]) {
  await same(["notify", "delay", seconds]);
}
await rustOnly(["notify", "get", "--json"], ["\"delay_seconds\": 7"], "after delays");
await same(["notify", "ntfy", "set"]);
await same(["notify", "ntfy", "set", "--server", "", "--topic", "x"]);
await same(["notify", "ntfy", "set", "--server", "https://ntfy.example"]);
await same(["notify", "ntfy", "set", "--topic", "t"]);
await same(["notify", "ntfy", "set", "--server", "https://ntfy.example", "--topic", "t", "--token-prompt"], {}, "no terminal");
await same(["notify", "ntfy", "remove"]);
await same(["notify", "ntfy", "test"]);
await same(["notify", "telegram", "chats"]);
await same(["notify", "telegram", "chats", "--json"]);
await same(["notify", "telegram", "remove", "123"]);
await same(["notify", "telegram", "remove", "a/b c"]);
await same(["notify", "telegram", "connect", "--cancel"], {}, "needs the running PPM");
await same(["notify", "telegram", "connect"], {}, "needs the running PPM");
await same(["notify", "push", "test"]);
await same(["notify", "push", "test", "--device", "nope"]);
await same(["notify", "push", "test", "--device", ""]);
// From an AI chat.
await same(["notify", "set", "done", "off"], AI);
await same(["notify", "set", "done", "on"], AI);
await same(["notify", "set", "bogus", "off"], AI);
await same(["notify", "ntfy", "set", "--server", "https://x.example", "--topic", "t"], AI);
await same(["notify", "ntfy", "remove"], AI);
await same(["notify", "ntfy", "test"], AI);
await same(["notify", "telegram", "remove", "1"], AI);
await same(["notify", "telegram", "connect"], AI);
await same(["notify", "telegram", "connect", "--cancel"], AI);

// ---- telegram-bot ----
await same(["telegram-bot", "get"]);
await same(["telegram-bot", "get", "--json"]);
await same(["telegram-bot", "set", "--token-prompt"], {}, "no terminal");
await same(["telegram-bot", "set", "--token-prompt"], AI);
await same(["telegram-bot", "remove"]);
await same(["telegram-bot", "remove"], AI);
await same(["telegram-bot", "test"]);

// ---- ppmbot ----
await rustOnly(["ppmbot", "get"], ["Enabled:         no", "Debounce:        2000 ms", "Chats:           0"]);
await rustOnly(["ppmbot", "get", "--json"], ["\"debounce_ms\": 2000", "\"connect\""]);
for (const set of [
  ["enabled", "true"], ["enabled", "false"], ["enabled", "maybe"], ["enabled", "TRUE"], ["show-tool-calls", "true"], ["show-tool-calls", "x"],
  ["debounce", "100"], ["debounce", "0"], ["debounce", "30000"], ["debounce", "30001"], ["debounce", "-5"], ["debounce", "1.5"], ["debounce", ""],
  ["bogus", "1"], ["constructor", "x"], ["toString", "true"], ["__proto__", "x"], ["hasOwnProperty", "x"], ["valueOf", "1"], ["Enabled", "true"],
]) {
  await same(["ppmbot", "set", ...set], {}, "needs the running PPM");
}
await same(["ppmbot", "set", "enabled", "true"], AI);
await same(["ppmbot", "set", "debounce", "9"], AI);
await same(["ppmbot", "set", "bogus", "1"], AI);
await same(["ppmbot", "token"]);
await same(["ppmbot", "token", "--token-prompt", "--remove"]);
await same(["ppmbot", "token", "--remove"], {}, "needs the running PPM");
await same(["ppmbot", "token", "--token-prompt"], {}, "no terminal");
await same(["ppmbot", "token", "--token-prompt"], AI);
await same(["ppmbot", "chats"]);
await same(["ppmbot", "chats", "--json"]);
for (const id of ["abc", "123", "-100123", "", "-", "--1", "123456789012345678901", "12345678901234567890", "1 2", "+5", "١٢٣"]) {
  await same(["ppmbot", "revoke", id]);
}
await same(["ppmbot", "revoke", "123"], AI);
await same(["ppmbot", "connect", "--cancel"]);
await same(["ppmbot", "connect"]);
await same(["ppmbot", "connect"], AI);
await same(["ppmbot", "connect", "--cancel"], AI);

// ---- mcp ----
await same(["mcp", "list"]);
await same(["mcp", "list", "--json"]);
await same(["mcp", "add", "a", "--command", "echo", "--arg", "hi", "--arg", "there"]);
await same(["mcp", "add", "a", "--command", "other"], {}, "duplicate name");
await same(["mcp", "add", "b", "--url", "https://b.example/mcp"]);
await same(["mcp", "add", "bs", "--url", "https://bs.example/mcp", "--type", "sse"]);
await same(["mcp", "add", "c"]);
await same(["mcp", "add", "d", "--command", "x", "--url", "y"]);
await same(["mcp", "add", "e", "--url", "x", "--type", "ws"]);
await same(["mcp", "add", "e2", "--command", "x", "--type", "http"]);
await same(["mcp", "add", "f", "--url", "x", "--env", "K"], {}, "the value is asked for first");
await same(["mcp", "add", "g", "--command", "x", "--env", "1bad"]);
await same(["mcp", "add", "g", "--command", "x", "--env", "OK"], {}, "no terminal");
await same(["mcp", "add", "g", "--command", "x", "--env", "OK", "--env", "bad name"], {}, "no terminal");
await same(["mcp", "add", "h", "--url", "x", "--header", "bad name"]);
await same(["mcp", "add", "h", "--url", "x", "--header", "X-Key"], {}, "no terminal");
await same(["mcp", "add", "i", "--command", "x", "--header", "X-Key"], {}, "no terminal");
await same(["mcp", "add", "j", "--command", "", "--url", ""]);
await same(["mcp", "add", "k", "--command", "x", "--arg", ""]);
await same(["mcp", "add", "l", "--command", "x", "--env", "__proto__"], {}, "no terminal");
await same(["mcp", "add", "m", "--command", "x", "--type", ""], {}, "an empty type is no type");
await same(["mcp", "add", "n o/p", "--command", "x"]);
await same(["mcp", "list"], {}, "after adds");
await same(["mcp", "list", "--json"], {}, "after adds");
await same(["mcp", "add", "h", "--command", "x"], AI);
await same(["mcp", "add", "h", "--url", "x"], AI);
await same(["mcp", "add", "h", "--type", "http"], AI);
await same(["mcp", "add", "h", "--arg", "x"], AI);
await same(["mcp", "add", "h", "--env", "K"], AI);
await same(["mcp", "add", "h"], AI);
await same(["mcp", "edit", "a", "--arg", "one", "--arg", "two"]);
await same(["mcp", "edit", "a", "--command", "echo2"], {}, "keeps the args");
await same(["mcp", "edit", "a", "--url", "https://moved.example"], {}, "local to remote");
await same(["mcp", "edit", "a", "--command", "back"], {}, "remote to local");
await same(["mcp", "edit", "a"], {}, "nothing to change");
await same(["mcp", "edit", "zzz", "--arg", "x"]);
await same(["mcp", "edit", "b", "--arg", "x"]);
await same(["mcp", "edit", "a", "--type", "sse"]);
await same(["mcp", "edit", "b", "--type", "sse"]);
await same(["mcp", "edit", "b", "--type", "nope"]);
await same(["mcp", "edit", "a", "--unset-header", "X"]);
await same(["mcp", "edit", "b", "--unset-env", "X"]);
await same(["mcp", "edit", "a", "--unset-env", "X"]);
await same(["mcp", "edit", "b", "--unset-header", "X"]);
await same(["mcp", "edit", "a", "--env", "K"], {}, "no terminal");
await same(["mcp", "edit", "a", "--env", "K"], AI);
await same(["mcp", "edit", "a", "--arg", "x"], AI);
await same(["mcp", "edit", "a", "--unset-env", "X"], AI);
await same(["mcp", "list"], {}, "after edits");
await same(["mcp", "remove", "zzz"]);
await same(["mcp", "remove", "bs"]);
await same(["mcp", "remove", "b"], AI);
await same(["mcp", "list"], {}, "after removes");

// import from a file
await same(["mcp", "import", withSecrets]);
await same(["mcp", "list"], {}, "names only, never the values");
await same(["mcp", "list", "--json"], {}, "values redacted");
await same(["mcp", "import", withSecrets], {}, "everything already there");
await same(["mcp", "edit", "alpha", "--unset-env", "TOKEN"]);
await same(["mcp", "edit", "beta", "--unset-header", "Authorization", "--unset-header", "Nope"]);
await same(["mcp", "edit", "beta", "--type", "http"]);
await same(["mcp", "edit", "gamma", "--arg", "1", "--arg", "2"]);
await same(["mcp", "list", "--json"], {}, "after unsets");
await same(["mcp", "import", bareMap]);
await same(["mcp", "list"], {}, "integer-like names sort first");
await same(["mcp", "import", arrayForm]);
await same(["mcp", "list"], {}, "array form");
await same(["mcp", "import", empties.duplicate]);
await same(["mcp", "import", empties.nonServer]);
for (const [name, path] of Object.entries(empties)) {
  if (name !== "duplicate" && name !== "nonServer") await same(["mcp", "import", path], {}, name);
}
{
  // JS keeps "x\ud800" and "x\ud801" as two names; a Rust string cannot, and U+FFFD would merge
  // them before the first request. Rust refuses the file instead (a deliberate difference).
  const surrogates = fixture(
    "surrogates.json",
    '{"mcpServers":{"x\\ud800":{"command":"a"},"x\\ud801":{"command":"b"},"ok":{"command":"c"}}}',
  );
  const before = await runCli("rs", ["mcp", "list", "--json"]);
  const refused = await runCli("rs", ["mcp", "import", surrogates]);
  const after = await runCli("rs", ["mcp", "list", "--json"]);
  check(
    "rust-only: mcp import refuses a lone surrogate and imports nothing",
    refused.exitCode === 1 &&
      refused.stderr.includes("holds a lone UTF-16 surrogate (\\ud800)") &&
      before.stdout === after.stdout,
    { refused, before: before.stdout, after: after.stdout },
  );
}
await same(["mcp", "import", "/scratch/fixtures/mcp/missing.json"]);
await same(["mcp", "import", "/scratch/fixtures/mcp"], {}, "a directory");
await same(["mcp", "import", "/scratch/fixtures/mcp/servers.json/child"], {}, "a file as a directory");
await same(["mcp", "import", "relative-missing.json"]);
await same(["mcp", "import", "/scratch/fixtures/mcp/servers.json"], AI);
await same(["mcp", "import"], AI);
await same(["mcp", "import", ""], {}, "an empty operand is no file");
await same(["mcp", "import"], {}, "from ~/.claude.json");

// ---- accounts ----
await same(["accounts", "list"]);
await same(["accounts", "list", "--json"]);
await same(["accounts", "list", "--provider", "claude"]);
await same(["accounts", "list", "--provider", "codex", "--json"]);
await same(["accounts", "list", "--provider", "bogus"]);
await same(["accounts", "list", "--provider", ""]);
await same(["accounts", "add"]);
await same(["accounts", "pick"]);
await same(["accounts", "pick", "--provider", "codex"]);
await same(["accounts", "pick", "--provider", "bogus"]);
await same(["accounts", "verify", "nope"]);
await same(["accounts", "verify", "abc"]);
await same(["accounts", "rename", "nope", "Label"]);
await same(["accounts", "enable", "nope"]);
await same(["accounts", "disable", "nope"]);
await same(["accounts", "remove", "nope"]);
await same(["accounts", "remove", "nope", "--yes"]);
await same(["accounts", "settings"]);
await same(["accounts", "settings", "--provider", "codex"]);
await same(["accounts", "settings", "--provider", "bogus"]);
await same(["accounts", "settings", "--strategy", "bogus"]);
await same(["accounts", "settings", "--provider", "codex", "--strategy", "bogus"]);
await same(["accounts", "settings", "--max-retry", "x"]);
await same(["accounts", "settings", "--max-retry", ""]);
await same(["accounts", "settings", "--max-retry", "-1"]);
await same(["accounts", "settings", "--cooldown", "maybe"]);
await same(["accounts", "settings", "--cooldown", ""]);
await same(["accounts", "settings", "--strategy", "fill-first", "--max-retry", "3", "--cooldown", "off"]);
await same(["accounts", "settings"], {}, "after the change");
await same(["accounts", "settings", "--max-retry", "99999999999999999999"]);
await same(["accounts", "settings", "--provider", "codex", "--max-retry", "1"]);
await same(["accounts", "settings", "--provider", "codex", "--cooldown", "on"]);
await same(["accounts", "settings", "--provider", "codex", "--max-retry", "", "--cooldown", ""], {}, "empty options are ignored");
await same(["accounts", "settings", "--provider", "codex", "--strategy", "lowest-usage"]);
await same(["accounts", "settings", "--provider", "codex"], {}, "after the change");
await same(["accounts", "settings", "--strategy", ""]);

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
    }, 15_000);
    check(`${side}: live server started on port ${port}`, Boolean(ready));
    if (!ready) continue;
    const live = {};
    const keep = async (name, args, env = {}) => {
      live[name] = await runCli(side, args, env);
    };
    await keep("notifyGet", ["notify", "get"]);
    await keep("notifyJson", ["notify", "get", "--json"]);
    await keep("notifySet", ["notify", "set", "done", "off"]);
    await keep("notifyDelay", ["notify", "delay", "15"]);
    await keep("notifyAfter", ["notify", "get"]);
    await keep("ntfyRemove", ["notify", "ntfy", "remove"]);
    await keep("chats", ["notify", "telegram", "chats"]);
    await keep("connect", ["notify", "telegram", "connect"]);
    await keep("connectCancel", ["notify", "telegram", "connect", "--cancel"]);
    await keep("pushTest", ["notify", "push", "test"]);
    await keep("botGet", ["telegram-bot", "get"]);
    await keep("botRemove", ["telegram-bot", "remove"]);
    await keep("ppmGet", ["ppmbot", "get"]);
    await keep("ppmJson", ["ppmbot", "get", "--json"]);
    await keep("ppmDebounce", ["ppmbot", "set", "debounce", "250"]);
    await keep("ppmTools", ["ppmbot", "set", "show-tool-calls", "true"]);
    await keep("ppmAfter", ["ppmbot", "get"]);
    await keep("ppmChats", ["ppmbot", "chats"]);
    await keep("ppmRevoke", ["ppmbot", "revoke", "999"]);
    await keep("ppmCancel", ["ppmbot", "connect", "--cancel"]);
    await keep("mcpList", ["mcp", "list"]);
    await keep("mcpAdd", ["mcp", "add", "live", "--command", "node", "--arg", "s.js"]);
    await keep("mcpEdit", ["mcp", "edit", "live", "--arg", "t.js"]);
    await keep("mcpJson", ["mcp", "list", "--json"]);
    await keep("mcpRemove", ["mcp", "remove", "live"]);
    await keep("mcpImport", ["mcp", "import", withSecrets]);
    await keep("mcpListSecrets", ["mcp", "list", "--json"]);
    await keep("accList", ["accounts", "list", "--json"]);
    await keep("accSettings", ["accounts", "settings", "--strategy", "round-robin", "--cooldown", "on"]);
    await keep("accCodex", ["accounts", "settings", "--provider", "codex"]);
    await keep("accPick", ["accounts", "pick"]);
    results[side] = live;
  } finally {
    proc.kill();
    await proc.exited.catch(() => {});
  }
}
for (const name of Object.keys(results.ts)) {
  const ts = results.ts[name];
  const rs = results.rs[name];
  check(
    `live ${name}: ts == rs`,
    rs !== undefined && ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr,
    { ts, rs },
  );
}

// =========================================================================
// Phase 3 — a secret typed at a pseudo-terminal (python3 pty-run.py)
// =========================================================================
console.log("# phase 3: typing a secret");
const DB_FILES = { ts: `${HOMES.ts}/ppm.db`, rs: `${HOMES.rs}/ppm-rs.db` };

async function runPty(side, args, steps, env = {}) {
  const cfg = { argv: command(side, args), env: baseEnv(env), steps, timeout: 40 };
  const proc = Bun.spawn(["python3", "/contracts/pty-run.py", JSON.stringify(cfg)], {
    env: { PATH: process.env.PATH || "/tools:/usr/bin" },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  let parsed;
  try {
    parsed = JSON.parse(stdout);
  } catch {
    return { exit: null, output: `pty-run failed: ${stderr || stdout}`, timedOut: true };
  }
  const lines = strip(parsed.output).replace(/\r\n/g, "\n").split("\n");
  const shown = lines.filter((l) => !l.startsWith("→ ") && !/^\[[a-z][a-z0-9-]*\] /.test(l)).join("\n");
  return { exit: parsed.exit, output: stamps(shown), timedOut: parsed.timedOut };
}

/** The stored config of an MCP server, read straight from the side's database. */
async function storedConfig(side, name) {
  const { Database } = await import("bun:sqlite");
  const db = new Database(DB_FILES[side], { readonly: true });
  try {
    const row = db.query("SELECT config FROM mcp_servers WHERE name = ?").get(name);
    return row ? JSON.parse(row.config) : null;
  } finally {
    db.close();
  }
}

const SECRET = "s3cr3t-value";
const ask = (kind, name, server) => `${kind} ${name} for ${server}: `;
const typed = [
  // [name, extra args, steps, the env value that must end up stored (null: nothing is stored)]
  ["p1", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p1")], ["send", `${SECRET}\r`]], { TOKEN: SECRET }],
  ["p2", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p2")], ["send", "abx\x7fc\r"]], { TOKEN: "abc" }],
  ["p3", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p3")], ["send", "partial\x03"]], null],
  ["p4", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p4")], ["send", "partial\x04"]], null],
  ["p5", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p5")], ["send", "   padded   \r"]], { TOKEN: "padded" }],
  ["p6", ["--env", "A", "--env", "B"], [["expect", ask("env", "A", "p6")], ["send", "one\r"], ["expect", ask("env", "B", "p6")], ["send", "two\r"]], { A: "one", B: "two" }],
  ["p8", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p8")], ["send", "é€😀\r"]], { TOKEN: "é€😀" }],
  ["p9", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p9")], ["send", "\x1b[Ax\r"]], { TOKEN: "[Ax" }],
  ["p10", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p10")], ["send", "abc\r\nrest"]], { TOKEN: "abc" }],
  ["p11", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p11")], ["send", "\x7f\x7f\x7fq\r"]], { TOKEN: "q" }],
  ["p12", ["--env", "TOKEN"], [["expect", ask("env", "TOKEN", "p12")], ["send", "\r"]], { TOKEN: "" }],
  ["p13", ["--env", "DUP", "--env", "DUP"], [["expect", ask("env", "DUP", "p13")], ["send", "first\r"], ["expect", ask("env", "DUP", "p13")], ["send", "second\r"]], { DUP: "second" }],
];
for (const side of SIDES) {
  const port = PORTS[side];
  const proc = startLiveServer(side, port);
  try {
    const ready = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`).catch(() => null);
      return r && r.ok;
    }, 15_000);
    check(`${side}: live server for the pty cases`, Boolean(ready));
    if (!ready) continue;
    const seen = {};
    for (const [name, extra, steps, env] of typed) {
      const run = await runPty(side, ["mcp", "add", name, "--command", "c", ...extra], steps);
      const stored = await storedConfig(side, name);
      seen[name] = { run, stored };
      const wantStored = env === null ? null : { command: "c", env };
      check(
        `${side}: typing ${JSON.stringify(steps.filter((s) => s[0] === "send").map((s) => s[1]))} for ${name}`,
        !run.timedOut &&
          JSON.stringify(stored) === JSON.stringify(wantStored) &&
          (env === null ? run.exit === 1 && run.output.includes("Cancelled; nothing was changed.") : run.exit === 0) &&
          !run.output.includes(SECRET) &&
          !run.output.includes("abc") &&
          !run.output.includes("padded"),
        { run, stored, wantStored },
      );
    }
    // A header, a refused prompt from an AI chat, an empty bot token, a cancelled one, an edit.
    seen.header = {
      run: await runPty(side, ["mcp", "add", "ph", "--url", "https://h.example", "--header", "X-Key"], [["expect", ask("header", "X-Key", "ph")], ["send", "hv\r"]]),
      stored: null,
    };
    seen.header.stored = await storedConfig(side, "ph");
    check(`${side}: a typed header value is stored`, JSON.stringify(seen.header.stored) === JSON.stringify({ type: "http", url: "https://h.example", headers: { "X-Key": "hv" } }), seen.header);
    seen.ai = { run: await runPty(side, ["mcp", "add", "pa", "--command", "c", "--env", "T"], [], AI) };
    check(`${side}: no secret is asked for from an AI chat, even at a terminal`, seen.ai.run.exit === 1 && seen.ai.run.output.includes("refused here from an AI chat") && (await storedConfig(side, "pa")) === null, seen.ai);
    seen.bot = await runPty(side, ["telegram-bot", "set", "--token-prompt"], [["expect", "Bot token from @BotFather: "], ["send", "\r"]]);
    check(`${side}: an empty bot token changes nothing`, seen.bot.exit === 1 && seen.bot.output.includes("No token typed; nothing was changed. Remove the bot with `ppm telegram-bot remove`."), seen.bot);
    seen.botCancel = await runPty(side, ["telegram-bot", "set", "--token-prompt"], [["expect", "Bot token from @BotFather: "], ["send", "123:abc\x03"]]);
    check(`${side}: a cancelled bot token changes nothing`, seen.botCancel.exit === 1 && seen.botCancel.output.includes("Cancelled; nothing was changed."), seen.botCancel);
    seen.ppm = await runPty(side, ["ppmbot", "token", "--token-prompt"], [["expect", "Bot token from @BotFather: "], ["send", "\r"]]);
    check(`${side}: an empty Assistant bot token changes nothing`, seen.ppm.exit === 1 && seen.ppm.output.includes("No token typed; nothing was changed."), seen.ppm);
    seen.edit = await runPty(side, ["mcp", "edit", "p1", "--env", "ADDED"], [["expect", ask("env", "ADDED", "p1")], ["send", "added-value\r"]]);
    seen.editStored = await storedConfig(side, "p1");
    check(
      `${side}: an edit adds a typed value and keeps the others`,
      seen.edit.exit === 0 && JSON.stringify(seen.editStored) === JSON.stringify({ command: "c", env: { TOKEN: SECRET, ADDED: "added-value" } }),
      seen.edit,
    );
    results[side].pty = seen;
  } finally {
    proc.kill();
    await proc.exited.catch(() => {});
  }
}
// What was shown at the terminal is the same bytes on both sides (the stored values were checked above).
for (const name of Object.keys(results.ts.pty ?? {})) {
  const a = results.ts.pty[name];
  const b = results.rs.pty?.[name];
  const view = (x) => JSON.stringify(x?.run ?? x);
  check(`pty ${name}: ts == rs`, b !== undefined && view(a) === view(b), { ts: a, rs: b });
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
