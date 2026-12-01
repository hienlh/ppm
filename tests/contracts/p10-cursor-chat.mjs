import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { closeSync, existsSync, ftruncateSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { call, compare, compareIds, finish, HOMES, maskPaths, PORTS, tokens } from "/contracts/basic-lib.mjs";

maskPaths(HOMES.ts, HOMES.rs);

const restartStateFile = "/scratch/cursor-restart-state.json";
const projPath = "/scratch/cur-chat-proj";

function openChatWs(side, sessionId) {
  const url = `ws://127.0.0.1:${PORTS[side]}/ws/project/cur-chat/chat/${sessionId}?providerId=cursor&token=${encodeURIComponent(tokens[side])}`;
  return new WebSocket(url);
}

async function waitSessionState(ws, label) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label}: session_state timeout`)), 15000);
    const onMsg = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_state") {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        resolve(f);
      }
    };
    ws.addEventListener("message", onMsg);
    ws.addEventListener("error", () => {
      clearTimeout(timer);
      reject(new Error(`${label}: ws error`));
    }, { once: true });
  });
}

async function runTurn(ws, payload, { label } = {}) {
  const frames = [];
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error(`${label}: turn timeout, frames=${JSON.stringify(frames.map((f) => f.type === "phase_changed" ? `phase:${f.phase}` : f.type))}`));
    }, 20000);
    const onMsg = (e) => {
      try {
        const f = JSON.parse(e.data);
        frames.push(f);
        if (f.type === "done") {
          clearTimeout(timer);
          ws.removeEventListener("message", onMsg);
          resolve(frames);
        }
      } catch (err) {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        reject(err);
      }
    };
    ws.addEventListener("message", onMsg);
    ws.send(JSON.stringify({ type: "message", clientMessageId: crypto.randomUUID(), ...payload }));
  });
}

// ── Boot 2: verify post-restart history readback and --resume=<sid> ──
if (process.env.RESTARTED === "1") {
  const saved = JSON.parse(readFileSync(restartStateFile, "utf-8"));
  const migratedIds = saved.migratedIds;

  await compareIds(
    "post-restart cursor history from store.db matches TS == Rust",
    migratedIds,
    (id) => `/api/project/cur-chat/chat/sessions/${id}/messages?providerId=cursor`,
    "GET",
    undefined,
    {
      expectStatus: 200,
      normalize(res) {
        const out = structuredClone(res);
        for (const m of out.body?.data?.messages ?? []) {
          delete m.timestamp;
          delete m.turnId;
        }
        return out;
      },
    },
  );

  for (const side of ["ts", "rs"]) {
    const ws = openChatWs(side, migratedIds[side]);
    await waitSessionState(ws, `${side} post-restart resume`);
    const frames = await runTurn(ws, { content: "AFTER_RESTART", permissionMode: "default" }, { label: `${side} AFTER_RESTART` });
    ws.close();
    const text = frames.filter((f) => f.type === "text").map((f) => f.content).join("");
    assert.equal(
      text,
      `Cursor reply resume=true sid=${migratedIds[side]} model=none force=false prompt=AFTER_RESTART`,
      `${side}: post-restart resume mismatch`,
    );
    assert.equal(frames.find((f) => f.type === "done")?.resultSubtype, "success");
    console.log(`PASS ${side} post-restart --resume=${migratedIds[side]}`);
  }

  finish("p10-cursor-chat (restarted)");
  process.exit(0);
}

// ── Boot 1 ──
mkdirSync(projPath, { recursive: true });
await compare("register project for cursor chat", "/api/projects", "POST", {
  name: "cur-chat",
  path: projPath,
}, { normalize: (r) => r.status });

// 1. Registration, settings, models, effort-status, capability rejection
await compare("cursor provider appears in /chat/providers", "/api/project/cur-chat/chat/providers", "GET", undefined, {
  expectStatus: 200,
  normalize(res) {
    const cur = res.body?.data?.find?.((p) => p.id === "cursor");
    assert.ok(cur, `cursor provider missing: ${JSON.stringify(res.body)}`);
    return { status: res.status, cur };
  },
});

await compare("settings/ai exposes default cursor provider config", "/api/settings/ai", "GET", undefined, {
  expectStatus: 200,
  normalize(res) {
    assert.ok(res.body?.data?.providers?.cursor, `missing providers.cursor: ${JSON.stringify(res.body)}`);
    return { status: res.status, cursor: res.body.data.providers.cursor };
  },
});

await compare("project cursor models parsed from cursor-agent --list-models", "/api/project/cur-chat/chat/providers/cursor/models", "GET", undefined, {
  expectStatus: 200,
  normalize(res) {
    assert.equal(res.body?.data?.length, 3);
    return res;
  },
});

await compare("settings cursor models parsed from cursor-agent --list-models", "/api/settings/ai/providers/cursor/models", "GET", undefined, {
  expectStatus: 200,
});

await compare("cursor effort-status returns null", "/api/settings/ai/providers/cursor/effort-status", "GET", undefined, {
  expectStatus: 200,
});

await compare(
  "cursor rejects design session creation",
  "/api/project/cur-chat/chat/sessions",
  "POST",
  { providerId: "cursor", title: "Design", designSlug: "d1" },
  { expectStatus: 400 },
);

// Configure a model for cursor in Settings -> AI
await compare(
  "configure cursor model in settings/ai",
  "/api/settings/ai",
  "PUT",
  { providers: { cursor: { type: "cli", cli_command: "cursor-agent", model: "sonnet-4.5", permission_mode: "bypassPermissions" } } },
  { expectStatus: 200, normalize: (r) => r.status },
);

// 2. Create Cursor session and run Turn 1 (new + model + -f + thinking + ApplyPatch->Edit + migration) + Turn 2 (resume)
const [sessTs, sessRs] = await compare(
  "create cursor session",
  "/api/project/cur-chat/chat/sessions",
  "POST",
  { providerId: "cursor", title: "Cursor Chat" },
  {
    expectStatus: 201,
    normalize(res) {
      const out = structuredClone(res);
      if (out.body?.data?.id) out.body.data.id = "SESSION_ID";
      if (out.body?.data?.createdAt) out.body.data.createdAt = "CREATED_AT";
      return out;
    },
  },
);
const initialIds = { ts: sessTs.body.data.id, rs: sessRs.body.data.id };
const migratedIds = {};

const SPEC_TOOLS = [
  "spec_create",
  "spec_open_design",
  "spec_run_sessions",
  "spec_status",
  "spec_submit",
  "suite_check",
  "task_done",
  "task_green",
  "task_red",
  "task_start",
];

const specOnReplies = {};
for (const side of ["ts", "rs"]) {
  const ws = openChatWs(side, initialIds[side]);
  await waitSessionState(ws, `${side} initial`);

  // Turn 1: HELLO
  const t1 = await runTurn(ws, { content: "HELLO", permissionMode: "bypassPermissions" }, { label: `${side} HELLO` });
  const mig = t1.find((f) => f.type === "session_migrated");
  assert.ok(mig?.newSessionId, `${side}: expected session_migrated`);
  assert.notEqual(mig.newSessionId, initialIds[side]);
  migratedIds[side] = mig.newSessionId;

  assert.equal(t1.filter((f) => f.type === "thinking").map((f) => f.content).join(""), "cursor thinking");
  const tc = t1.find((f) => f.type === "tool_use");
  assert.ok(tc, `${side}: expected tool_use`);
  assert.equal(tc.tool, "Edit", `${side}: ApplyPatch must map to Edit`);
  assert.equal(tc.toolUseId, "cur-tc-1");
  assert.deepEqual(tc.input, { file: "a.txt" });
  assert.equal(
    t1.filter((f) => f.type === "text").map((f) => f.content).join(""),
    "Cursor reply resume=false model=sonnet-4.5 force=true prompt=HELLO",
  );
  assert.equal(t1.find((f) => f.type === "done")?.resultSubtype, "success");
  console.log(`PASS ${side} Turn 1 (migration + thinking + ApplyPatch->Edit + model + -f)`);

  // Turn 2: FOLLOWUP (must pass --resume=<sid>, omit --model, omit -f under default mode)
  const t2 = await runTurn(ws, { content: "FOLLOWUP", permissionMode: "default" }, { label: `${side} FOLLOWUP` });
  assert.equal(
    t2.filter((f) => f.type === "text").map((f) => f.content).join(""),
    `Cursor reply resume=true sid=${migratedIds[side]} model=none force=false prompt=FOLLOWUP`,
  );
  assert.equal(t2.find((f) => f.type === "done")?.resultSubtype, "success");
  console.log(`PASS ${side} Turn 2 (--resume + default mode without -f)`);

  // Turn 3: PROBE_SPEC (verifies PPM_SPEC_URL + PPM_SPEC_TOKEN work against /api/specs-mcp)
  const t3 = await runTurn(ws, { content: "PROBE_SPEC", permissionMode: "default" }, { label: `${side} PROBE_SPEC` });
  specOnReplies[side] = t3.filter((f) => f.type === "text").map((f) => f.content).join("");
  ws.close();
}

assert.equal(specOnReplies.rs, specOnReplies.ts, `cursor spec env probe mismatch: ts=${specOnReplies.ts} rs=${specOnReplies.rs}`);
assert.equal(specOnReplies.rs, `SPEC_ENV:PRESENT:200:${SPEC_TOOLS.join(",")}`);
console.log(`PASS paired cursor spec CLI env (PPM_SPEC_URL + PPM_SPEC_TOKEN -> 200 + 10 tools)`);

// 3. Spec capability opt-out: disabling all spec tools omits PPM_SPEC_URL/PPM_SPEC_TOKEN
const optOutTools = Object.fromEntries(SPEC_TOOLS.map((t) => [t, false]));
await compare("opt out all spec tools for cursor", "/api/settings/ai", "PUT", { ppm_tools: optOutTools }, { expectStatus: 200, normalize: (r) => r.status });
const specOffReplies = {};
for (const side of ["ts", "rs"]) {
  const created = await call(side, "/api/project/cur-chat/chat/sessions", "POST", { providerId: "cursor", title: "Spec OptOut" });
  assert.equal(created.status, 201);
  const ws = openChatWs(side, created.body.data.id);
  await waitSessionState(ws, `${side} optout`);
  const frames = await runTurn(ws, { content: "PROBE_SPEC", permissionMode: "default" }, { label: `${side} PROBE_SPEC optout` });
  specOffReplies[side] = frames.filter((f) => f.type === "text").map((f) => f.content).join("");
  ws.close();
}
assert.equal(specOffReplies.rs, "SPEC_ENV:ABSENT");
assert.equal(specOffReplies.ts, "SPEC_ENV:ABSENT");
console.log(`PASS paired cursor spec CLI opt-out (PPM_SPEC_URL/TOKEN absent)`);
await compare("restore spec tools", "/api/settings/ai", "PUT", { ppm_tools: Object.fromEntries(SPEC_TOOLS.map((t) => [t, true])) }, { expectStatus: 200, normalize: (r) => r.status });

// 4. Failure paths: non-zero exit + invalid permission mode (Rust) + cancellation
for (const side of ["ts", "rs"]) {
  const created = await call(side, "/api/project/cur-chat/chat/sessions", "POST", { providerId: "cursor", title: "Failure Path" });
  assert.equal(created.status, 201);
  const ws = openChatWs(side, created.body.data.id);
  await waitSessionState(ws, `${side} fail`);
  const frames = await runTurn(ws, { content: "FAIL_NONZERO", permissionMode: "default" }, { label: `${side} FAIL_NONZERO` });
  assert.equal(frames.filter((f) => f.type === "text").map((f) => f.content).join(""), "before fail");
  assert.equal(frames.find((f) => f.type === "done")?.resultSubtype, "error_during_execution");
  ws.close();
  console.log(`PASS ${side} non-zero exit returns resultSubtype=error_during_execution`);
}

// Rust rejects invalid explicit permissionMode before spawning cursor-agent
{
  const created = await call("rs", "/api/project/cur-chat/chat/sessions", "POST", { providerId: "cursor", title: "Bad Mode" });
  assert.equal(created.status, 201);
  const ws = openChatWs("rs", created.body.data.id);
  await waitSessionState(ws, "rs bad mode");
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("rs invalid permission mode not rejected")), 5000);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "turn_started") { clearTimeout(timer); reject(new Error("invalid turn started")); }
      if (f.type === "error") {
        assert.equal(f.message, "Invalid permission mode");
        clearTimeout(timer);
        resolve();
      }
    };
    ws.send(JSON.stringify({ type: "message", content: "HELLO", permissionMode: "invalid-fixture", clientMessageId: crypto.randomUUID() }));
  });
  ws.close();
  console.log(`PASS rs rejects invalid explicit permission mode before cursor-agent spawns`);
}

// Cancellation via WS cancel -> SIGTERM delivered to cursor-agent
rmSync("/scratch/cursor-cancel.log", { force: true });
for (const side of ["ts", "rs"]) {
  const created = await call(side, "/api/project/cur-chat/chat/sessions", "POST", { providerId: "cursor", title: "Cancel Cursor" });
  assert.equal(created.status, 201);
  const ws = openChatWs(side, created.body.data.id);
  await waitSessionState(ws, `${side} cancel`);
  let cancelSent = false;
  let cancelSid = created.body.data.id;
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${side} cursor cancel timeout`)), 15000);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_migrated") cancelSid = f.newSessionId;
      if (!cancelSent && f.type === "text" && f.content.includes("working")) {
        cancelSent = true;
        ws.send(JSON.stringify({ type: "cancel" }));
      }
      if (cancelSent && (f.type === "done" || (f.type === "phase_changed" && f.phase === "idle"))) {
        clearTimeout(timer);
        resolve();
      }
    };
    ws.send(JSON.stringify({ type: "message", content: "SLOW_CANCEL", permissionMode: "default", clientMessageId: crypto.randomUUID() }));
  });
  ws.close();
  for (let i = 0; i < 40; i++) {
    if (existsSync("/scratch/cursor-cancel.log") && readFileSync("/scratch/cursor-cancel.log", "utf-8").includes(`CANCELLED:${cancelSid}`)) break;
    await Bun.sleep(25);
  }
  const log = existsSync("/scratch/cursor-cancel.log") ? readFileSync("/scratch/cursor-cancel.log", "utf-8") : "";
  assert.ok(log.includes(`CANCELLED:${cancelSid}`), `${side}: expected CANCELLED:${cancelSid} in ${JSON.stringify(log)}`);
  console.log(`PASS ${side} cursor cancel terminated child`);
}

// 5. History & session listing + 200 MiB store.db 413 bound on Rust
await compareIds(
  "cursor SQLite DAG history matches TS == Rust",
  migratedIds,
  (id) => `/api/project/cur-chat/chat/sessions/${id}/messages?providerId=cursor`,
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize(res) {
      const out = structuredClone(res);
      const msgs = out.body?.data?.messages ?? [];
      assert.equal(msgs.length, 6, `expected 6 history messages (3 turns), got ${msgs.length}`);
      for (const m of msgs) {
        delete m.timestamp;
        delete m.turnId;
      }
      return out;
    },
  },
);

await compareIds(
  "cursor sessions list includes migrated session",
  migratedIds,
  () => "/api/project/cur-chat/chat/sessions?providerId=cursor",
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize(res) {
      const list = res.body?.data?.sessions ?? [];
      const found = list.find((s) => s.id === "ID");
      assert.ok(found, `migrated cursor session missing from list: ${JSON.stringify(list)}`);
      return { status: res.status, id: found.id, providerId: found.providerId };
    },
  },
);

// 6. Shared-context stripping parity (TS == Rust): literal inline markers, real leading header, incomplete header
{
  const ctxSid = "dddddddd-1111-2222-3333-444444444444";
  const ctxDir = join("/scratch/home/.cursor/chats/00000000000000000000000000000001", ctxSid);
  mkdirSync(ctxDir, { recursive: true });
  const ctxDbPath = join(ctxDir, "store.db");
  const db = new Database(ctxDbPath);
  db.exec("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE blobs (id TEXT, data BLOB);");
  const metaHex = Buffer.from(JSON.stringify({ name: "Shared Context Cases", createdAt: 1764590400000 })).toString("hex");
  db.query("INSERT INTO meta(key, value) VALUES ('0', ?)").run(metaHex);
  const inlineMsg = "  HELLO literal <ppm-shared-context>example</ppm-shared-context> tag  ";
  const realHeaderMsg = "<ppm-shared-context>\nproject rules\n</ppm-shared-context>\n\n  real message body  ";
  const incompleteHeaderMsg = "<ppm-shared-context>\nincomplete header without closing tag";
  db.query("INSERT INTO blobs(id, data) VALUES (?, ?)").run("m-inline", Buffer.from(JSON.stringify({ role: "user", content: inlineMsg })));
  db.query("INSERT INTO blobs(id, data) VALUES (?, ?)").run("m-header", Buffer.from(JSON.stringify({ role: "user", content: realHeaderMsg })));
  db.query("INSERT INTO blobs(id, data) VALUES (?, ?)").run("m-incomplete", Buffer.from(JSON.stringify({ role: "user", content: incompleteHeaderMsg })));
  db.query("INSERT INTO blobs(id, data) VALUES (?, ?)").run("m-reply", Buffer.from(JSON.stringify({ role: "assistant", content: "ack" })));
  db.close();
  try {
    await compare(
      "cursor shared-context stripping matches TS == Rust (inline literal, leading header, incomplete header)",
      `/api/project/cur-chat/chat/sessions/${ctxSid}/messages?providerId=cursor`,
      "GET",
      undefined,
      {
        expectStatus: 200,
        normalize(res) {
          const out = structuredClone(res);
          const msgs = out.body?.data?.messages ?? [];
          assert.equal(msgs.length, 4);
          assert.equal(msgs[0].content, inlineMsg);
          assert.equal(msgs[1].content, "  real message body  ");
          assert.equal(msgs[2].content, "");
          assert.equal(msgs[3].content, "ack");
          for (const m of msgs) {
            delete m.timestamp;
            delete m.turnId;
          }
          return out;
        },
      },
    );
  } finally {
    rmSync(ctxDir, { recursive: true, force: true });
  }
}

// 7. WAL-backed scratch store with oversized metadata (> 64 KiB) + 200 MiB store.db / WAL 413 bounds on Rust
{
  const walMetaSid = "eeeeeeee-1111-2222-3333-444444444444";
  const walMetaDir = join("/scratch/home/.cursor/chats/00000000000000000000000000000002", walMetaSid);
  mkdirSync(walMetaDir, { recursive: true });
  const walMetaDbPath = join(walMetaDir, "store.db");
  const walWriter = new Database(walMetaDbPath);
  walWriter.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE blobs (id TEXT, data BLOB);");
  // Insert a 2 MiB metadata value (far above the 64 KiB cap) remaining uncheckpointed in store.db-wal.
  walWriter.query("INSERT INTO meta(key, value) VALUES ('0', ?)").run("61".repeat(1024 * 1024));
  try {
    const res = await call("rs", "/api/project/cur-chat/chat/sessions?providerId=cursor", "GET");
    assert.equal(res.status, 200);
    const found = (res.body?.data?.sessions ?? []).find((s) => s.id === walMetaSid);
    assert.ok(found, `rs failed to list WAL store with oversized metadata`);
    assert.equal(found.title, "Cursor eeeeeeee", `oversized WAL metadata should fall back to default title`);
    console.log(`PASS rs lists WAL-backed store with 2 MiB metadata safely without materializing it`);
  } finally {
    walWriter.close();
    rmSync(walMetaDir, { recursive: true, force: true });
  }

  // Oversized WAL sidecar (tiny store.db + 60 MiB store.db-wal) -> Rust returns 413 without opening SQLite
  const bigWalSid = "ffffffff-1111-2222-3333-444444444444";
  const bigWalDir = join("/scratch/home/.cursor/chats/00000000000000000000000000000003", bigWalSid);
  mkdirSync(bigWalDir, { recursive: true });
  const bigWalDb = join(bigWalDir, "store.db");
  const wdb = new Database(bigWalDb);
  wdb.exec("PRAGMA journal_mode=WAL; CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE blobs (id TEXT, data BLOB);");
  wdb.close();
  const walPath = bigWalDb + "-wal";
  writeFileSync(walPath, "");
  const wfd = openSync(walPath, "r+");
  ftruncateSync(wfd, 60 * 1024 * 1024);
  closeSync(wfd);
  try {
    const res = await call("rs", `/api/project/cur-chat/chat/sessions/${bigWalSid}/messages?providerId=cursor`, "GET");
    assert.equal(res.status, 413, `rs must return 413 for oversized WAL store, got ${res.status}`);
    console.log(`PASS rs rejects oversized WAL-backed cursor store with 413`);
  } finally {
    rmSync(bigWalDir, { recursive: true, force: true });
  }

  // 200 MiB scratch store.db -> Rust rejects with 413 without loading
  const bigSid = "cccccccc-1111-2222-3333-444444444444";
  const bigDir = join("/scratch/home/.cursor/chats/00000000000000000000000000000000", bigSid);
  mkdirSync(bigDir, { recursive: true });
  const bigDb = join(bigDir, "store.db");
  writeFileSync(bigDb, "");
  const fd = openSync(bigDb, "r+");
  ftruncateSync(fd, 200 * 1024 * 1024);
  closeSync(fd);
  try {
    const res = await call("rs", `/api/project/cur-chat/chat/sessions/${bigSid}/messages?providerId=cursor`, "GET");
    assert.equal(res.status, 413, `rs must return 413 for 200 MiB cursor store.db, got ${res.status}`);
    console.log(`PASS rs rejects 200 MiB cursor store.db with 413`);
  } finally {
    rmSync(bigDir, { recursive: true, force: true });
  }
}

writeFileSync(restartStateFile, JSON.stringify({ migratedIds }));
finish("p10-cursor-chat");
