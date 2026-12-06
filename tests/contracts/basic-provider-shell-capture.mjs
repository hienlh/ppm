// A shell command's file changes enter the chat's review (TS `shell-change-tracker.ts`, d9655127): each Bash call is
// bracketed with `git status`, and every file whose status or stat moved gets the session's "before" (first capture
// wins) and the call's two states in its history. The fake CLI (shell-capture-provider.py) makes the writes itself,
// between the hooks, so only the bracketing is under test.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { call, HOMES, PORTS, tokens } from "/contracts/basic-lib.mjs";

const sha = text => createHash("sha256").update(text).digest("hex");
const git = (cwd, ...args) => execFileSync("git", ["-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid", ...args], { cwd, stdio: "pipe" });

// Two chats: a live CLI keeps the mode it started in (TS), so the Ask turns run in a chat of their own.
const TURNS = [
  // Bypass: a tracked file edited, an untracked one appended to, one created, one deleted, one git ignores written.
  { chat: 0, mode: "bypassPermissions", call: { id: "bash-a", command: "sed -i s/one/two/ tracked.txt && printf more >> dirty.txt && printf new > made.txt && rm gone.txt && printf x > ignored.txt",
    writes: [["tracked.txt", "two\n"], ["dirty.txt", "dirty\nmore\n"], ["made.txt", "new\n"], ["gone.txt", null], ["ignored.txt", "x"]] } },
  // Bypass: a clean file edited and committed in the same command, so the status is clean on both sides; HEAD moved.
  { chat: 0, mode: "bypassPermissions", call: { id: "bash-b", command: "printf c2 > committed.txt && git commit -am b", writes: [["committed.txt", "c2\n"]], commit: "b" } },
  // Ask: the snapshot is taken once the card is approved, so a file written while it waits is not the command's.
  { chat: 1, mode: "default", call: { id: "bash-c", command: "printf x >> marker.txt", writes: [["marker.txt", "x\n"]] }, duringWait: ["waited.txt", "w\n"] },
  // Ask, denied: the command never ran, nothing is recorded.
  { chat: 1, mode: "default", call: { id: "bash-d", command: "printf y >> denied.txt", writes: [["denied.txt", "y\n"]] }, deny: true },
];

async function turn(side, id, root, t) {
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/shellcap/chat/${id}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
  const types = [];
  let cards = 0;
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error(side + " " + t.call.id + " timeout " + types.join(","))), 20000);
      let started = false;
      ws.onmessage = ({ data }) => {
        const f = JSON.parse(data); types.push(f.type);
        if (f.type === "session_state" && !started) {
          started = true;
          ws.send(JSON.stringify({ type: "message", content: "Run it SHELL:" + JSON.stringify(t.call), permissionMode: t.mode, clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "approval_request") {
          cards++;
          assert.equal(f.tool, "Bash");
          if (t.duringWait) writeFileSync(root + "/" + t.duringWait[0], t.duringWait[1]);
          // Long enough that a snapshot taken when the hook arrived would have run first.
          setTimeout(() => ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: !t.deny })), 150);
        }
        if (f.type === "done") { clearTimeout(timer); resolve(); }
        if (f.type === "error") { clearTimeout(timer); reject(Error(side + " " + JSON.stringify(f))); }
      };
    });
  } finally { ws.close(); }
  assert.equal(cards, t.mode === "default" ? 1 : 0, side + " " + t.call.id + " cards: " + types.join(","));
}

/** What the session keeps, by project-relative path: its "before"s and each file's history (call, phase, hash, kind). */
function kept(side, id, root) {
  const dir = HOMES[side] + "/session-baselines/" + id;
  const rel = p => p.slice(root.length + 1);
  const baselines = {};
  const history = {};
  if (!existsSync(dir)) return { baselines, history };
  for (const name of readdirSync(dir).filter(n => n.endsWith(".json"))) {
    const r = JSON.parse(readFileSync(dir + "/" + name, "utf8"));
    assert.equal(name, sha(r.path) + ".json");
    baselines[rel(r.path)] = { existed: r.existed, content: r.content ?? null, binary: r.binary ?? false, tooLarge: r.tooLarge ?? false };
  }
  if (existsSync(dir + "/history")) {
    for (const name of readdirSync(dir + "/history")) {
      const [header, ...lines] = readFileSync(dir + "/history/" + name, "utf8").trimEnd().split("\n").map(JSON.parse);
      history[rel(header.path)] = lines.map(({ c, p, h, k }) => ({ c, p, h, k: k ?? null }));
    }
  }
  return { baselines: sorted(baselines), history: sorted(history) };
}
const sorted = o => Object.fromEntries(Object.entries(o).sort(([a], [b]) => a.localeCompare(b)));
const h16 = text => text === null ? null : sha(text).slice(0, 16);
const pair = (c, before, after) => [{ c, p: "b", h: h16(before), k: null }, { c, p: "a", h: h16(after), k: null }];

const results = {};
for (const side of ["ts", "rs"]) {
  const root = "/scratch/provider-shell-capture/" + side;
  mkdirSync(root, { recursive: true });
  git(root, "init", "-q", "-b", "main");
  writeFileSync(root + "/tracked.txt", "one\n");
  writeFileSync(root + "/gone.txt", "gone\n");
  writeFileSync(root + "/committed.txt", "c1\n");
  writeFileSync(root + "/.gitignore", "ignored.txt\n");
  git(root, "add", "-A");
  git(root, "commit", "-qm", "init");
  writeFileSync(root + "/dirty.txt", "dirty\n");
  assert.equal((await call(side, "/api/projects", "POST", { name: "shellcap", path: root })).status, 201);
  const base = "/api/project/shellcap/chat/sessions";
  const ids = [];
  for (const title of ["Shell capture bypass", "Shell capture ask"]) ids.push((await call(side, base, "POST", { providerId: "claude", title })).body.data.id);
  for (const t of TURNS) await turn(side, ids[t.chat], root, t);
  assert.equal(readFileSync(root + "/tracked.txt", "utf8"), "two\n");
  assert.equal(existsSync(root + "/denied.txt"), false);
  results[side] = [];
  for (const id of ids) {
    const list = await call(side, base + "/" + id + "/file-changes", "POST", {});
    assert.equal(list.status, 200, JSON.stringify(list.body));
    const files = (list.body.data.files ?? list.body.data).map(f => ({ path: f.path.startsWith("/") ? f.path.slice(root.length + 1) : f.path, status: f.status, additions: f.additions, deletions: f.deletions })).sort((a, b) => a.path.localeCompare(b.path));
    results[side].push({ ...kept(side, id, root), files });
  }
}

for (const side of ["ts", "rs"]) {
  const [bypass, ask] = results[side];
  assert.deepEqual(bypass.baselines, {
    "committed.txt": { existed: true, content: "c1\n", binary: false, tooLarge: false },
    "dirty.txt": { existed: true, content: "dirty\n", binary: false, tooLarge: false },
    "gone.txt": { existed: true, content: "gone\n", binary: false, tooLarge: false },
    "made.txt": { existed: false, content: null, binary: false, tooLarge: false },
    "tracked.txt": { existed: true, content: "one\n", binary: false, tooLarge: false },
  }, side + " bypass baselines");
  assert.deepEqual(bypass.history, {
    "committed.txt": pair("bash-b", "c1\n", "c2\n"),
    "dirty.txt": pair("bash-a", "dirty\n", "dirty\nmore\n"),
    "gone.txt": pair("bash-a", "gone\n", null),
    "made.txt": pair("bash-a", null, "new\n"),
    "tracked.txt": pair("bash-a", "one\n", "two\n"),
  }, side + " bypass history");
  assert.deepEqual(ask.baselines, { "marker.txt": { existed: false, content: null, binary: false, tooLarge: false } }, side + " ask baselines");
  assert.deepEqual(ask.history, { "marker.txt": pair("bash-c", null, "x\n") }, side + " ask history");
}
assert.deepEqual(results.rs, results.ts);
console.log("PASS Bash calls' file changes (edit, append, create, delete, edit+commit, after an approved card) enter the review on both servers; ignored files, files written while the card waited and denied calls do not");
