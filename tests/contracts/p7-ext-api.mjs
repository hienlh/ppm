// Paired TS == Rust for the vscode-compat verbs an extension's worker asks the main side for
// (`src/services/extension-rpc-handlers.ts` in TS, `ppm-server/src/extensions/vscode_api.rs` in Rust):
// process:spawn, workspace:fs:*, workspace:findFiles, window:show*/openTab/switchProject, commands:*,
// the browser's answers on /ws/extensions, and client:timezone reaching `vscode.env.clientTimeZone`.
// A fixture extension is dev-linked into each side and driven through POST /api/extensions/commands/execute.
import { mkdirSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { PORTS, tokens, call, check, finish, maskPaths } from "/contracts/basic-lib.mjs";

const sides = ["ts", "rs"];
const root = { ts: "/scratch/ext-api/ts", rs: "/scratch/ext-api/rs" };
maskPaths(root.ts, root.rs);
const mask = (side, v) => JSON.parse(JSON.stringify(v ?? null).split(root[side]).join("@P"));

const fixture = `export function activate(context, api) {
  const wrap = async (f) => { try { const value = await f(); return { value: value === undefined ? "<undefined>" : value }; } catch (e) { return { error: String(e?.message ?? e) }; } };
  context.subscriptions.push(api.commands.registerCommand("vsapi.run", async (op) => {
    const uri = (p) => api.Uri.file(p);
    switch (op.kind) {
      case "spawn": return wrap(() => api.process.spawn(op.cmd, op.args, op.cwd, op.options));
      case "write": return wrap(() => api.workspace.fs.writeFile(uri(op.path), new TextEncoder().encode(op.text)));
      case "read": return wrap(async () => new TextDecoder().decode(await api.workspace.fs.readFile(uri(op.path))));
      case "stat": return wrap(async () => { const s = await api.workspace.fs.stat(uri(op.path)); return { type: s.type, size: s.size, mtime: typeof s.mtime, recent: Math.abs(Date.now() - s.mtime) < 600000 }; });
      case "readdir": return wrap(async () => (await api.workspace.fs.readDirectory(uri(op.path))).sort((a, b) => a[0].localeCompare(b[0])));
      case "find": return wrap(async () => (await api.workspace.findFiles(op.pattern, op.max)).map((u) => u.fsPath));
      case "execute": return wrap(() => api.commands.executeCommand(op.command));
      case "list": return wrap(async () => (await api.commands.getCommands()).filter((c) => c.startsWith("vsapi.")).sort());
      case "message": return wrap(() => api.window.showWarningMessage(op.text, ...(op.items ?? [])));
      case "pick": return wrap(() => api.window.showQuickPick(op.items, op.options));
      case "input": return wrap(() => api.window.showInputBox(op.options));
      case "composer": return wrap(() => api.window.showComposer(op.options));
      case "tab": return wrap(() => api.window.openTab(op.tabType, op.title, op.projectId, op.metadata, op.options));
      case "switch": return wrap(() => api.window.switchProject(op.name));
      case "tz": return wrap(() => api.env.clientTimeZone ?? null);
    }
    return { error: "unknown op" };
  }));
}`;

for (const side of sides) {
  const proj = root[side] + "/proj", ext = root[side] + "/ext";
  mkdirSync(proj, { recursive: true });
  mkdirSync(ext, { recursive: true });
  const git = (...args) => execFileSync("git", args, { cwd: proj, env: { ...process.env, GIT_AUTHOR_NAME: "Fixture", GIT_AUTHOR_EMAIL: "f@x", GIT_COMMITTER_NAME: "Fixture", GIT_COMMITTER_EMAIL: "f@x", GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z", GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z" } });
  git("init", "-q", "-b", "main");
  writeFileSync(proj + "/a.txt", "alpha\n");
  mkdirSync(proj + "/sub");
  writeFileSync(proj + "/sub/b.txt", "beta\n");
  git("add", ".");
  git("commit", "-q", "-m", "first commit");
  writeFileSync(ext + "/package.json", JSON.stringify({ name: "vsapi-fixture", version: "1.0.0", main: "index.ts", ppm: { displayName: "VS API fixture" },
    contributes: { commands: [{ command: "vsapi.run", title: "Run" }, { command: "vsapi.declared", title: "Declared only" }] } }));
  writeFileSync(ext + "/index.ts", fixture);
  const added = await call(side, "/api/projects", "POST", { name: "proj", path: proj });
  check("add project " + side, added.status === 201, added);
  const linked = await call(side, "/api/extensions/dev-link", "POST", { path: ext });
  check("dev-link fixture " + side, linked.status === 201, linked);
}

const run = (side, op) => call(side, "/api/extensions/commands/execute", "POST", { command: "vsapi.run", args: [op] }).then((r) => mask(side, r.body?.data?.result ?? r.body));
async function same(label, opFor, normalize = (x) => x) {
  const [a, b] = [normalize(await run("ts", opFor("ts"))), normalize(await run("rs", opFor("rs")))];
  check(label, JSON.stringify(a) === JSON.stringify(b), a, b);
  return a;
}
const at = (p) => (side) => root[side] + p;

// process:spawn
const log = await same("spawn git log in a project", (s) => ({ kind: "spawn", cmd: "git", args: ["log", "--format=%s"], cwd: at("/proj")(s) }));
check("spawn git log answers the commit", log?.value?.stdout === "first commit\n" && log.value.exitCode === 0, log);
await same("spawn exit code and stderr", (s) => ({ kind: "spawn", cmd: "git", args: ["rev-parse", "--verify", "no-such-ref"], cwd: at("/proj")(s) }));
const denied = await same("spawn refuses a command off the allowlist", (s) => ({ kind: "spawn", cmd: "sh", args: ["-c", "true"], cwd: at("/proj")(s) }));
check("spawn refusal names the allowlist", /not allowed\. Allowed: git, gh, node, bun, npx, sqlite3/.test(denied?.error ?? ""), denied);
await same("spawn refuses a path ending in an allowed name", (s) => ({ kind: "spawn", cmd: "/bin/sh-git", args: [], cwd: at("/proj")(s) }));
await same("spawn refuses a cwd outside every root", () => ({ kind: "spawn", cmd: "git", args: ["status"], cwd: "/etc" }));
await same("spawn of a missing allowed binary", (s) => ({ kind: "spawn", cmd: "/no-such-dir/git", args: [], cwd: at("/proj")(s) }));
await same("spawn env: extension variables pass, PATH and HOME do not", (s) => ({ kind: "spawn", cmd: "git", args: ["var", "GIT_AUTHOR_IDENT"], cwd: at("/proj")(s),
  options: { env: { GIT_AUTHOR_NAME: "Env Fixture", GIT_AUTHOR_EMAIL: "env@x", GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z", PATH: "/nonexistent", HOME: "/nonexistent" } } }));
const killed = await same("spawn timeout kills with SIGTERM", (s) => ({ kind: "spawn", cmd: "bun", args: ["-e", "setTimeout(()=>{},20000)"], cwd: at("/proj")(s), options: { timeout: 400 } }));
check("spawn timeout exit code is 143", killed?.value?.exitCode === 143, killed);

// workspace.fs
await same("fs write in a project", (s) => ({ kind: "write", path: at("/proj/new.txt")(s), text: "héllo\n" }));
await same("fs read back", (s) => ({ kind: "read", path: at("/proj/new.txt")(s) }));
await same("fs stat file", (s) => ({ kind: "stat", path: at("/proj/new.txt")(s) }));
await same("fs stat dir type", (s) => ({ kind: "stat", path: at("/proj/sub")(s) }), (r) => ({ type: r?.value?.type, error: r?.error }));
await same("fs readDirectory", (s) => ({ kind: "readdir", path: at("/proj")(s) }));
await same("fs read missing file", (s) => ({ kind: "read", path: at("/proj/missing.txt")(s) }));
await same("fs read a directory", (s) => ({ kind: "read", path: at("/proj/sub")(s) }));
await same("fs stat missing", (s) => ({ kind: "stat", path: at("/proj/missing.txt")(s) }));
await same("fs readDirectory of a file", (s) => ({ kind: "readdir", path: at("/proj/a.txt")(s) }));
await same("fs readDirectory missing", (s) => ({ kind: "readdir", path: at("/proj/nope")(s) }));
const outside = await same("fs refuses outside every root", () => ({ kind: "read", path: "/etc/hostname" }));
check("fs refusal wording", outside?.error === "Path outside allowed scope: /etc/hostname", outside);
await same("fs refuses .. out of a project", (s) => ({ kind: "read", path: at("/proj/../ext/package.json")(s) }));
await same("fs write outside every root", () => ({ kind: "write", path: "/scratch/ext-api-outside.txt", text: "x" }));

// workspace.findFiles scans the server's own folder, which differs by side: only a pattern matching nothing compares.
await same("findFiles with no match", () => ({ kind: "find", pattern: "*.no-such-ext-api", max: 5 }));

// commands
await same("executeCommand of a contributed command", () => ({ kind: "execute", command: "vsapi.declared" }));
await same("executeCommand of an unknown command", () => ({ kind: "execute", command: "vsapi.unknown" }));
await same("getCommands lists contributions", () => ({ kind: "list" }));

// window: the browser side, over /ws/extensions
function connect(side) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket("ws://127.0.0.1:" + PORTS[side] + "/ws/extensions?token=" + encodeURIComponent(tokens[side]));
    const frames = [];
    ws.onmessage = (e) => frames.push(JSON.parse(e.data));
    ws.onerror = () => reject(Error("socket " + side));
    ws.onopen = async () => {
      ws.send(JSON.stringify({ type: "ready" }));
      for (let i = 0; i < 200 && !frames.some((f) => f.type === "contributions:update"); i++) await Bun.sleep(25);
      resolve({ ws, frames });
    };
  });
}
async function take(conn, type) {
  for (let i = 0; i < 200; i++) {
    const at = conn.frames.findIndex((f) => f.type === type);
    if (at >= 0) return conn.frames.splice(at, 1)[0];
    await Bun.sleep(25);
  }
  return null;
}
const strip = (f) => { if (!f) return f; const { id, requestId, ...rest } = f; return { ...rest, id: typeof id, requestId: typeof requestId }; };
const conns = { ts: await connect("ts"), rs: await connect("rs") };
try {
  // A prompt the browser answers: what it was shown, what the extension got back, and the dismiss after.
  async function prompt(label, op, showType, answer, dismissType) {
    const seen = {}, results = {}, dismissed = {};
    for (const side of sides) {
      const pending = run(side, op);
      const shown = await take(conns[side], showType);
      seen[side] = strip(shown);
      if (shown && answer) conns[side].ws.send(JSON.stringify(answer(shown)));
      results[side] = await pending;
      dismissed[side] = dismissType ? strip(await take(conns[side], dismissType)) : null;
    }
    check(label + ": what the browser is shown", JSON.stringify(seen.ts) === JSON.stringify(seen.rs), seen.ts, seen.rs);
    check(label + ": what the extension gets", JSON.stringify(results.ts) === JSON.stringify(results.rs), results.ts, results.rs);
    if (dismissType) check(label + ": dismissed after", JSON.stringify(dismissed.ts) === JSON.stringify(dismissed.rs) && dismissed.ts !== null, dismissed.ts, dismissed.rs);
    return results.ts;
  }
  const picked = await prompt("quick pick", { kind: "pick", items: ["one", "two"], options: { placeHolder: "Pick one" } }, "quickpick:show",
    (f) => ({ type: "quickpick:resolve", requestId: f.requestId, selected: [{ label: "two" }] }), "quickpick:dismiss");
  check("quick pick answers the picked label", picked?.value === "two", picked);
  await prompt("quick pick cancelled", { kind: "pick", items: ["one"] }, "quickpick:show",
    (f) => ({ type: "quickpick:resolve", requestId: f.requestId }), "quickpick:dismiss");
  const typed = await prompt("input box", { kind: "input", options: { prompt: "Name?", placeHolder: "name", value: "x" } }, "inputbox:show",
    (f) => ({ type: "inputbox:resolve", requestId: f.requestId, value: "typed" }), "inputbox:dismiss");
  check("input box answers the typed value", typed?.value === "typed", typed);
  await prompt("composer", { kind: "composer", options: { title: "Compose" } }, "composer:show",
    (f) => ({ type: "composer:resolve", requestId: f.requestId, result: { text: "composed", attachments: [] } }), "composer:dismiss");
  const action = await prompt("toast with buttons", { kind: "message", text: "Proceed?", items: ["Yes", "No"] }, "notification",
    (f) => ({ type: "notification:action", id: f.id, action: "Yes" }), null);
  check("toast answers the clicked button", action?.value === "Yes", action);
  await prompt("toast without buttons", { kind: "message", text: "Just so you know" }, "notification", null, null);
  await prompt("openTab with placement", { kind: "tab", tabType: "extension", title: "Fixture tab", projectId: "proj", metadata: { viewType: "x" }, options: { preferWindow: true } }, "tab:open", null, null);
  await prompt("switchProject", { kind: "switch", name: "proj" }, "project:switch", null, null);

  // client:timezone reaches the extension's `vscode.env.clientTimeZone`; an invalid report changes nothing.
  const zones = {};
  for (const side of sides) {
    conns[side].ws.send(JSON.stringify({ type: "client:timezone", timeZone: "Not/AZone", deviceId: "device-fixture-01" }));
    conns[side].ws.send(JSON.stringify({ type: "client:timezone", timeZone: "Asia/Ho_Chi_Minh", deviceId: "device-fixture-01" }));
    let zone;
    for (let i = 0; i < 80; i++) { zone = await run(side, { kind: "tz" }); if (zone?.value) break; await Bun.sleep(50); }
    zones[side] = zone;
  }
  check("client:timezone reaches env.clientTimeZone", zones.ts?.value === "Asia/Ho_Chi_Minh" && JSON.stringify(zones.ts) === JSON.stringify(zones.rs), zones.ts, zones.rs);
} finally {
  for (const side of sides) conns[side].ws.close();
}
// With no extension socket open, a composer answers at once rather than waiting on nobody.
await Bun.sleep(200);
await same("composer with no browser open", () => ({ kind: "composer", options: {} }));

finish("p7-ext-api");
