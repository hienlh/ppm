// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 5:
//   teams (list, delete) and group-chat (list, show, create, set, members add|edit|remove, message,
//   stop, resume, delete).
// Every case runs the same command through both binaries and compares exit code, stdout and stderr
// (minus the per-binary "→ …" / "[config]" notices, the database's file name and the side's own
// home directory). Random ids, timestamps and dates are renamed by order of appearance. Phase 1 has
// no server (the routes run inside the CLI), phase 2 runs both CLIs against a live server of their
// own side. `message` and `resume` start real AI turns, so only their refusals are run.

import { mkdirSync, writeFileSync, rmSync } from "node:fs";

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
const PROJECT_DIR = "/scratch/proj";
const ORPHAN_DIR = "/scratch/orphans";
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
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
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

// Random ids, creation times and dates are renamed in order of appearance, per side, so the same
// scenario reads the same on both sides.
function renamer() {
  const seen = new Map();
  const name = (m) => {
    if (!seen.has(m)) seen.set(m, `<id${seen.size + 1}>`);
    return seen.get(m);
  };
  return (s) =>
    s
      .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, name)
      .replace(/\b1[0-9]{12}\b/g, "13000000000000")
      .replace(/\b1[0-9]{9}\b/g, "1000000000")
      .replace(/\d{4}-\d\d-\d\d \d\d:\d\d/g, "<when>");
}

// Rows that tie on their second are ordered by a random uuid (`ORDER BY created_at DESC, id`,
// `joined_at, id`, the same SQL on both sides), so two runs of one side differ too. Compare the rows
// as a set: sort each table body and each array of objects by its text with the uuids masked.
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const masked = (x) => (typeof x === "string" ? x : JSON.stringify(x)).replace(UUID, "ID");
function sortRows(v) {
  if (Array.isArray(v)) {
    const rows = v.map(sortRows);
    return rows.every((r) => r && typeof r === "object")
      ? rows.sort((a, b) => (masked(a) < masked(b) ? -1 : masked(a) > masked(b) ? 1 : 0))
      : rows;
  }
  return v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, sortRows(x)])) : v;
}
function orderFree(text) {
  try {
    return JSON.stringify(sortRows(JSON.parse(text)), null, 2) + (text.endsWith("\n") ? "\n" : "");
  } catch {
    const lines = text.split("\n");
    for (let i = 0; i < lines.length; ) {
      if (!(lines[i].startsWith("| ") && UUID.test(lines[i]))) { i++; continue; }
      UUID.lastIndex = 0;
      let j = i;
      while (j < lines.length && lines[j].startsWith("| ")) j++;
      const run = lines.slice(i, j).sort((a, b) => (masked(a) < masked(b) ? -1 : masked(a) > masked(b) ? 1 : 0));
      lines.splice(i, j - i, ...run);
      i = j;
    }
    UUID.lastIndex = 0;
    return lines.join("\n");
  }
}

// A server's JSON keeps its own key order; the order is the server slice's, so JSON is compared by
// value with the keys sorted.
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
const sameResult = (ts, rs) =>
  rs !== undefined &&
  ts.exitCode === rs.exitCode &&
  canonical(ts.stdout) === canonical(rs.stdout) &&
  ts.stderr === rs.stderr;

// =========================================================================
// teams
// =========================================================================
function seedTeams() {
  const dir = `${HOME}/.claude/teams`;
  rmSync(dir, { recursive: true, force: true });
  const write = (rel, text) => {
    mkdirSync(`${dir}/${rel.split("/").slice(0, -1).join("/")}`, { recursive: true });
    writeFileSync(`${dir}/${rel}`, text);
  };
  write("alpha/config.json", JSON.stringify({ name: "alpha", description: "First team", members: [{ name: "lead" }, { name: "dev" }] }));
  write("beta/config.json", JSON.stringify({ description: "No name, no members" }));
  write("delta/config.json", JSON.stringify({ name: "delta", memberCount: 4 }));
  write("gamma/inboxes/lead.json", "[]");
  write("gamma/inboxes/dev.json", "[]");
  mkdirSync(`${dir}/empty`, { recursive: true });
}

const TEAM_STEPS = [
  ["teamsList", ["teams", "list"]],
  ["teamsListJson", ["teams", "list", "--json"]],
  ["teamsDeleteBadName", ["teams", "delete", "bad name!"]],
  ["teamsDeleteSlash", ["teams", "delete", "a/b"]],
  ["teamsDeleteEmptyDir", ["teams", "delete", "empty"]],
  ["teamsDeleteMissing", ["teams", "delete", "nothing"]],
  ["teamsDeleteAlpha", ["teams", "delete", "alpha"]],
  ["teamsDeleteAlphaAgain", ["teams", "delete", "alpha"]],
  ["teamsDeleteImplicit", ["teams", "delete", "gamma"]],
  ["teamsListAfter", ["teams", "list"]],
  ["teamsDeleteBeta", ["teams", "delete", "beta"]],
  ["teamsDeleteDelta", ["teams", "delete", "delta"]],
  ["teamsListNone", ["teams", "list"]],
  ["teamsListNoneJson", ["teams", "list", "--json"]],
];

async function teamsScenario(side) {
  seedTeams();
  const out = [];
  for (const [label, args] of TEAM_STEPS) out.push([label, await runCli(side, args)]);
  return out;
}

// =========================================================================
// group-chat
// =========================================================================
const AI_CHAT = { PPM_AI_CHAT: "1" };
const idIn = (r) => /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/.exec(r.stdout)?.[0] ?? "no-id";

async function groupScenario(side, live) {
  const out = [];
  const run = async (label, args, env) => {
    const r = await runCli(side, args, env);
    out.push([label, r]);
    return r;
  };
  await run("listEmpty", ["group-chat", "list", "-p", "app"]);
  await run("listEmptyJson", ["group-chat", "list", "-p", "app", "--json"]);
  await run("listNoProject", ["group-chat", "list"]);
  await run("listBlankProject", ["group-chat", "list", "-p", ""]);
  await run("listBadProject", ["group-chat", "list", "-p", "nope"]);
  await run("listByPath", ["group-chat", "list", "-p", PROJECT_DIR]);

  const made = await run("createJson", [
    "group-chat", "create", "Crew", "--leader", "Lead", "--member", "Ann", "--member", "Bob", "--max-turns", "7", "-p", "app", "--json",
  ]);
  let group = "no-id";
  try {
    group = JSON.parse(made.stdout).id;
  } catch {}
  const second = await run("createPlain", ["group-chat", "create", "Second 😀", "--leader", "Lead", "-p", "app"]);
  const other = idIn(second);
  await run("createNoProject", ["group-chat", "create", "X", "--leader", "Lead"]);
  await run("createBadMaxZero", ["group-chat", "create", "Bad", "--leader", "Lead", "--max-turns", "0", "-p", "app"]);
  await run("createBadMaxBig", ["group-chat", "create", "Bad", "--leader", "Lead", "--max-turns", "51", "-p", "app"]);
  await run("createBadMaxText", ["group-chat", "create", "Bad", "--leader", "Lead", "--max-turns", "abc", "-p", "app"]);
  await run("createBadMaxHex", ["group-chat", "create", "Hex", "--leader", "Lead", "--max-turns", "0x5", "-p", "app", "--json"]);
  await run("createDuplicateMember", ["group-chat", "create", "Dup", "--leader", "Lead", "--member", "Lead", "-p", "app"]);

  await run("list", ["group-chat", "list", "-p", "app"]);
  await run("listJson", ["group-chat", "list", "-p", "app", "--json"]);
  await run("show", ["group-chat", "show", group]);
  const shown = await run("showJson", ["group-chat", "show", group, "--json"]);
  await run("showMissing", ["group-chat", "show", "no-such-group"]);
  await run("showEncoded", ["group-chat", "show", "a b/c"]);
  let members = [];
  try {
    members = JSON.parse(shown.stdout).members;
  } catch {}
  // `membersAddDuplicate` adds a second Cy; rows that tie on joined_at come back in uuid order, so
  // the first Cy is told apart by its persona, not by its place in the list.
  const memberId = (name) =>
    (members.find((m) => m.name === name && (name !== "Cy" || m.persona === "Tester")) ?? {}).id ?? "no-member";

  await run("set", ["group-chat", "set", group, "--max-turns", "3"]);
  await run("setText", ["group-chat", "set", group, "--max-turns", "abc"]);
  await run("setZero", ["group-chat", "set", group, "--max-turns", "0"]);
  await run("setBig", ["group-chat", "set", group, "--max-turns", "99"]);
  await run("setFraction", ["group-chat", "set", group, "--max-turns", "1.5"]);
  await run("setBlank", ["group-chat", "set", group, "--max-turns", ""]);
  await run("setMissing", ["group-chat", "set", "no-such-group", "--max-turns", "3"]);

  await run("membersAdd", ["group-chat", "members", "add", group, "Cy", "--persona", "Tester", "--color", "#ff0000", "--model", "sonnet"]);
  await run("membersAddLeader", ["group-chat", "members", "add", group, "Dee", "--leader"]);
  await run("membersAddDuplicate", ["group-chat", "members", "add", group, "Cy"]);
  await run("membersAddBadColor", ["group-chat", "members", "add", group, "Eve", "--color", "red"]);
  await run("membersAddMissing", ["group-chat", "members", "add", "no-such-group", "Fay"]);
  const after = await run("showAfterAdd", ["group-chat", "show", group, "--json"]);
  try {
    members = JSON.parse(after.stdout).members;
  } catch {}

  await run("membersEdit", ["group-chat", "members", "edit", group, memberId("Cy"), "--model", "opus", "--persona", ""]);
  await run("membersEditName", ["group-chat", "members", "edit", group, memberId("Cy"), "--name", "Zed", "--color", ""]);
  await run("membersEditNothing", ["group-chat", "members", "edit", group, memberId("Cy")]);
  await run("membersEditLeader", ["group-chat", "members", "edit", group, memberId("Ann"), "--leader"]);
  await run("membersEditMissing", ["group-chat", "members", "edit", group, "no-such-member", "--name", "X"]);
  await run("membersEditBadColor", ["group-chat", "members", "edit", group, memberId("Bob"), "--color", "red"]);
  await run("showAfterEdit", ["group-chat", "show", group]);
  await run("membersRemoveLeader", ["group-chat", "members", "remove", group, memberId("Ann")]);
  await run("membersRemove", ["group-chat", "members", "remove", group, memberId("Bob")]);
  await run("membersRemoveMissing", ["group-chat", "members", "remove", group, "no-such-member"]);
  await run("showAfterRemove", ["group-chat", "show", group]);

  await run("stop", ["group-chat", "stop", group]);
  await run("stopMissing", ["group-chat", "stop", "no-such-group"]);
  // `message` and `resume` start real AI turns: run their refusals, and offline the server-only stop.
  await run("createInAiChat", ["group-chat", "create", "Z", "--leader", "Lead", "-p", "app"], AI_CHAT);
  await run("membersAddInAiChat", ["group-chat", "members", "add", group, "Gus"], AI_CHAT);
  await run("messageInAiChat", ["group-chat", "message", group, "hi"], AI_CHAT);
  await run("resumeInAiChat", ["group-chat", "resume", group], AI_CHAT);
  await run("editInAiChat", ["group-chat", "members", "edit", group, memberId("Cy"), "--model", "haiku"], AI_CHAT);
  await run("stopInAiChat", ["group-chat", "stop", group], AI_CHAT);
  if (!live) {
    await run("messageOffline", ["group-chat", "message", group, "hi"]);
    await run("resumeOffline", ["group-chat", "resume", group]);
  }

  await run("delete", ["group-chat", "delete", group]);
  await run("deleteAgain", ["group-chat", "delete", group]);
  await run("deleteSecond", ["group-chat", "delete", other]);
  await run("deleteMissing", ["group-chat", "delete", "no-such-group"]);
  await run("listAfter", ["group-chat", "list", "-p", "app"]);
  // In a project of its own: the TS route inserts the group before it checks the members, so a
  // blank leader leaves an empty group behind that the Rust route (one transaction) does not.
  await run("createBlankLeader", ["group-chat", "create", "Bad", "--leader", "", "-p", "orphans"]);
  return out;
}

function compare(phase, tsRows, rsRows) {
  const rename = { ts: renamer(), rs: renamer() };
  const view = (side, r) => ({
    ...r,
    stdout: rename[side](orderFree(r.stdout)),
    stderr: rename[side](r.stderr),
  });
  for (let i = 0; i < tsRows.length; i++) {
    const [label, ts] = tsRows[i];
    const rs = rsRows[i]?.[1];
    // The two lists are renamed in step, so the n-th id of one side is the n-th id of the other.
    const tsView = view("ts", ts);
    const rsView = rs && rsRows[i][0] === label ? view("rs", rs) : undefined;
    check(`${phase} ${label}`, sameResult(tsView, rsView), { ts: tsView, rs: rsView });
  }
}

// =========================================================================
// Setup: one registered project, the same folder on both sides
// =========================================================================
mkdirSync(PROJECT_DIR, { recursive: true });
mkdirSync(ORPHAN_DIR, { recursive: true });
for (const side of SIDES) {
  const r = await runCli(side, ["projects", "add", PROJECT_DIR, "--name", "app"]);
  check(`${side}: project registered`, r.exitCode === 0, r);
  const o = await runCli(side, ["projects", "add", ORPHAN_DIR, "--name", "orphans"]);
  check(`${side}: orphan project registered`, o.exitCode === 0, o);
}

console.log("# phase 1: no server");
{
  const ts = await teamsScenario("ts");
  const rs = await teamsScenario("rs");
  compare("offline", ts, rs);
}
{
  const ts = await groupScenario("ts", false);
  const rs = await groupScenario("rs", false);
  compare("offline", ts, rs);
}

console.log("# phase 2: live server");
const live = { ts: { teams: [], group: [] }, rs: { teams: [], group: [] } };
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
    live[side].teams = await teamsScenario(side);
    live[side].group = await groupScenario(side, true);
  } finally {
    proc.kill();
    await proc.exited;
  }
}
compare("live", live.ts.teams, live.rs.teams);
compare("live", live.ts.group, live.rs.group);

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
