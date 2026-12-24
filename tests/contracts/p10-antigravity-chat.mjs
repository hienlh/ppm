import assert from "node:assert/strict";
import { existsSync, mkdirSync, openSync, closeSync, readFileSync, rmSync, writeFileSync, writeSync } from "node:fs";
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
  // ppm/30: each thought chunk streams as its own `thinking` event, before the answer and `done`.
  assert.ok(helloFrames.filter((f) => f.type === "thinking").length >= 2, `${side}: thinking should stream chunk by chunk`);
  assert.ok(
    helloFrames.findLastIndex((f) => f.type === "thinking") < helloFrames.findIndex((f) => f.type === "done"),
    `${side}: thinking before done`,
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

  // 3b'. A thought after text moves the phase back to thinking and the next text to streaming, as TS's socket does.
  const ttFrames = await runTurn(ws, { content: "TEXT_THEN_THINK", permissionMode: "default" }, { label: `${side} TEXT_THEN_THINK` });
  const ttSeq = ttFrames
    .filter((f) => ["phase_changed", "text", "thinking"].includes(f.type))
    .map((f) => (f.type === "phase_changed" ? `phase:${f.phase}` : `${f.type}:${f.content}`));
  const ttFrom = ttSeq.indexOf("text:lead ");
  assert.deepEqual(
    ttSeq.slice(ttFrom - 1, ttFrom + 5),
    ["phase:streaming", "text:lead ", "phase:thinking", "thinking:mid", "phase:streaming", "text:tail"],
    `${side}: phase around a thought after text: ${JSON.stringify(ttSeq)}`,
  );
  console.log(`PASS ${side} thought after text switches the phase both ways`);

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
  assert.equal(seenApproveReq.input?.command, "touch ask-perm-marker");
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

// 5. Cancellation: SLOW_CANCEL -> WS cancel -> done, idle + session/cancel received by ACP peer
rmSync("/scratch/agy-cancel.log", { force: true });
const cancelEnds = {};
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
  const ends = [];
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${side} cancel timeout`)), 15000);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_migrated") cancelSid = f.newSessionId;
      if (cancelSent && f.type === "done") ends.push({ type: "done", resultSubtype: f.resultSubtype ?? null });
      if (cancelSent && f.type === "phase_changed") ends.push(f.phase);
      if (!cancelSent && f.type === "text" && f.content.includes("working")) {
        cancelSent = true;
        ws.send(JSON.stringify({ type: "cancel" }));
      }
      if (cancelSent && f.type === "phase_changed" && f.phase === "idle") {
        clearTimeout(timer);
        setTimeout(resolve, 300);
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
  cancelEnds[side] = ends;
}
// ppm/49 (gaps.md G17 b): a Stop in the middle of a turn ends it alike on both servers: TS closes the session's channel
// before the cancelled prompt answers, so no `done` reaches the chat, only idle.
assert.deepEqual(cancelEnds.rs, cancelEnds.ts, `a stopped turn's end: rs ${JSON.stringify(cancelEnds.rs)} vs ts ${JSON.stringify(cancelEnds.ts)}`);
assert.deepEqual(cancelEnds.ts, ["idle"], JSON.stringify(cancelEnds.ts));
console.log(`PASS a stopped antigravity turn ends alike on both servers (${JSON.stringify(cancelEnds.ts)})`);

// ppm/48: the queue's edit and delete. agy is never given a queued message before its turn (TS: not native), so one
// taken back comes back at once, to the asking socket alone, leaves every socket's queue and never runs; an id the
// queue does not hold is refused.
const takeBack = {};
for (const side of ["ts", "rs"]) {
  const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", { providerId: "antigravity", title: "Take back" });
  assert.equal(created.status, 201);
  const sockets = [openChatWs(side, created.body.data.id), openChatWs(side, created.body.data.id)];
  await Promise.all(sockets.map((ws, i) => waitSessionState(ws, `${side} take-back ${i}`)));
  const seen = [[], []];
  for (const [i, ws] of sockets.entries()) ws.addEventListener("message", (e) => seen[i].push(JSON.parse(e.data)));
  const until = async (label, check) => {
    for (let i = 0; i < 400 && !check(); i++) await Bun.sleep(25);
    assert.ok(check(), `${side}: ${label}`);
  };
  const send = (frame) => sockets[0].send(JSON.stringify(frame));
  send({ type: "message", content: "SLOW_CANCEL", permissionMode: "default", clientMessageId: crypto.randomUUID() });
  await until("the turn runs", () => seen[0].some((f) => f.type === "text" && f.content.includes("working")));
  send({ type: "message", content: "takeback followup", queued: true, permissionMode: "default", clientMessageId: crypto.randomUUID() });
  await until("queued", () => seen[0].some((f) => f.type === "queue_state" && f.queue.some((q) => q.content === "takeback followup")));
  const id = seen[0].find((f) => f.type === "queue_state" && f.queue.length).queue[0].id;
  send({ type: "queue_take_back", id });
  send({ type: "queue_take_back", id: "eeeeeeee-0000-4000-8000-eeeeeeeeeeee" });
  await until("both answered", () => seen[0].filter((f) => f.type === "queue_taken_back").length >= 2);
  send({ type: "cancel" });
  await until("stopped", () => seen[0].some((f) => f.type === "phase_changed" && f.phase === "idle"));
  await Bun.sleep(500);
  for (const ws of sockets) ws.close();
  takeBack[side] = {
    asker: seen[0].filter((f) => f.type === "queue_taken_back").map((f) => ({ ...f, id: f.id === id ? "<id>" : f.id })),
    other: seen[1].filter((f) => f.type === "queue_taken_back").length,
    queues: seen.map((s) => s.filter((f) => f.type === "queue_state").at(-1).queue),
    ran: seen.some((s) => s.some((f) => f.type === "user_message" && f.content === "takeback followup")),
  };
}
assert.deepEqual(takeBack.rs, takeBack.ts, `take-back: rs ${JSON.stringify(takeBack.rs)} vs ts ${JSON.stringify(takeBack.ts)}`);
assert.deepEqual(takeBack.ts, {
  asker: [
    { type: "queue_taken_back", id: "<id>", content: "takeback followup", imageCount: 0 },
    { type: "queue_taken_back", id: "eeeeeeee-0000-4000-8000-eeeeeeeeeeee", error: "The AI has already started reading it" },
  ],
  other: 0,
  queues: [[], []],
  ran: false,
}, JSON.stringify(takeBack.ts));
console.log(`PASS agy: a queued message is taken back to the asker alone and never runs, alike on both servers`);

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

// 7. MCP server descriptors on session/new and session/load, scoped tool availability, and capability opt-out
// Compare server NAMES and tool lists ONLY (tokens/URLs are never logged or printed).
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
const withoutTabs = (names) => names.filter((n) => n !== "ppm-tabs");

{
  // 7a. Stock session/new: both TS & Rust expose ppm-specs and serve the same 10 spec tools
  const stockNew = {};
  const stockProbe = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
      providerId: "antigravity",
      title: "MCP Stock",
    });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, created.body.data.id);
    await waitSessionState(ws, `${side} mcp stock`);
    const infoFrames = await runTurn(ws, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO stock` });
    stockNew[side] = JSON.parse(infoFrames.filter((f) => f.type === "text").map((f) => f.content).join(""));
    const probeFrames = await runTurn(ws, { content: "PROBE_MCP ppm-specs", permissionMode: "default" }, { label: `${side} PROBE_MCP ppm-specs` });
    stockProbe[side] = probeFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
    ws.close();
  }
  assert.equal(stockNew.ts.method, "new");
  assert.equal(stockNew.rs.method, "new");
  // ppm-tabs is omitted in ppm-rs by documented deviation (docs/deviations.md); all other offered servers must match.
  assert.deepEqual(withoutTabs(stockNew.rs.names), withoutTabs(stockNew.ts.names), `stock session/new MCP servers mismatch: ts=${JSON.stringify(stockNew.ts)} rs=${JSON.stringify(stockNew.rs)}`);
  assert.ok(stockNew.rs.names.includes("ppm-specs"), `rs missing ppm-specs: ${JSON.stringify(stockNew.rs)}`);
  assert.equal(stockProbe.rs, stockProbe.ts, `ppm-specs tools/list mismatch: ts=${stockProbe.ts} rs=${stockProbe.rs}`);
  assert.equal(stockProbe.rs, `MCP_PROBE:ppm-specs:200:${SPEC_TOOLS.join(",")}`);
  console.log(`PASS paired stock session/new MCP descriptors & ppm-specs tools/list`);

  // 7b. Scoped tool availability (enable session_status -> ppm-sessions added on BOTH session/new and session/load!)
  await compare(
    "enable session_status in ppm_tools",
    "/api/settings/ai",
    "PUT",
    { ppm_tools: { session_status: true } },
    { expectStatus: 200, normalize: (r) => r.status },
  );
  const collabNew = {};
  const collabLoad = {};
  const collabProbe = {};
  const collabLoadProbe = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
      providerId: "antigravity",
      title: "MCP Collab",
    });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, created.body.data.id);
    await waitSessionState(ws, `${side} mcp collab`);
    const infoFrames = await runTurn(ws, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO collab new` });
    const mig = infoFrames.find((f) => f.type === "session_migrated");
    assert.ok(mig?.newSessionId);
    collabNew[side] = JSON.parse(infoFrames.filter((f) => f.type === "text").map((f) => f.content).join(""));
    const probeFrames = await runTurn(ws, { content: "PROBE_MCP ppm-sessions", permissionMode: "default" }, { label: `${side} PROBE_MCP ppm-sessions` });
    collabProbe[side] = probeFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
    // Crash child so next connection uses session/load
    await runTurn(ws, { content: "CRASH", permissionMode: "default" }, { label: `${side} crash for load mcp`, stopOnIdleAfterError: true });
    ws.close();

    const ws2 = openChatWs(side, mig.newSessionId);
    await waitSessionState(ws2, `${side} mcp collab load`);
    const loadInfoFrames = await runTurn(ws2, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO collab load` });
    collabLoad[side] = JSON.parse(loadInfoFrames.filter((f) => f.type === "text").map((f) => f.content).join(""));
    const loadProbeFrames = await runTurn(ws2, { content: "PROBE_MCP ppm-specs", permissionMode: "default" }, { label: `${side} PROBE_MCP load ppm-specs` });
    collabLoadProbe[side] = loadProbeFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
    ws2.close();
  }
  assert.deepEqual(withoutTabs(collabNew.rs.names), withoutTabs(collabNew.ts.names));
  assert.ok(collabNew.rs.names.includes("ppm-sessions"), `rs missing ppm-sessions on new: ${JSON.stringify(collabNew.rs)}`);
  assert.ok(collabProbe.rs.startsWith("MCP_PROBE:ppm-sessions:200:") && collabProbe.rs.includes("session_status"), `rs ppm-sessions probe failed: ${collabProbe.rs}`);
  assert.ok(collabProbe.ts.startsWith("MCP_PROBE:ppm-sessions:200:") && collabProbe.ts.includes("session_status"), `ts ppm-sessions probe failed: ${collabProbe.ts}`);
  assert.equal(collabLoad.ts.method, "load");
  assert.equal(collabLoad.rs.method, "load");
  assert.deepEqual(withoutTabs(collabLoad.rs.names), withoutTabs(collabLoad.ts.names), `session/load MCP servers mismatch`);
  assert.equal(collabLoadProbe.rs, collabLoadProbe.ts);
  assert.equal(collabLoadProbe.rs, `MCP_PROBE:ppm-specs:200:${SPEC_TOOLS.join(",")}`);
  console.log(`PASS paired session/new + session/load scoped MCP (ppm-specs + ppm-sessions)`);

  // 7c. Capability opt-out: disabling all spec tools removes ppm-specs on BOTH TS and Rust
  const optOutTools = Object.fromEntries(SPEC_TOOLS.map((t) => [t, false]));
  optOutTools.session_status = false;
  await compare(
    "opt out all spec and collab tools in ppm_tools",
    "/api/settings/ai",
    "PUT",
    { ppm_tools: optOutTools },
    { expectStatus: 200, normalize: (r) => r.status },
  );
  const optOutNew = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
      providerId: "antigravity",
      title: "MCP OptOut",
    });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, created.body.data.id);
    await waitSessionState(ws, `${side} mcp optout`);
    const infoFrames = await runTurn(ws, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO optout` });
    optOutNew[side] = JSON.parse(infoFrames.filter((f) => f.type === "text").map((f) => f.content).join(""));
    ws.close();
  }
  assert.deepEqual(withoutTabs(optOutNew.rs.names), withoutTabs(optOutNew.ts.names), `opt-out mismatch: ts=${JSON.stringify(optOutNew.ts)} rs=${JSON.stringify(optOutNew.rs)}`);
  assert.ok(!optOutNew.rs.names.includes("ppm-specs"), `rs should omit ppm-specs when opted out`);
  assert.ok(!optOutNew.rs.names.includes("ppm-sessions"), `rs should omit ppm-sessions when opted out`);
  console.log(`PASS paired MCP capability opt-out (ppm-specs + ppm-sessions removed)`);

  // 7d. The tab tools (ppm-tabs): offered on session/new and session/load while any of them is on, with the token naming the chat
  // (a probe of tools/list answers 200 and the on tools only), and gone once every one is off. Only names and tool lists are compared.
  const TAB_ALL = ["open_file", "open_preview", "open_url", "open_branch_review", "read_terminal", "run_in_terminal", "search_sessions", "list_session_turns", "read_session_turns", "memory_search", "memory_read", "memory_write", "memory_forget", "journal_append", "journal_read", "journal_write_section", "work_stats"];
  const tabSwitches = (on) => Object.fromEntries(TAB_ALL.map((t) => [t, on.includes(t)]));
  // Tools only ppm-rs has (docs/deviations.md: list_tabs and close_tabs, ppm/64; ppm_logs_search, ppm/85; usage_breakdown; find_references, ppm/245; next_step, ppm/155) are on by default there and the
  // reference has no switch for them, so each step sets them on ppm-rs alone: off with the rest of the tab tools, on when every one is.
  const RUST_ONLY = ["list_tabs", "close_tabs", "ppm_logs_search", "usage_breakdown", "find_references", "next_step"];
  const setTabTools = async (label, on) => {
    const rustOnly = Object.fromEntries(RUST_ONLY.map((t) => [t, on.length === TAB_ALL.length]));
    const ts = await call("ts", "/api/settings/ai", "PUT", { ppm_tools: tabSwitches(on) });
    const rs = await call("rs", "/api/settings/ai", "PUT", { ppm_tools: { ...tabSwitches(on), ...rustOnly } });
    assert.equal(ts.status, 200, label + ": reference " + JSON.stringify(ts.body));
    assert.equal(rs.status, 200, label + ": ppm-rs " + JSON.stringify(rs.body));
    console.log("PASS PUT /api/settings/ai " + label + " -> 200");
  };
  await setTabTools("only open_file and open_preview on", ["open_file", "open_preview"]);
  const tabsNew = {};
  const tabsLoad = {};
  const tabsProbe = {};
  const tabsLoadProbe = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", { providerId: "antigravity", title: "MCP Tabs" });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, created.body.data.id);
    await waitSessionState(ws, `${side} mcp tabs`);
    const infoFrames = await runTurn(ws, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO tabs new` });
    const mig = infoFrames.find((f) => f.type === "session_migrated");
    assert.ok(mig?.newSessionId);
    tabsNew[side] = JSON.parse(infoFrames.filter((f) => f.type === "text").map((f) => f.content).join(""));
    const probeFrames = await runTurn(ws, { content: "PROBE_MCP ppm-tabs", permissionMode: "default" }, { label: `${side} PROBE_MCP ppm-tabs` });
    tabsProbe[side] = probeFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
    await runTurn(ws, { content: "CRASH", permissionMode: "default" }, { label: `${side} crash for load tabs`, stopOnIdleAfterError: true });
    ws.close();
    // After the chat was renamed and the process restarted, session/load carries a token that still names the chat.
    const ws2 = openChatWs(side, mig.newSessionId);
    await waitSessionState(ws2, `${side} mcp tabs load`);
    const loadInfo = await runTurn(ws2, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO tabs load` });
    tabsLoad[side] = JSON.parse(loadInfo.filter((f) => f.type === "text").map((f) => f.content).join(""));
    const loadProbe = await runTurn(ws2, { content: "PROBE_MCP ppm-tabs", permissionMode: "default" }, { label: `${side} PROBE_MCP load ppm-tabs` });
    tabsLoadProbe[side] = loadProbe.filter((f) => f.type === "text").map((f) => f.content).join("");
    ws2.close();
  }
  for (const [name, got] of [["new", tabsNew], ["load", tabsLoad]]) {
    assert.deepEqual(got.rs.names, got.ts.names, `tab tools session/${name} MCP servers: ts=${JSON.stringify(got.ts)} rs=${JSON.stringify(got.rs)}`);
    assert.ok(got.rs.names.includes("ppm-tabs"), `rs missing ppm-tabs on ${name}`);
  }
  assert.equal(tabsLoad.rs.method, "load");
  assert.equal(tabsProbe.rs, tabsProbe.ts);
  assert.equal(tabsLoadProbe.rs, tabsLoadProbe.ts);
  assert.equal(tabsProbe.rs, "MCP_PROBE:ppm-tabs:200:open_file,open_preview");
  console.log("PASS paired ppm-tabs on session/new + session/load (tools/list through the chat's token)");
  // 7d-2. Every tab tool on: the whole list a chat's token is offered. ppm-rs serves the tools below so far (the browser tools join this list
  // when their branch lands); the reference's list cut to those names must be the very same, and nothing else may be offered.
  const TAB_SERVED = ["journal_append", "journal_read", "journal_write_section", "list_session_turns", "memory_forget", "memory_read", "memory_search", "memory_write", "open_branch_review", "open_file", "open_preview", "open_url", "read_session_turns", "read_terminal", "run_in_terminal", "search_sessions", "work_stats"];
  await setTabTools("every tab tool on", TAB_ALL);
  const tabsFull = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", { providerId: "antigravity", title: "MCP Tabs Full" });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, created.body.data.id);
    await waitSessionState(ws, `${side} mcp tabs full`);
    const probeFrames = await runTurn(ws, { content: "PROBE_MCP ppm-tabs", permissionMode: "default" }, { label: `${side} PROBE_MCP ppm-tabs full` });
    tabsFull[side] = probeFrames.filter((f) => f.type === "text").map((f) => f.content).join("");
    ws.close();
  }
  const fullTools = (text) => {
    const m = /^MCP_PROBE:[^:]*:([^:]*):(.*)$/.exec(text);
    return { status: m?.[1], tools: m?.[2] ? m[2].split(",") : [] };
  };
  const fullRs = fullTools(tabsFull.rs);
  const fullTs = fullTools(tabsFull.ts);
  assert.equal(fullRs.status, "200", tabsFull.rs);
  assert.equal(fullTs.status, "200", tabsFull.ts);
  assert.ok(RUST_ONLY.every((t) => fullRs.tools.includes(t)), `ppm-rs offers its own tab tools too: ${tabsFull.rs}`);
  assert.deepEqual(fullRs.tools.filter((t) => !RUST_ONLY.includes(t)), TAB_SERVED, `ppm-rs offers what it serves, all of it: ${tabsFull.rs}`);
  assert.deepEqual(fullTs.tools.filter((t) => TAB_SERVED.includes(t)), TAB_SERVED, `the reference offers every one of them too: ${tabsFull.ts}`);
  console.log(`PASS paired ppm-tabs full tool list (${TAB_SERVED.length} tools through the chat's token)`);
  await setTabTools("every tab tool off", []);
  const tabsOff = {};
  for (const side of ["ts", "rs"]) {
    const created = await call(side, "/api/project/ag-chat/chat/sessions", "POST", { providerId: "antigravity", title: "MCP Tabs Off" });
    assert.equal(created.status, 201);
    const ws = openChatWs(side, created.body.data.id);
    await waitSessionState(ws, `${side} mcp tabs off`);
    const infoFrames = await runTurn(ws, { content: "MCP_INFO", permissionMode: "default" }, { label: `${side} MCP_INFO tabs off` });
    tabsOff[side] = JSON.parse(infoFrames.filter((f) => f.type === "text").map((f) => f.content).join(""));
    ws.close();
  }
  assert.deepEqual(tabsOff.rs.names, tabsOff.ts.names);
  assert.ok(!tabsOff.rs.names.includes("ppm-tabs"), "rs should omit ppm-tabs when every tab tool is off");
  console.log("PASS paired ppm-tabs opt-out");

  // Restore spec tools for any later checks
  const restoreTools = Object.fromEntries(SPEC_TOOLS.map((t) => [t, true]));
  await compare(
    "restore spec tools in ppm_tools",
    "/api/settings/ai",
    "PUT",
    { ppm_tools: restoreTools },
    { expectStatus: 200, normalize: (r) => r.status },
  );
}

// 8. A transcript past 50 MiB (real chats reach 75 MiB in transcript_full.jsonl): listed by its head,
// and its history read whole on both servers, a truncated step taking its copy from the full transcript.
{
  const bigSid = "bbbbbbbb-1111-2222-3333-444444444444";
  const bigDir = join("/scratch/home/.gemini/antigravity-cli/brain", bigSid);
  const bigLogs = join(bigDir, ".system_generated", "logs");
  mkdirSync(bigLogs, { recursive: true });
  const fds = [openSync(join(bigLogs, "transcript.jsonl"), "w"), openSync(join(bigLogs, "transcript_full.jsonl"), "w")];
  const both = (step) => { for (const fd of fds) writeSync(fd, JSON.stringify(step) + "\n"); };
  both({
    step_index: 0,
    type: "USER_INPUT",
    created_at: "2026-12-01T12:00:00.000Z",
    content: "Command Working Directory: /scratch/ag-chat-proj\n<USER_REQUEST>\nBig 52MiB Chat\n</USER_REQUEST>",
  });
  const pad = "p".repeat(1024 * 1024);
  for (let i = 1; i <= 52; i++) both({ step_index: i, type: "GENERIC", source: "SYSTEM", created_at: "2026-12-01T12:00:01.000Z", content: `filler ${i} ${pad}` });
  writeSync(fds[0], JSON.stringify({ step_index: 53, type: "USER_INPUT", created_at: "2026-12-01T12:01:00.000Z", content: "<USER_REQUEST>\nlast question\n</USER_REQUEST>", truncated_fields: ["content"] }) + "\n");
  writeSync(fds[1], JSON.stringify({ step_index: 53, type: "USER_INPUT", created_at: "2026-12-01T12:01:00.000Z", content: "<USER_REQUEST>\nlast question, in full\n</USER_REQUEST>" }) + "\n");
  for (const fd of fds) closeSync(fd);
  try {
    const rsList = await call("rs", "/api/project/ag-chat/chat/sessions?providerId=antigravity", "GET");
    assert.equal(rsList.status, 200);
    const found = (rsList.body?.data?.sessions ?? []).find((s) => s.id === bigSid);
    assert.ok(found, `rs failed to list the 52 MiB transcript session`);
    assert.equal(found.title, "Big 52MiB Chat");

    const [tsHist] = await compare("antigravity history past 50 MiB", `/api/project/ag-chat/chat/sessions/${bigSid}/messages?providerId=antigravity`, "GET");
    assert.equal(tsHist.status, 200, `the reference opens it, got ${tsHist.status}`);
    const users = (tsHist.body?.data?.messages ?? []).filter((m) => m.role === "user").map((m) => m.content);
    assert.ok(users.at(-1)?.includes("last question, in full"), JSON.stringify(users));
  } finally {
    rmSync(bigDir, { recursive: true, force: true });
  }
}

// 9. Background-task continuation AND out-of-turn streaming continuation (paired TS == Rust)
async function waitAutoTurn(ws, label) {
  const frames = [];
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error(`${label}: auto-continue timeout, frames=${JSON.stringify(frames.map((f) => f.type === "phase_changed" ? `phase:${f.phase}` : f.type))}`));
    }, 15000);
    const onMsg = (e) => {
      const f = JSON.parse(e.data);
      frames.push(f);
      if (f.type === "done") {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        resolve(frames);
      }
    };
    ws.addEventListener("message", onMsg);
  });
}

for (const side of ["ts", "rs"]) {
  // 9a. Background-task continuation
  const createdBg = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
    providerId: "antigravity",
    title: "BG Task Continue",
  });
  assert.equal(createdBg.status, 201);
  const wsBg = openChatWs(side, createdBg.body.data.id);
  await waitSessionState(wsBg, `${side} bg`);
  const bgTurn1 = await runTurn(wsBg, { content: "BG_TASK", permissionMode: "default" }, { label: `${side} BG_TASK` });
  assert.equal(bgTurn1.filter((f) => f.type === "text").map((f) => f.content).join(""), "started bg task");
  const bgTurn2 = await waitAutoTurn(wsBg, `${side} BG auto-continue`);
  assert.ok(
    bgTurn2.some((f) => f.type === "user_message" && f.content === "A background task you started has finished. Continue from where you left off."),
    `${side}: expected AUTO_CONTINUE_PROMPT user_message, got ${JSON.stringify(bgTurn2)}`,
  );
  assert.equal(bgTurn2.filter((f) => f.type === "text").map((f) => f.content).join(""), "BG_CONTINUED");
  wsBg.close();
  console.log(`PASS ${side} background-task auto-continuation`);

  // 9b. Out-of-turn streaming continuation
  const createdOot = await call(side, "/api/project/ag-chat/chat/sessions", "POST", {
    providerId: "antigravity",
    title: "Out Of Turn Continue",
  });
  assert.equal(createdOot.status, 201);
  const wsOot = openChatWs(side, createdOot.body.data.id);
  await waitSessionState(wsOot, `${side} oot`);
  const ootTurn1 = await runTurn(wsOot, { content: "OUT_OF_TURN", permissionMode: "default" }, { label: `${side} OUT_OF_TURN` });
  assert.equal(ootTurn1.filter((f) => f.type === "text").map((f) => f.content).join(""), "initial reply");
  const ootTurn2 = await waitAutoTurn(wsOot, `${side} OOT auto-continue`);
  assert.ok(
    ootTurn2.some((f) => f.type === "user_message" && f.content === "Continue from where you left off."),
    `${side}: expected OUT_OF_TURN_CONTINUE_PROMPT user_message, got ${JSON.stringify(ootTurn2)}`,
  );
  const ootText = ootTurn2.filter((f) => f.type === "text").map((f) => f.content).join("");
  assert.ok(ootText.includes("STREAMED_LATE"), `${side}: missing held out-of-turn text in ${JSON.stringify(ootText)}`);
  assert.ok(ootText.includes("OOT_DONE"), `${side}: missing continuation reply in ${JSON.stringify(ootText)}`);
  wsOot.close();
  console.log(`PASS ${side} out-of-turn streaming auto-continuation`);
}

finish("p10-antigravity-chat");
