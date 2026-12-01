import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { call, compare, compareIds, finish, HOMES, maskPaths, PORTS, tokens } from "/contracts/basic-lib.mjs";

maskPaths(HOMES.ts, HOMES.rs);

const projPath = "/scratch/ag-chat-proj";
mkdirSync(projPath, { recursive: true });
await compare("register project for antigravity chat", "/api/projects", "POST", {
  name: "ag-chat",
  path: projPath,
}, { normalize: (r) => r.status });

// 1. Provider registration & capability rejection
await compare("antigravity provider appears in /chat/providers", "/api/project/ag-chat/chat/providers", "GET", undefined, {
  expectStatus: 200,
  normalize(res) {
    const ag = res.body?.data?.find?.((p) => p.id === "antigravity");
    assert.ok(ag, `antigravity provider missing: ${JSON.stringify(res.body)}`);
    return { status: res.status, id: ag.id, name: ag.name };
  },
});

await compare(
  "antigravity rejects design session creation",
  "/api/project/ag-chat/chat/sessions",
  "POST",
  { providerId: "antigravity", title: "Design", designSlug: "d1" },
  { expectStatus: 400 },
);

// 2. Create an Antigravity session on both TS and Rust
const [sessTs, sessRs] = await compare(
  "create antigravity session",
  "/api/project/ag-chat/chat/sessions",
  "POST",
  { providerId: "antigravity", title: "ACP Chat" },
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

function openChatWs(side, sessionId) {
  const url = `ws://127.0.0.1:${PORTS[side]}/ws/project/ag-chat/chat/${sessionId}?providerId=antigravity&token=${encodeURIComponent(tokens[side])}`;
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

async function runTurn(ws, payload, { label, onFrame, stopOnIdleAfterError = false } = {}) {
  const frames = [];
  let sawError = false;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error(`${label}: turn timeout, frames=${JSON.stringify(frames.map((f) => f.type === "phase_changed" ? `phase:${f.phase}` : f.type))}`));
    }, 20000);
    const onMsg = (e) => {
      try {
        const f = JSON.parse(e.data);
        frames.push(f);
        if (f.type === "error") sawError = true;
        if (onFrame) onFrame(f, ws);
        if (f.type === "done" || (stopOnIdleAfterError && sawError && f.type === "phase_changed" && f.phase === "idle")) {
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

const migratedIds = {};

// 3. Multi-turn warm session, model/effort, tool events, usage, /compact, permissions, errors, crash, resume without replay
for (const side of ["ts", "rs"]) {
  const ws = openChatWs(side, initialIds[side]);
  await waitSessionState(ws, `${side} initial`);

  // 3a. First turn: HELLO with model + effort
  const helloFrames = await runTurn(
    ws,
    { content: "HELLO", model: "gemini-4-neon", effort: "low", permissionMode: "default" },
    { label: `${side} HELLO` },
  );
  const migrated = helloFrames.find((f) => f.type === "session_migrated");
  assert.ok(migrated?.newSessionId, `${side}: expected session_migrated`);
  assert.notEqual(migrated.newSessionId, initialIds[side], `${side}: migrated id should be ACP UUID`);
  migratedIds[side] = migrated.newSessionId;

  assert.equal(
    helloFrames.filter((f) => f.type === "thinking").map((f) => f.content).join(""),
    "thinking...",
    `${side}: thinking mismatch`,
  );
  const toolUse = helloFrames.find((f) => f.type === "tool_use");
  assert.ok(toolUse, `${side}: expected tool_use`);
  assert.equal(toolUse.tool, "Read", `${side}: read_file maps to Read`);
  assert.equal(toolUse.toolUseId, "tc-1");
  assert.equal(toolUse.input?.file_path, "/scratch/hello.txt");

  const toolRes = helloFrames.find((f) => f.type === "tool_result");
  assert.ok(toolRes, `${side}: expected tool_result`);
  assert.equal(toolRes.toolUseId, "tc-1");
  assert.equal(toolRes.output, "file contents");
  assert.equal(toolRes.exitCode, 0);

  const helloText = helloFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
  assert.equal(helloText, "Hello from ACP gemini-4-neon-low mode=default prompt=HELLO", `${side}: HELLO reply`);

  const done = helloFrames.find((f) => f.type === "done");
  assert.equal(done?.resultSubtype, "success", `${side}: done subtype`);
  assert.equal(done?.usage?.inputTokens, 100, `${side}: inputTokens`);
  assert.equal(done?.usage?.outputTokens, 25, `${side}: outputTokens`);
  assert.equal(done?.usage?.cacheReadTokens, 40, `${side}: cacheReadTokens`);
  assert.equal(done?.usage?.cacheWriteTokens, 10, `${side}: cacheWriteTokens`);
  console.log(`PASS ${side} HELLO turn (migration + thinking + tool + text + usage)`);

  // 3b. Warm multi-turn reuse: two WHOAMI calls on same session must reuse same PID & ACP SID
  const w1Frames = await runTurn(ws, { content: "WHOAMI", permissionMode: "default" }, { label: `${side} WHOAMI 1` });
  const w1Text = w1Frames.filter((f) => f.type === "text").map((f) => f.content).join("");
  const w2Frames = await runTurn(ws, { content: "WHOAMI", permissionMode: "default" }, { label: `${side} WHOAMI 2` });
  const w2Text = w2Frames.filter((f) => f.type === "text").map((f) => f.content).join("");
  assert.match(w1Text, /^PID:\d+ SID:/, `${side}: WHOAMI format`);
  assert.equal(w2Text, w1Text, `${side}: warm process must be reused across turns`);
  assert.ok(w1Text.includes(`SID:${migratedIds[side]}`), `${side}: ACP SID must match migrated id`);
  console.log(`PASS ${side} warm multi-turn reuse (${w1Text.split(" ")[0]})`);

  // 3c. /compact emits compact_status compacting + done
  const compactFrames = await runTurn(ws, { content: "/compact", permissionMode: "default" }, { label: `${side} /compact` });
  assert.ok(compactFrames.some((f) => f.type === "compact_status" && f.status === "compacting"), `${side}: missing compacting`);
  assert.ok(compactFrames.some((f) => f.type === "compact_status" && f.status === "done"), `${side}: missing compact_done`);
  console.log(`PASS ${side} /compact lifecycle`);

  // 3d. Permissions: bypassPermissions auto-approves without approval_request
  const bypassFrames = await runTurn(
    ws,
    { content: "ASK_PERM", permissionMode: "bypassPermissions" },
    { label: `${side} ASK_PERM bypass` },
  );
  assert.equal(bypassFrames.filter((f) => f.type === "approval_request").length, 0, `${side}: bypass must not emit approval_request`);
  assert.equal(bypassFrames.filter((f) => f.type === "text").map((f) => f.content).join(""), "PERM:opt-allow");
  console.log(`PASS ${side} bypassPermissions auto-approve`);

  // 3e. Permissions: default mode approve
  let seenApproveReq = null;
  const allowFrames = await runTurn(
    ws,
    { content: "ASK_PERM", permissionMode: "default" },
    {
      label: `${side} ASK_PERM allow`,
      onFrame(f, sock) {
        if (f.type === "approval_request") {
          seenApproveReq = f;
          sock.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: true }));
        }
      },
    },
  );
  assert.ok(seenApproveReq, `${side}: expected approval_request`);
  assert.equal(seenApproveReq.tool, "Bash", `${side}: run_command maps to Bash`);
  assert.equal(seenApproveReq.input?.command, "echo hi");
  assert.equal(allowFrames.filter((f) => f.type === "text").map((f) => f.content).join(""), "PERM:opt-allow");
  console.log(`PASS ${side} default mode permission approve`);

  // 3f. Permissions: default mode deny
  const denyFrames = await runTurn(
    ws,
    { content: "ASK_PERM", permissionMode: "default" },
    {
      label: `${side} ASK_PERM deny`,
      onFrame(f, sock) {
        if (f.type === "approval_request") {
          sock.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: false }));
        }
      },
    },
  );
  assert.equal(denyFrames.filter((f) => f.type === "text").map((f) => f.content).join(""), "PERM:opt-deny");
  console.log(`PASS ${side} default mode permission deny`);

  // 3g. Error: JSON-RPC error from session/prompt
  const rpcErrFrames = await runTurn(
    ws,
    { content: "ERR_RPC", permissionMode: "default" },
    { label: `${side} ERR_RPC`, stopOnIdleAfterError: true },
  );
  const rpcErr = rpcErrFrames.find((f) => f.type === "error");
  assert.ok(rpcErr?.message?.includes("fixture prompt failure"), `${side}: expected rpc error, got ${JSON.stringify(rpcErrFrames)}`);
  console.log(`PASS ${side} RPC error surfaced`);

  // 3h. Error: stopReason max_tokens
  const maxTokFrames = await runTurn(
    ws,
    { content: "ERR_MAX_TOKENS", permissionMode: "default" },
    { label: `${side} ERR_MAX_TOKENS` },
  );
  assert.equal(maxTokFrames.filter((f) => f.type === "text").map((f) => f.content).join(""), "partial...");
  const maxTokErr = maxTokFrames.find((f) => f.type === "error");
  assert.equal(maxTokErr?.message, "Antigravity stopped: the reply reached its length limit.");
  assert.equal(maxTokFrames.find((f) => f.type === "done")?.resultSubtype, "error_during_execution");
  console.log(`PASS ${side} max_tokens stopReason error`);

  // 3i. Error: unexpected ACP process crash (exit 42 + stderr)
  const crashFrames = await runTurn(
    ws,
    { content: "CRASH", permissionMode: "default" },
    { label: `${side} CRASH`, stopOnIdleAfterError: true },
  );
  const crashErr = crashFrames.find((f) => f.type === "error");
  assert.ok(crashErr?.message && /42|fixture crash stderr|closed|exited/i.test(crashErr.message), `${side}: expected crash error, got ${JSON.stringify(crashErr)}`);
  console.log(`PASS ${side} unexpected crash surfaced`);
  ws.close();

  // 3j. Resume existing migrated session on a fresh ACP child (session/load) WITHOUT replaying old updates
  const wsResume = openChatWs(side, migratedIds[side]);
  await waitSessionState(wsResume, `${side} resume`);
  const resumeFrames = await runTurn(
    wsResume,
    { content: "AFTER_CRASH", model: "gemini-4-carbon", effort: "high", permissionMode: "default" },
    { label: `${side} resume AFTER_CRASH` },
  );
  const allResumeText = resumeFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
  assert.ok(!allResumeText.includes("OLD_REPLAY_TEXT_MUST_NOT_APPEAR"), `${side}: session/load leaked replay text!`);
  assert.ok(!resumeFrames.some((f) => f.type === "tool_use" && f.toolUseId === "old-tool-1"), `${side}: session/load leaked replay tool_use!`);
  assert.equal(allResumeText, "Hello from ACP gemini-4-carbon-high mode=default prompt=AFTER_CRASH", `${side}: resumed turn text`);
  console.log(`PASS ${side} session/load resumed without replay leak`);
  wsResume.close();
}

// 4. Paired HTTP catalog, slash commands, effort status, and disk transcript history
await compare(
  "project antigravity models after ACP discovery",
  "/api/project/ag-chat/chat/providers/antigravity/models",
  "GET",
  undefined,
  { expectStatus: 200 },
);
await compare(
  "settings antigravity models after ACP discovery",
  "/api/settings/ai/providers/antigravity/models",
  "GET",
  undefined,
  { expectStatus: 200 },
);
await compareIds(
  "antigravity slash items from ACP available_commands_update",
  migratedIds,
  (id) => `/api/project/ag-chat/chat/slash-items?providerId=antigravity&sessionId=${id}`,
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize(res) {
      const out = structuredClone(res);
      if (Array.isArray(out.body?.data)) {
        // Verify ACP commands are present and Claude-only builtins are absent
        const names = out.body.data.map((i) => i.name);
        assert.ok(names.includes("goal"), `missing ACP command 'goal' in ${JSON.stringify(names)}`);
        assert.ok(names.includes("compact"), `missing ACP command 'compact' in ${JSON.stringify(names)}`);
        assert.ok(!names.includes("cost"), `Claude builtin 'cost' leaked into antigravity slash items`);
      }
      return out;
    },
  },
);
await compareIds(
  "antigravity transcript history from disk matches TS == Rust",
  migratedIds,
  (id) => `/api/project/ag-chat/chat/sessions/${id}/messages?providerId=antigravity`,
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize(res) {
      const out = structuredClone(res);
      const msgs = out.body?.data?.messages ?? [];
      assert.ok(msgs.length >= 10, `expected >=10 transcript messages, got ${msgs.length}`);
      const maskPid = (s) => (typeof s === "string" ? s.replace(/PID:\d+ SID:\S+/g, "PID:N SID:ID") : s);
      for (const m of msgs) {
        m.content = maskPid(m.content);
        if (Array.isArray(m.events)) {
          for (const ev of m.events) {
            if (typeof ev.content === "string") ev.content = maskPid(ev.content);
          }
        }
        delete m.timestamp;
        delete m.turnId;
      }
      return out;
    },
  },
);

await compareIds(
  "project chat sessions list includes migrated antigravity session",
  migratedIds,
  () => `/api/project/ag-chat/chat/sessions?providerId=antigravity`,
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize(res) {
      const list = res.body?.data?.sessions ?? [];
      const found = list.find((s) => s.id === "ID");
      assert.ok(found, `migrated antigravity session missing from list: ${JSON.stringify(list)}`);
      return { status: res.status, id: found.id, providerId: found.providerId };
    },
  },
);

// 5. Cancellation: SLOW_CANCEL -> WS cancel -> idle + session/cancel received by ACP peer
rmSync("/scratch/agy-cancel.log", { force: true });
for (const side of ["ts", "rs"]) {
  const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
    providerId: "antigravity",
    title: "Cancel Chat",
  });
  assert.equal(created.status, 201);
  const ws = openChatWs(side, created.body.data.id);
  await waitSessionState(ws, `${side} cancel`);
  let cancelSent = false;
  let cancelSid = created.body.data.id;
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${side} cancel timeout`)), 15000);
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
  // Wait briefly for ACP child to flush cancel log
  for (let i = 0; i < 40; i++) {
    if (existsSync("/scratch/agy-cancel.log") && readFileSync("/scratch/agy-cancel.log", "utf-8").includes(`CANCELLED:${cancelSid}`)) break;
    await Bun.sleep(25);
  }
  const cancelLog = existsSync("/scratch/agy-cancel.log") ? readFileSync("/scratch/agy-cancel.log", "utf-8") : "";
  assert.ok(cancelLog.includes(`CANCELLED:${cancelSid}`), `${side}: expected CANCELLED:${cancelSid} in ${JSON.stringify(cancelLog)}`);
  console.log(`PASS ${side} cancel delivered session/cancel`);
}

// 6. Isolated Antigravity account chat: spawns agy acp with isolated HOME, emits account_info, reads isolated transcript
const isoAcctIds = {};
const isoSessionIds = {};
for (const side of ["ts", "rs"]) {
  const start = await call(side, "/api/antigravity-accounts/login", "POST", { label: "Iso Chat User" });
  assert.equal(start.status, 200);
  const done = await call(side, `/api/antigravity-accounts/login/${start.body.data.id}/callback`, "POST", { code: "fixture-code" });
  assert.equal(done.status, 200);
  isoAcctIds[side] = done.body.data.account.id;

  const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
    providerId: "antigravity",
    title: "Isolated ACP",
  });
  assert.equal(created.status, 201);
  const ws = openChatWs(side, created.body.data.id);
  await waitSessionState(ws, `${side} iso`);
  const frames = await runTurn(ws, { content: "ISO_HELLO", permissionMode: "default" }, { label: `${side} iso turn` });
  ws.close();

  const acctInfo = frames.find((f) => f.type === "account_info");
  assert.equal(acctInfo?.accountId, isoAcctIds[side], `${side}: expected isolated account_info`);
  const mig = frames.find((f) => f.type === "session_migrated");
  assert.ok(mig?.newSessionId, `${side}: expected isolated session_migrated`);
  isoSessionIds[side] = mig.newSessionId;

  const isoTranscript = join(
    HOMES[side],
    "antigravity-accounts",
    isoAcctIds[side],
    ".gemini",
    "antigravity-cli",
    "brain",
    mig.newSessionId,
    ".system_generated",
    "logs",
    "transcript.jsonl",
  );
  assert.ok(existsSync(isoTranscript), `${side}: expected transcript under isolated account home ${isoTranscript}`);
  console.log(`PASS ${side} isolated account chat + HOME isolation`);
}

await compareIds(
  "isolated account transcript history matches TS == Rust",
  isoSessionIds,
  (id) => `/api/project/ag-chat/chat/sessions/${id}/messages?providerId=antigravity`,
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

await compareIds("delete isolated chat test account", isoAcctIds, (id) => `/api/antigravity-accounts/${id}`, "DELETE");

finish("p10-antigravity-chat");
