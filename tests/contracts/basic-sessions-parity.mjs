// Paired TS == Rust fixture for p15-sessions-parity:
// 1. Ghost Claude row (in DB + pinned, .jsonl removed on disk) -> hidden on both
// 2. Migrated Codex row with an orig title in session_titles -> orig title ignored; rollout prompt shown
// 3. Codex row with NULL / empty session_titles -> rollout prompt shown, not "New Chat" (plus ghost Codex hidden)
// 4. Antigravity disk-only session with no providerId filter -> listed on both
// 5. Shared-context title (<ppm-shared-context>...</ppm-shared-context>\n\nReal Title) -> stripped on both
import { mkdirSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { PORTS, tokens, compare, compareIds, compareSides, call, check, finish, turn, maskPaths } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/sessions-parity/ts/proj", rs: "/scratch/sessions-parity/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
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

// ---- 4. Antigravity disk-only session (no DB row, no providerId filter) ----
const agDisk = {
  ts: "agdiskts-1111-4111-8111-111111111111",
  rs: "agdiskrs-1111-4111-8111-111111111111",
};
for (const side of ["ts", "rs"]) {
  const logsDir = join("/scratch/home/.gemini/antigravity/brain", agDisk[side], ".system_generated", "logs");
  mkdirSync(logsDir, { recursive: true });
  const step = JSON.stringify({
    step_index: 0,
    created_at: "2026-01-03T00:00:00.000Z",
    type: "USER_INPUT",
    content:
      "Command Working Directory: " + roots[side] + "\n" +
      "<USER_REQUEST>\n<ppm-shared-context>\nignored ag ctx\n</ppm-shared-context>\n\nDisk Only Antigravity Title\n</USER_REQUEST>",
  }) + "\n";
  writeFileSync(join(logsDir, "transcript.jsonl"), step);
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
  { id: "CODEX_NULL_LIVE", providerId: "codex", title: "Codex Prompt Without DB Title", pinned: false },
  { id: "CODEX_ORIG_LIVE", providerId: "codex", title: "assistant lifecycle fixture", pinned: false },
  { id: "LIVE_CLAUDE", providerId: "claude", title: "Real Title", pinned: false },
];
check("unfiltered list contains exact 4 expected sessions (ghosts hidden, orig title ignored, shared-context stripped, AG disk-only included)", JSON.stringify(rsNorm.rows) === JSON.stringify(expectedRows), { expected: expectedRows, actual: rsNorm.rows });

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
check("leading BOM U+FEFF strips shared-context identically on TS == Rust", JSON.stringify(normList("ts")(tsBom)) === JSON.stringify(normList("rs")(rsBom)) && normList("rs")(rsBom).rows[0]?.title === "BOM Real Title", { ts: normList("ts")(tsBom), rs: normList("rs")(rsBom) });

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
check("leading NEL U+0085 does NOT strip shared-context on TS == Rust", JSON.stringify(normList("ts")(tsNel)) === JSON.stringify(normList("rs")(rsNel)) && normList("rs")(rsNel).rows[0]?.title === "\u0085<ppm-shared-context>nelsecret</ppm-shared-context> Keep NEL", { ts: normList("ts")(tsNel), rs: normList("rs")(rsNel) });

finish("basic-sessions-parity");
