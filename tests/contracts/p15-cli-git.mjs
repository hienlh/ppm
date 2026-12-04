// Paired TS (b22b8718) == Rust contract for p15-cli Slice (c) family `git`. Each case runs the
// same argv on both CLIs and compares exit code, stdout and stderr after normalizing what must
// differ (home dirs, db file names, ports, timestamps). Cases run with no server (the reads, the
// in-process writes and the server-only refusals) and against a live server of each side.
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8529),
  rs: Number(process.env.PPM_RS_PORT || 8527),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const work = (side) => `/scratch/work/${side}`;
const app = (side) => `${work(side)}/app`;
const out = (side) => `/scratch/out/${side}`;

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

function norm(side, s, keepAnsi = false) {
  let t = String(s ?? "");
  if (!keepAnsi) t = t.replace(ANSI_RE, "");
  return t
    // TS prints its logger's `[db] …` / `[config] …` lines on stderr while it opens or creates the
    // database; the Rust CLI reads read-only and logs nothing (approved in slice (a)).
    .split("\n")
    .filter((line) => !/^\[(db|config|git)\] /.test(line))
    .join("\n")
    .replaceAll(HOMES[side], "<HOME>")
    .replaceAll(work(side), "<WORK>")
    .replaceAll(out(side), "<OUT>")
    .replace(/ppm-rs\.db|ppm\.db/g, "<DB>")
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<PORT>")
    .replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<TIME>")
    // Commit, stash and tag-object hashes of what the CLI itself makes carry the wall-clock time;
    // discard ids are uuids.
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<ID>")
    // Dates git stamps with the wall clock (stashes, commits the CLI makes); setup commits use 2026-11-0N.
    .replace(/(?!2026-11-0[1-8]T)\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d\d:\d\d/g, "<GITDATE>")
    .replace(/(?<![0-9A-Za-z])[0-9a-f]{7,40}(?![0-9A-Za-z])/g, "<HASH>");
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

/** `stdin`: text piped to the command; left out, the command's stdin is closed. */
async function runCli(side, args, { env = {}, cwd = "/oracle", stdin } = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    cwd,
    env: baseEnv(env),
    stdin: stdin === undefined ? "ignore" : "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  if (stdin !== undefined) {
    proc.stdin.write(stdin);
    proc.stdin.end();
  }
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout: norm(side, stdout), stderr: norm(side, stderr), rawStdout: stdout, ansiStdout: norm(side, stdout, true) };
}

async function both(args, opts = {}) {
  const res = {};
  for (const side of SIDES) {
    const a = typeof args === "function" ? args(side) : args;
    const o = typeof opts === "function" ? opts(side) : opts;
    res[side] = await runCli(side, a, { cwd: app(side), ...o });
  }
  return res;
}

/** Runs both and requires identical exit code, stdout and stderr (normalized). `raw`: stdout compared with its ANSI sequences. */
async function same(label, args, opts = {}) {
  const r = await both(args, opts);
  const key = opts.raw ? "ansiStdout" : "stdout";
  check(
    `TS == RS: ${label}`,
    r.ts.exitCode === r.rs.exitCode && r.ts[key] === r.rs[key] && r.ts.stderr === r.rs.stderr,
    { ts: { ...r.ts, rawStdout: undefined, ansiStdout: undefined }, rs: { ...r.rs, rawStdout: undefined, ansiStdout: undefined } },
  );
  return r;
}

/**
 * An error the reference lets escape as an uncaught exception: Bun prints a source excerpt and a
 * stack that Rust cannot reproduce. Both must exit 1 with the same stdout and say the same error;
 * Rust says it as `✗ <message>` (docs/deviations.md).
 */
async function escapes(label, args, message) {
  const r = await both(args);
  check(
    "TS and RS both fail with " + message + ": " + label,
    r.ts.exitCode === 1 && r.rs.exitCode === 1 && r.ts.stdout === r.rs.stdout &&
      r.ts.stderr.includes("SQLiteError: " + message) && r.rs.stderr === "✗ " + message + "\n",
    r,
  );
  return r;
}

async function waitFor(fn, timeoutMs = 15_000, stepMs = 100) {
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
    cwd: "/oracle",
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

for (const side of SIDES) {
  mkdirSync(app(side), { recursive: true });
  mkdirSync(out(side), { recursive: true });
}
mkdirSync("/scratch/work/outside", { recursive: true });

// =========================================================================
// git on the host side of the scratch homes: fixed names and dates, so every setup commit has the
// same hash in both repositories.
// =========================================================================
function gitEnv(extra = {}) {
  return {
    PATH: "/usr/bin",
    HOME: "/scratch/home",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_AUTHOR_NAME: "Ann Author",
    GIT_AUTHOR_EMAIL: "ann@example.com",
    GIT_COMMITTER_NAME: "Ann Author",
    GIT_COMMITTER_EMAIL: "ann@example.com",
    ...extra,
  };
}
const clocks = { ts: 0, rs: 0 };
/** Runs `git` in `cwd` for one side; `dated` pins both dates so the commit hash is the same on both. */
async function git(side, cwd, args, { dated = false, stdin } = {}) {
  const day = "2026-11-0" + ((clocks[side]++ % 8) + 1) + "T10:00:00+07:00";
  const extra = dated ? { GIT_AUTHOR_DATE: day, GIT_COMMITTER_DATE: day } : {};
  const proc = Bun.spawn(["/usr/bin/git", ...args], { cwd, env: gitEnv(extra), stdin: stdin === undefined ? "ignore" : "pipe", stdout: "pipe", stderr: "pipe" });
  if (stdin !== undefined) { proc.stdin.write(stdin); proc.stdin.end(); }
  const [stdout, stderr, exitCode] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  return { exitCode, stdout, stderr };
}
/** The same git call on both sides, which must succeed. */
async function gitBoth(args, opts = {}, where = (side) => app(side)) {
  for (const side of SIDES) {
    const r = await git(side, where(side), args, opts);
    if (r.exitCode !== 0) check(`${side}: git ${args.join(" ")}`, false, r);
  }
}
const write = (rel, text) => { for (const side of SIDES) { mkdirSync(join(app(side), rel, ".."), { recursive: true }); writeFileSync(join(app(side), rel), text); } };

// =========================================================================
// 1. Commander help pages and usage errors (no database, no server)
// =========================================================================
const LEAVES = [
  ["status"], ["log"], ["diff"], ["stage"], ["unstage"], ["discard"], ["commit"], ["undo"], ["undo", "discard"], ["undo", "commit"],
  ["fetch"], ["pull"], ["push"], ["publish"], ["branch"], ["branch", "create"], ["branch", "checkout"], ["branch", "delete"], ["branch", "merge"],
  ["cherry-pick"], ["revert"], ["tag"], ["abort"], ["continue"], ["stash"], ["stash", "save"], ["stash", "list"], ["stash", "apply"], ["stash", "pop"],
  ["stash", "drop"], ["worktree"], ["worktree", "list"], ["worktree", "add"], ["worktree", "remove"], ["worktree", "prune"],
];
for (const argv of [
  ["git", "--help"], ["git", "-h"], ["git"], ["git", "bogus"], ["git", "stats"], ["git", "branch", "bogus"], ["git", "stash", "bogus"],
  ...LEAVES.map((l) => ["git", ...l, "--help"]),
  ["git", "stage"], ["git", "unstage"], ["git", "discard"], ["git", "undo"], ["git", "undo", "discard"], ["git", "undo", "commit"],
  ["git", "branch", "create"], ["git", "branch", "checkout"], ["git", "branch", "delete"], ["git", "branch", "merge"],
  ["git", "cherry-pick"], ["git", "revert"], ["git", "tag"], ["git", "stash", "apply"], ["git", "stash", "pop"], ["git", "stash", "drop"],
  ["git", "worktree", "add"], ["git", "worktree", "remove"], ["git", "status", "--nope"], ["git", "log", "-n"], ["git", "diff", "a", "b", "c"],
  ["git", "commit", "--message"], ["git", "push", "--remote"],
]) {
  await same(`\`ppm ${argv.join(" ")}\``, argv, { cwd: "/oracle" });
}

// =========================================================================
// 2. No project to work in
// =========================================================================
await same("status with no database", ["git", "status"]);
await same("log with no database", ["git", "log"]);
await same("status of a project that is not registered", ["git", "status", "-p", "nope"]);
await same("commit without a message fails before looking for a project", ["git", "commit"]);
await same("stash apply with a bad index fails before looking for a project", ["git", "stash", "apply", "abc"]);
await same("stash drop with a negative index", ["git", "stash", "drop", "-1"]);
await same("stash pop with a fractional index", ["git", "stash", "pop", "1.5"]);
await same("checkout with --detach and --track", ["git", "branch", "checkout", "main", "--detach", "--track"]);

// Register the project, then make it a repository with a bare remote beside it.
for (const side of SIDES) {
  const added = await runCli(side, ["projects", "add", app(side), "-n", "app"], { cwd: "/oracle" });
  check(`${side}: projects add app`, added.exitCode === 0, added);
}
await same("status of a folder that is not a repository", ["git", "status"]);
await gitBoth(["init", "-q", "-b", "main"]);
await gitBoth(["config", "user.name", "Ann Author"]);
await gitBoth(["config", "user.email", "ann@example.com"]);
await same("log of a repository with no commits", ["git", "log"]);
write("a.txt", "one\n");
write("src/b.txt", "bee\n");
await gitBoth(["add", "."]);
await gitBoth(["commit", "-q", "-m", "first commit"], { dated: true });
write("a.txt", "one\ntwo\n");
await gitBoth(["commit", "-q", "-am", "second: more of a"], { dated: true });
write("c.txt", "see\n");
await gitBoth(["add", "c.txt"]);
await gitBoth(["commit", "-q", "-m", "third, with é and \u{1F600}"], { dated: true });
await gitBoth(["tag", "v1"], { dated: true });
await gitBoth(["tag", "-a", "v1-annotated", "-m", "an annotated tag"], { dated: true });
for (const side of SIDES) {
  mkdirSync(`${work(side)}/remote.git`, { recursive: true });
  await git(side, `${work(side)}/remote.git`, ["init", "-q", "--bare", "-b", "main"]);
}
for (const side of SIDES) await git(side, app(side), ["remote", "add", "origin", `${work(side)}/remote.git`]);

// =========================================================================
// 3. Reads, offline (no server: the same routes run in the CLI itself)
// =========================================================================
await same("status of a clean tree", ["git", "status"]);
await same("status --json of a clean tree", ["git", "status", "--json"]);
await same("log", ["git", "log"]);
await same("log --json", ["git", "log", "--json"]);
for (const n of ["2", "1", "0", "abc", "-3", "1e3", "99999999999999999999", "501", " 7x", "+9", ""]) {
  await same("log -n " + JSON.stringify(n), ["git", "log", "-n", n]);
}
await same("log --count 2", ["git", "log", "--count", "2"]);
await same("diff of a clean tree", ["git", "diff"]);
await same("diff --json of a clean tree", ["git", "diff", "--json"]);
await same("diff between two refs", ["git", "diff", "HEAD~2", "HEAD"]);
await same("diff against one ref", ["git", "diff", "HEAD~1"]);
await same("diff of a ref that is not there", ["git", "diff", "nope"]);
await same("diff with an option-looking ref", ["git", "diff", "--output=x"]);
await same("status --project by name", ["git", "status", "-p", "app"]);
await same("status --project by path", (side) => ["git", "status", "-p", app(side)]);
await same("status --repo outside the project", ["git", "status", "--repo", "/scratch/work/outside"]);
await same("status --repo of the project itself", (side) => ["git", "status", "--repo", app(side)]);

// A working tree with every kind of change.
write("a.txt", "one\ntwo\nthree\n");
write("src/b.txt", "bee\nbee\n");
write("new.txt", "fresh\n");
write("bin.dat", "\u0000\u0001\u0002binary\u0000");
await gitBoth(["mv", "c.txt", "d.txt"]);
await gitBoth(["add", "src/b.txt"]);
await same("status with staged, unstaged, untracked and renamed files", ["git", "status"]);
await same("status --json with changes", ["git", "status", "--json"]);
await same("diff of the working tree", ["git", "diff"]);
await same("diff --json of the working tree", ["git", "diff", "--json"]);

// =========================================================================
// 4. Writes, offline
// =========================================================================
await same("stage a file that is not there", ["git", "stage", "nope.txt"]);
await same("stage two files", ["git", "stage", "a.txt", "new.txt"]);
await same("stage --json", ["git", "stage", "bin.dat", "--json"]);
await same("status after staging", ["git", "status"]);
await same("unstage one", ["git", "unstage", "bin.dat"]);
await same("unstage --json", ["git", "unstage", "new.txt", "--json"]);
await same("unstage a file that is not there", ["git", "unstage", "nope.txt"]);
await same("stage everything", ["git", "stage", "."]);
await same("commit without a message", ["git", "commit"]);
await same("commit with an empty message", ["git", "commit", "-m", ""]);
await same("commit with nothing staged (clean tree is separate)", ["git", "commit", "-m", "x", "-p", "app", "--repo", "src"]);
const committed = await same("commit", ["git", "commit", "-m", "work: everything at once"]);
check("the commit said what it made", /Committed: <HASH> "work: everything at once"/.test(committed.rs.stdout), committed.rs);
await same("commit again with nothing staged", ["git", "commit", "-m", "again"]);
await same("commit --amend needs no new message", ["git", "commit", "--amend"]);
write("amend.txt", "amend me\n");
await same("stage for an amend", ["git", "stage", "amend.txt"]);
await same("commit --amend -m --signoff", ["git", "commit", "--amend", "-m", "amended", "--signoff"]);
await same("commit --json", ["git", "commit", "--amend", "-m", "amended again", "--json"], {});
await same("log after the commits", ["git", "log", "-n", "3"]);

// A discard is kept for an undo: its id is random, so each side's own id is read from its output.
write("a.txt", "one\ntwo\nthree\nfour\n");
write("d.txt", "changed\n");
await same("discard a file that has no changes", ["git", "discard", "src/b.txt"]);
const discards = {};
for (const side of SIDES) {
  const r = await runCli(side, ["git", "discard", "a.txt", "d.txt"], { cwd: app(side) });
  discards[side] = { r, id: /undo discard (\S+?)\)/.exec(r.rawStdout.replace(ANSI_RE, ""))?.[1] };
  check(`${side}: discard printed an undo id`, r.exitCode === 0 && Boolean(discards[side].id), r);
}
check("TS == RS: discard output", discards.ts.r.exitCode === discards.rs.r.exitCode && discards.ts.r.stdout === discards.rs.r.stdout && discards.ts.r.stderr === discards.rs.r.stderr, { ts: discards.ts.r, rs: discards.rs.r });
await same("status after a discard", ["git", "status"]);
for (const side of SIDES) {
  const r = await runCli(side, ["git", "undo", "discard", discards[side].id], { cwd: app(side) });
  check(`${side}: undo discard`, r.exitCode === 0 && r.stdout.includes("Restored"), r);
}
await same("status after undoing the discard", ["git", "status"]);
await same("undo a discard that is not there", ["git", "undo", "discard", "nope"]);
await same("stage --json again", ["git", "stage", "a.txt", "--json"]);
await same("undo commit of a hash that is not the last", ["git", "undo", "commit", "0123456789abcdef0123456789abcdef01234567"]);
await same("unstage everything", ["git", "unstage", "."]);

// Branches, tags, picks and reverts.
await same("branch create", ["git", "branch", "create", "feature"]);
await same("branch create that exists", ["git", "branch", "create", "feature"]);
await same("branch create from a ref", ["git", "branch", "create", "from-v1", "--from", "v1"]);
await same("branch create with a bad name", ["git", "branch", "create", "-bad"]);
await same("branch create with a range", ["git", "branch", "create", "a..b"]);
await same("branch checkout", ["git", "branch", "checkout", "main"]);
await same("branch checkout --detach", ["git", "branch", "checkout", "v1", "--detach"]);
await same("status when detached", ["git", "status"]);
await same("branch checkout of a branch that is not there", ["git", "branch", "checkout", "nope"]);
await same("branch checkout back", ["git", "branch", "checkout", "main"]);
await same("tag", ["git", "tag", "v2"]);
await same("tag at a commit", ["git", "tag", "v0", "--at", "HEAD~1"]);
await same("tag that exists", ["git", "tag", "v2"]);
await same("tag --json", ["git", "tag", "v3", "--json"]);
await same("branch delete", ["git", "branch", "delete", "from-v1"]);
await same("branch delete that is not there", ["git", "branch", "delete", "from-v1"]);
await same("branch delete the current branch", ["git", "branch", "delete", "main"]);
await same("branch merge", ["git", "branch", "merge", "feature"]);
await same("revert the last commit", ["git", "revert", "HEAD"]);
await same("revert a hash that is not there", ["git", "revert", "0123456789abcdef"]);
await same("cherry-pick what is already there", ["git", "cherry-pick", "HEAD"]);
await same("abort with nothing under way", ["git", "abort"]);
await same("continue with nothing under way", ["git", "continue"]);
await same("log with refs", ["git", "log", "-n", "6"]);

// A merge that conflicts, seen from status, continue and abort.
await gitBoth(["checkout", "-q", "-b", "left"]);
write("conflict.txt", "left\n");
await gitBoth(["add", "conflict.txt"]);
await gitBoth(["commit", "-q", "-m", "left side"], { dated: true });
await gitBoth(["checkout", "-q", "main"]);
await gitBoth(["checkout", "-q", "-b", "right"]);
write("conflict.txt", "right\n");
await gitBoth(["add", "conflict.txt"]);
await gitBoth(["commit", "-q", "-m", "right side"], { dated: true });
await same("merge that conflicts", ["git", "branch", "merge", "left"]);
await same("status in the middle of a merge", ["git", "status"]);
await same("status --json in the middle of a merge", ["git", "status", "--json"]);
await same("continue with the conflict unresolved", ["git", "continue"]);
await same("abort the merge", ["git", "abort"]);
await same("status after the abort", ["git", "status"]);
await gitBoth(["checkout", "-q", "main"]);

// Stashes: by index and hash.
write("a.txt", "stash me\n");
write("untracked-for-stash.txt", "u\n");
await same("stash list with none", ["git", "stash", "list"]);
await same("stash list --json with none", ["git", "stash", "list", "--json"]);
await same("stash save", ["git", "stash", "save", "-m", "first stash"]);
await same("stash save with nothing to stash", ["git", "stash", "save"]);
write("a.txt", "stash me again\n");
await same("stash save --include-untracked", ["git", "stash", "save", "-u", "-m", "second stash"]);
await same("stash list", ["git", "stash", "list"]);
await same("stash list --json", ["git", "stash", "list", "--json"]);
await same("stash save --json (nothing to stash)", ["git", "stash", "save", "--json"]);
await same("stash apply an index that is not there", ["git", "stash", "apply", "7"]);
await same("stash apply with a hash that is not that stash", ["git", "stash", "apply", "0", "--expect", "0123456789abcdef0123456789abcdef01234567"]);
await same("stash apply", ["git", "stash", "apply", "1"]);
await same("status after the apply", ["git", "status"]);
await same("stash drop", ["git", "stash", "drop", "0"]);
await same("stash pop", ["git", "stash", "pop", "0"]);
await same("stash list when empty again", ["git", "stash", "list"]);
await same("stash pop 1e21 (an integer past what an index is)", ["git", "stash", "pop", "1e21"]);
await same("status --json after the stashes", ["git", "status", "--json"]);
await gitBoth(["checkout", "-q", "--", "."]);
await gitBoth(["clean", "-qfd"]);

// Worktrees.
await same("worktree list", ["git", "worktree", "list"]);
await same("worktree list --json", ["git", "worktree", "list", "--json"]);
await same("worktree add with a new branch", (side) => ["git", "worktree", "add", `${work(side)}/wt1`, "-b", "wt-branch"]);
await same("worktree add an existing branch", (side) => ["git", "worktree", "add", `${work(side)}/wt2`, "--branch", "feature"]);
await same("worktree add into a folder that exists", (side) => ["git", "worktree", "add", `${work(side)}/wt1`]);
await same("worktree list with linked ones", ["git", "worktree", "list"]);
await same("worktree remove", (side) => ["git", "worktree", "remove", `${work(side)}/wt2`]);
await same("worktree remove one that is not there", (side) => ["git", "worktree", "remove", `${work(side)}/wt2`]);
await same("worktree remove --force", (side) => ["git", "worktree", "remove", `${work(side)}/wt1`, "-f"]);
await same("worktree prune", ["git", "worktree", "prune"]);
await same("worktree prune --json", ["git", "worktree", "prune", "--json"]);

// Remotes: a bare repository beside the project, and one whose URL carries a token.
await same("publish a branch with no upstream", ["git", "publish"]);
await same("push", ["git", "push"]);
await same("fetch", ["git", "fetch"]);
await same("fetch --prune --remote origin", ["git", "fetch", "--prune", "--remote", "origin"]);
await same("fetch a remote that is not there", ["git", "fetch", "--remote", "nowhere"]);
await same("push to a remote that is not there", ["git", "push", "--remote", "nowhere", "--branch", "main"]);
await same("push --branch without --remote", ["git", "push", "--branch", "main"]);
await same("pull", ["git", "pull"]);
await same("pull --rebase", ["git", "pull", "--rebase"]);
for (const side of SIDES) await git(side, app(side), ["remote", "add", "leaky", "https://someuser:s3cr3t-token@127.0.0.1:9/leak.git"]);
for (const [label, argv] of [
  ["push to a remote whose URL has a token", ["git", "push", "--remote", "leaky", "--branch", "main"]],
  ["fetch of a remote whose URL has a token", ["git", "fetch", "--remote", "leaky"]],
]) {
  const r = await same(label, argv);
  check(label + ": the token never reaches the output", !/s3cr3t-token/.test(r.ts.stdout + r.ts.stderr + r.rs.stdout + r.rs.stderr), r);
}

// =========================================================================
// 5. Live servers: the same commands, now through the running PPM
// =========================================================================
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => (await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`)).ok);
    check(`${side}: live server started on ${PORTS[side]}`, Boolean(ready));
  }
  await same("status (live)", ["git", "status"]);
  await same("log (live)", ["git", "log", "-n", "4"]);
  await same("diff (live)", ["git", "diff", "HEAD~1"]);
  write("live.txt", "live\n");
  await same("stage (live)", ["git", "stage", "live.txt"]);
  await same("commit (live)", ["git", "commit", "-m", "live commit"]);
  await same("commit again with nothing staged (live)", ["git", "commit", "-m", "again"]);
  await same("branch create (live)", ["git", "branch", "create", "live-branch"]);
  await same("tag (live)", ["git", "tag", "live-tag"]);
  write("live.txt", "live, changed\n");
  await same("stash save (live)", ["git", "stash", "save", "-m", "live stash"]);
  await same("stash list (live)", ["git", "stash", "list"]);
  await same("stash pop (live)", ["git", "stash", "pop", "0"]);
  await same("status --json (live)", ["git", "status", "--json"]);
  await same("push (live)", ["git", "push"]);
  await same("fetch (live)", ["git", "fetch"]);
  await same("worktree list (live)", ["git", "worktree", "list"]);
  await same("push to a remote whose URL has a token (live)", ["git", "push", "--remote", "leaky", "--branch", "main"]);
  await same("status --repo outside the project (live)", ["git", "status", "--repo", "/scratch/work/outside"]);
  await same("abort with nothing under way (live)", ["git", "abort"]);
} finally {
  for (const side of SIDES) servers[side]?.kill();
  await Promise.all(SIDES.map((side) => servers[side]?.exited));
}

console.log(`p15-cli-git: ${passed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
