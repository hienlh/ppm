// Paired TS == Rust fixture for p15-sessions-parity:
// 1. Ghost Claude row (in DB + pinned, .jsonl removed on disk) -> hidden on both
// 2. Migrated Codex row with an orig title in session_titles -> orig title ignored; rollout prompt shown
// 3. Codex row with NULL / empty session_titles -> rollout prompt shown, not "New Chat" (plus ghost Codex hidden)
// 4. Antigravity disk-only session with no providerId filter -> listed on both
// 5. Shared-context title (<ppm-shared-context>...</ppm-shared-context>\n\nReal Title) -> stripped on both
import { mkdirSync, rmSync, symlinkSync, writeFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { Database } from "bun:sqlite";
import { PORTS, tokens, compare, compareIds, compareSides, call, check, finish, turn, maskPaths } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/sessions-parity/ts/proj", rs: "/scratch/sessions-parity/rs/proj" };
const otherRoots = { ts: "/scratch/sessions-parity/ts/other", rs: "/scratch/sessions-parity/rs/other" };
for (const p of [...Object.values(roots), ...Object.values(otherRoots)]) mkdirSync(p, { recursive: true });
maskPaths("/scratch/sessions-parity/ts/", "/scratch/sessions-parity/rs/");
const statusOnly = ({ status, type }) => ({ status, type });
const c = "/api/project/proj/chat";

await compareSides(
  "add project",
  "/api/projects",
  "POST",
  { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } },
  { normalize: statusOnly },
);
await compareSides(
  "add second project",
  "/api/projects",
  "POST",
  { ts: { path: otherRoots.ts, name: "other" }, rs: { path: otherRoots.rs, name: "other" } },
  { normalize: statusOnly },
);

function codexTurn(side, project, id, text, timeout = 30000) {
  return new Promise((resolve, reject) => {
    const frames = [];
    let migratedId = id;
    const ws = new WebSocket(
      "ws://127.0.0.1:" + PORTS[side] + "/ws/project/" + project + "/chat/" + id +
      "?providerId=codex&token=" + encodeURIComponent(tokens[side]),
    );
    const timer = setTimeout(() => {
      ws.close();
      reject(Error("codexTurn timeout " + side + " " + frames.map((f) => f.type).join(",")));
    }, timeout);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      frames.push(f);
      if (f.type === "session_migrated" && f.newSessionId) migratedId = f.newSessionId;
      if (f.type === "session_state" && frames.filter((x) => x.type === "session_state").length === 1) {
        ws.send(JSON.stringify({ type: "message", content: text, clientMessageId: crypto.randomUUID() }));
      }
      if (f.type === "done") {
        clearTimeout(timer);
        ws.close();
        resolve({ frames, migratedId });
      }
    };
    ws.onerror = () => {
      clearTimeout(timer);
      reject(Error("codex socket error " + side));
    };
  });
}

const claudeJsonl = (side, id) => {
  const slug = roots[side].replace(/[^a-zA-Z0-9]/g, "-");
  return "/scratch/home/.claude/projects/" + slug + "/" + id + ".jsonl";
};

const otherClaudeJsonl = (side, id) => {
  const slug = otherRoots[side].replace(/[^a-zA-Z0-9]/g, "-");
  return "/scratch/home/.claude/projects/" + slug + "/" + id + ".jsonl";
};

const codexRolloutPaths = (id) => [
  "/scratch/codex/sessions/2026/01/02/rollout-2026-01-02T00-00-00-" + id + ".jsonl",
  "/scratch/home/.codex/sessions/2026/01/02/rollout-2026-01-02T00-00-00-" + id + ".jsonl",
];

// ---- 1. Ghost Claude row (in DB + pinned, .jsonl removed) alongside a live Claude row ----
const liveClaude = {};
const ghostClaude = {};
for (const side of ["ts", "rs"]) {
  const live = await call(side, c + "/sessions", "POST", { providerId: "claude", title: "Live Claude" });
  liveClaude[side] = live.body.data.id;
  await turn(side, "proj", liveClaude[side], "hello live claude");

  const ghost = await call(side, c + "/sessions", "POST", { providerId: "claude", title: "Ghost Claude" });
  ghostClaude[side] = ghost.body.data.id;
  await turn(side, "proj", ghostClaude[side], "hello ghost claude");
  await call(side, c + "/sessions/" + ghostClaude[side] + "/pin", "PUT");
  check("ghost claude jsonl existed before unlink (" + side + ")", existsSync(claudeJsonl(side, ghostClaude[side])), claudeJsonl(side, ghostClaude[side]));
  rmSync(claudeJsonl(side, ghostClaude[side]));
}

// ---- 2. Migrated Codex row with an orig title in session_titles ----
const codexOrig = {};
const codexOrigLive = {};
for (const side of ["ts", "rs"]) {
  const created = await call(side, c + "/sessions", "POST", { providerId: "codex", title: "New Chat" });
  codexOrig[side] = created.body.data.id;
  const ren = await call(side, c + "/sessions/" + codexOrig[side], "PATCH", { title: "Stale Orig Title" });
  check("pre-migration codex orig PATCH succeeds (" + side + ")", ren.status === 200, ren);
  const res = await codexTurn(side, "proj", codexOrig[side], "assistant lifecycle fixture");
  codexOrigLive[side] = res.migratedId;
  check("codex orig session migrated (" + side + ")", codexOrigLive[side] !== codexOrig[side], { orig: codexOrig[side], live: codexOrigLive[side] });
}

// ---- 3. Codex row with NULL / empty title + a ghost Codex row ----
const codexNullLive = {};
const codexGhostLive = {};
for (const side of ["ts", "rs"]) {
  const created = await call(side, c + "/sessions", "POST", { providerId: "codex" });
  const res = await codexTurn(side, "proj", created.body.data.id, "assistant lifecycle fixture");
  codexNullLive[side] = res.migratedId;
  // Overwrite rollout prompt with shared-context + real prompt (still zero row in session_titles)
  const metaLine = JSON.stringify({
    type: "session_meta",
    timestamp: "2026-01-02T00:00:00Z",
    payload: { id: codexNullLive[side], cwd: roots[side], timestamp: "2026-01-02T00:00:00Z" },
  }) + "\n";
  const msgLine = JSON.stringify({
    type: "event_msg",
    timestamp: "2026-01-02T00:00:01Z",
    payload: {
      type: "user_message",
      message: "<ppm-shared-context>\nproject rules\n</ppm-shared-context>\n\nCodex Prompt Without DB Title",
    },
  }) + "\n";
  for (const rp of codexRolloutPaths(codexNullLive[side])) writeFileSync(rp, metaLine + msgLine);

  const ghostCreated = await call(side, c + "/sessions", "POST", { providerId: "codex" });
  const ghostRes = await codexTurn(side, "proj", ghostCreated.body.data.id, "assistant lifecycle fixture");
  codexGhostLive[side] = ghostRes.migratedId;
  for (const rp of codexRolloutPaths(codexGhostLive[side])) rmSync(rp, { force: true });
}

// ---- 4. Antigravity disk-only parent + spawned subagent + conversation_summaries.db workspace mismatch ----
const agDisk = {
  ts: "11111111-aaaa-4aaa-8aaa-111111111111",
  rs: "22222222-aaaa-4aaa-8aaa-222222222222",
};
const agSub = {
  ts: "33333333-bbbb-4bbb-8bbb-333333333333",
  rs: "44444444-bbbb-4bbb-8bbb-444444444444",
};
const agOtherWs = {
  ts: "55555555-cccc-4ccc-8ccc-555555555555",
  rs: "66666666-cccc-4ccc-8ccc-666666666666",
};
const summariesDb = new Database("/scratch/home/.gemini/antigravity/conversation_summaries.db");
summariesDb.exec(
  "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
);
for (const side of ["ts", "rs"]) {
  // Parent Antigravity session spawns agSub via invoke_subagent
  const parentLogs = join("/scratch/home/.gemini/antigravity/brain", agDisk[side], ".system_generated", "logs");
  mkdirSync(parentLogs, { recursive: true });
  const parentSteps = [
    JSON.stringify({
      step_index: 0,
      created_at: "2026-01-03T00:00:00.000Z",
      type: "USER_INPUT",
      content:
        "Command Working Directory: " + roots[side] + "\n" +
        "<USER_REQUEST>\n<ppm-shared-context>\nignored ag ctx\n</ppm-shared-context>\n\nDisk Only Antigravity Title\n</USER_REQUEST>",
    }),
    JSON.stringify({
      step_index: 1,
      type: "PLANNER_RESPONSE",
      tool_calls: [{ name: "invoke_subagent", id: "sub-call-1" }],
    }),
    JSON.stringify({
      step_index: 2,
      type: "GENERIC",
      source: "MODEL",
      content: "Launched subagent conversationId: " + agSub[side],
    }),
  ].join("\n") + "\n";
  writeFileSync(join(parentLogs, "transcript.jsonl"), parentSteps);

  // Spawned subagent transcript in same project (no parent_conversation_id in summaries DB -> must be hidden by transcript scan!)
  const subLogs = join("/scratch/home/.gemini/antigravity/brain", agSub[side], ".system_generated", "logs");
  mkdirSync(subLogs, { recursive: true });
  writeFileSync(
    join(subLogs, "transcript.jsonl"),
    JSON.stringify({
      step_index: 0,
      created_at: "2026-01-03T00:00:05.000Z",
      type: "USER_INPUT",
      content: "Command Working Directory: " + roots[side] + "\n<USER_REQUEST>\nSpawned Subagent Hidden\n</USER_REQUEST>",
    }) + "\n",
  );

  // Workspace-attributed Antigravity session: transcript mentions roots[side] but conversation_summaries.db assigns it to otherRoots[side]
  const otherLogs = join("/scratch/home/.gemini/antigravity/brain", agOtherWs[side], ".system_generated", "logs");
  mkdirSync(otherLogs, { recursive: true });
  writeFileSync(
    join(otherLogs, "transcript.jsonl"),
    JSON.stringify({
      step_index: 0,
      created_at: "2026-01-03T00:01:00.000Z",
      type: "USER_INPUT",
      content: "Command Working Directory: " + roots[side] + "\n<USER_REQUEST>\nOther Project Antigravity\n</USER_REQUEST>",
    }) + "\n",
  );
  summariesDb
    .query("INSERT OR REPLACE INTO conversation_summaries VALUES (?, ?, '', 0)")
    .run(agOtherWs[side], JSON.stringify(["file://" + otherRoots[side]]));
}
summariesDb.close();

// ---- 4b. Disk-only Claude CLI sessions (plain, /mcp command, command+prompt, intra-projects symlink) + non-UUID agent file ----
const claudeDisk = {
  ts: "77777777-dddd-4ddd-8ddd-777777777777",
  rs: "88888888-dddd-4ddd-8ddd-888888888888",
};
const claudeDiskMcp = {
  ts: "77777777-eeee-4eee-8eee-777777777771",
  rs: "88888888-eeee-4eee-8eee-888888888881",
};
const claudeDiskCmdPrompt = {
  ts: "77777777-eeee-4eee-8eee-777777777772",
  rs: "88888888-eeee-4eee-8eee-888888888882",
};
const claudeMovedSymlink = {
  ts: "77777777-ffff-4fff-8fff-777777777773",
  rs: "88888888-ffff-4fff-8fff-888888888883",
};
for (const side of ["ts", "rs"]) {
  const cpath = claudeJsonl(side, claudeDisk[side]);
  writeFileSync(
    cpath,
    JSON.stringify({
      type: "user",
      sessionId: claudeDisk[side],
      uuid: "u-disk-1",
      cwd: roots[side],
      timestamp: "2026-01-04T00:00:00.000Z",
      message: { role: "user", content: "Disk Only Claude CLI Session" },
    }) + "\n",
  );
  // Matches live UnlockEd/thangho98 `/mcp` CLI transcripts: caveat + <command-name>/mcp</command-name> + stdout
  writeFileSync(
    claudeJsonl(side, claudeDiskMcp[side]),
    [
      JSON.stringify({
        type: "user",
        sessionId: claudeDiskMcp[side],
        uuid: "u-mcp-1",
        cwd: roots[side],
        timestamp: "2026-01-04T00:00:02.000Z",
        message: { role: "user", content: "<local-command-caveat>Command run directly in Claude Code.</local-command-caveat>" },
      }),
      JSON.stringify({
        type: "user",
        sessionId: claudeDiskMcp[side],
        uuid: "u-mcp-2",
        cwd: roots[side],
        timestamp: "2026-01-04T00:00:03.000Z",
        message: { role: "user", content: "<command-name>/mcp</command-name>\n            <command-message>mcp</command-message>\n            <command-args></command-args>" },
      }),
      JSON.stringify({
        type: "user",
        sessionId: claudeDiskMcp[side],
        uuid: "u-mcp-3",
        cwd: roots[side],
        timestamp: "2026-01-04T00:00:04.000Z",
        message: { role: "user", content: "<local-command-stdout>Signed in and connected.</local-command-stdout>" },
      }),
    ].join("\n") + "\n",
  );
  // Leading slash command followed by real user prompt -> real prompt wins on both TS & Rust
  writeFileSync(
    claudeJsonl(side, claudeDiskCmdPrompt[side]),
    [
      JSON.stringify({
        type: "user",
        sessionId: claudeDiskCmdPrompt[side],
        uuid: "u-cmd-1",
        cwd: roots[side],
        timestamp: "2026-01-04T00:00:05.000Z",
        message: { role: "user", content: "<command-name>/recap</command-name>" },
      }),
      JSON.stringify({
        type: "user",
        sessionId: claudeDiskCmdPrompt[side],
        uuid: "u-cmd-2",
        cwd: roots[side],
        timestamp: "2026-01-04T00:00:06.000Z",
        message: { role: "user", content: "Actual Prompt After Command" },
      }),
    ].join("\n") + "\n",
  );
  // Moved chat symlink inside ~/.claude/projects/ (matches live thangho98 -> vgo symlinked transcript)
  const otherTarget = otherClaudeJsonl(side, claudeMovedSymlink[side]);
  mkdirSync(otherTarget.slice(0, otherTarget.lastIndexOf("/")), { recursive: true });
  writeFileSync(
    otherTarget,
    JSON.stringify({
      type: "user",
      sessionId: claudeMovedSymlink[side],
      uuid: "u-sym-1",
      cwd: otherRoots[side],
      timestamp: "2026-01-04T00:00:07.000Z",
      message: { role: "user", content: "Moved Symlink Claude Chat" },
    }) + "\n",
  );
  symlinkSync(otherTarget, claudeJsonl(side, claudeMovedSymlink[side]));
  writeFileSync(
    claudeJsonl(side, "agent-nonuuid"),
    JSON.stringify({
      type: "user",
      isSidechain: true,
      sessionId: "agent-nonuuid",
      uuid: "u-agent-1",
      cwd: roots[side],
      timestamp: "2026-01-04T00:00:01.000Z",
      message: { role: "user", content: "Agent File Ignored" },
    }) + "\n",
  );
}

// ---- 5. Shared-context title on session_titles ----
await compareIds(
  "rename live claude with shared-context wrapper",
  liveClaude,
  (id) => c + "/sessions/" + id,
  "PATCH",
  { title: "<ppm-shared-context>\nsecret context\n</ppm-shared-context>\n\nReal Title" },
  { normalize: statusOnly },
);

// ---- Paired list verification (NO providerId filter!) ----
const normList = (side) => ({ status, body }) => {
  const idMap = new Map([
    [liveClaude[side], "LIVE_CLAUDE"],
    [ghostClaude[side], "GHOST_CLAUDE"],
    [codexOrig[side], "CODEX_ORIG_ID"],
    [codexOrigLive[side], "CODEX_ORIG_LIVE"],
    [codexNullLive[side], "CODEX_NULL_LIVE"],
    [codexGhostLive[side], "CODEX_GHOST_LIVE"],
    [agDisk[side], "AG_DISK"],
    [agSub[side], "AG_SUB"],
    [agOtherWs[side], "AG_OTHER_WS"],
    [claudeDisk[side], "CLAUDE_DISK"],
    [claudeDiskMcp[side], "CLAUDE_DISK_MCP"],
    [claudeDiskCmdPrompt[side], "CLAUDE_DISK_CMD_PROMPT"],
    [claudeMovedSymlink[side], "CLAUDE_MOVED_SYMLINK"],
  ]);
  const rows = (body?.data?.sessions ?? [])
    .map((s) => ({
      id: idMap.get(s.id) ?? s.id,
      providerId: s.providerId,
      title: s.title,
      pinned: Boolean(s.pinned),
    }))
    .sort((a, b) => a.id.localeCompare(b.id));
  return { status, rows };
};

const [tsAll, rsAll] = [await call("ts", c + "/sessions?limit=200"), await call("rs", c + "/sessions?limit=200")];
const tsNorm = normList("ts")(tsAll);
const rsNorm = normList("rs")(rsAll);
check("unfiltered GET /chat/sessions matches TS == Rust", JSON.stringify(tsNorm) === JSON.stringify(rsNorm), { ts: tsNorm, rs: rsNorm });

const expectedRows = [
  { id: "AG_DISK", providerId: "antigravity", title: "Disk Only Antigravity Title", pinned: false },
  { id: "CLAUDE_DISK", providerId: "claude", title: "Disk Only Claude CLI Session", pinned: false },
  { id: "CLAUDE_DISK_CMD_PROMPT", providerId: "claude", title: "Actual Prompt After Command", pinned: false },
  { id: "CLAUDE_DISK_MCP", providerId: "claude", title: "/mcp", pinned: false },
  { id: "CLAUDE_MOVED_SYMLINK", providerId: "claude", title: "Moved Symlink Claude Chat", pinned: false },
  { id: "CODEX_NULL_LIVE", providerId: "codex", title: "Codex Prompt Without DB Title", pinned: false },
  { id: "CODEX_ORIG_LIVE", providerId: "codex", title: "assistant lifecycle fixture", pinned: false },
  { id: "LIVE_CLAUDE", providerId: "claude", title: "Real Title", pinned: false },
];
check("unfiltered list contains exact 8 expected sessions (ghosts/subagents/other-ws/non-uuid hidden, disk-only Claude /mcp + cmd+prompt + intra-projects symlink & AG included)", JSON.stringify(rsNorm.rows) === JSON.stringify(expectedRows), { expected: expectedRows, actual: rsNorm.rows });

// Verify other project lists AG_OTHER_WS and CLAUDE_MOVED_SYMLINK identically on both TS and Rust
const [tsOther, rsOther] = [await call("ts", "/api/project/other/chat/sessions?limit=200"), await call("rs", "/api/project/other/chat/sessions?limit=200")];
check("other project lists conversation_summaries.db attributed Antigravity session and moved Claude target identically on TS == Rust", JSON.stringify(normList("ts")(tsOther)) === JSON.stringify(normList("rs")(rsOther)) && normList("rs")(rsOther).rows.map((r) => r.id).join(",") === "AG_OTHER_WS,CLAUDE_MOVED_SYMLINK", { ts: normList("ts")(tsOther), rs: normList("rs")(rsOther) });

// Verify ?q= searches stripped title, NOT stripped shared-context wrapper
const [tsQHit, rsQHit] = [await call("ts", c + "/sessions?q=Real"), await call("rs", c + "/sessions?q=Real")];
check("?q=Real finds stripped shared-context title on both", JSON.stringify(normList("ts")(tsQHit)) === JSON.stringify(normList("rs")(rsQHit)) && normList("rs")(rsQHit).rows.length === 1, { ts: normList("ts")(tsQHit), rs: normList("rs")(rsQHit) });

const [tsQMiss, rsQMiss] = [await call("ts", c + "/sessions?q=secret"), await call("rs", c + "/sessions?q=secret")];
check("?q=secret does not match stripped shared-context wrapper on both", JSON.stringify(normList("ts")(tsQMiss)) === JSON.stringify(normList("rs")(rsQMiss)) && normList("rs")(rsQMiss).rows.length === 0, { ts: normList("ts")(tsQMiss), rs: normList("rs")(rsQMiss) });

// Verify ECMAScript whitespace parity: U+FEFF (BOM) IS stripped, U+0085 (NEL) is NOT
await compareIds(
  "rename live claude with leading BOM + shared-context wrapper",
  liveClaude,
  (id) => c + "/sessions/" + id,
  "PATCH",
  { title: "\uFEFF<ppm-shared-context>\nbomsecret\n</ppm-shared-context>\uFEFFBOM Real Title\uFEFF" },
  { normalize: statusOnly },
);
const [tsBom, rsBom] = [await call("ts", c + "/sessions?providerId=claude"), await call("rs", c + "/sessions?providerId=claude")];
check("leading BOM U+FEFF strips shared-context identically on TS == Rust", JSON.stringify(normList("ts")(tsBom)) === JSON.stringify(normList("rs")(rsBom)) && normList("rs")(rsBom).rows.find((r) => r.id === "LIVE_CLAUDE")?.title === "BOM Real Title", { ts: normList("ts")(tsBom), rs: normList("rs")(rsBom) });

const [tsBomMiss, rsBomMiss] = [await call("ts", c + "/sessions?q=bomsecret"), await call("rs", c + "/sessions?q=bomsecret")];
check("?q=bomsecret does not match BOM-prefixed stripped context on both", JSON.stringify(normList("ts")(tsBomMiss)) === JSON.stringify(normList("rs")(rsBomMiss)) && normList("rs")(rsBomMiss).rows.length === 0, { ts: normList("ts")(tsBomMiss), rs: normList("rs")(rsBomMiss) });

await compareIds(
  "rename live claude with leading NEL U+0085 before shared-context",
  liveClaude,
  (id) => c + "/sessions/" + id,
  "PATCH",
  { title: "\u0085<ppm-shared-context>nelsecret</ppm-shared-context> Keep NEL" },
  { normalize: statusOnly },
);
const [tsNel, rsNel] = [await call("ts", c + "/sessions?providerId=claude"), await call("rs", c + "/sessions?providerId=claude")];
check("leading NEL U+0085 does NOT strip shared-context on TS == Rust", JSON.stringify(normList("ts")(tsNel)) === JSON.stringify(normList("rs")(rsNel)) && normList("rs")(rsNel).rows.find((r) => r.id === "LIVE_CLAUDE")?.title === "\u0085<ppm-shared-context>nelsecret</ppm-shared-context> Keep NEL", { ts: normList("ts")(tsNel), rs: normList("rs")(rsNel) });

finish("basic-sessions-parity");
