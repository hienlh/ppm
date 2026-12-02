// Paired live-chat + Telegram bridge contract (TS == Rust) for ppm/13 W1:
// 1. Manager chat approval relay with buttons + Allow resolution + managerCardReachesPhone suppression.
// 2. DeliverWords::supersede via POST /api/assistant/cards/:id/reply (approval supersedes; needs_decision queues).
// 3. /status lists live waiting ordinary chat & relays its approval card with buttons (and unbound chat notifies ntfy).
// 4. Watched chat watch_decision relays approval card to Telegram and Allow resolves it.
// 5. ApprovalCards::wants_words routes a Telegram voice reply on a live AskUserQuestion card to approvals.typed
//    (status shows "Transcript", not "Sent") + bound session suppresses duplicate ntfy via telling/last_sent_at.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { call, check, finish, HOMES, PORTS, tokens } from "./basic-lib.mjs";

const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const goodToken = "123456789:" + "A".repeat(35);
const owner = { id: 7, first_name: "Ann", username: "ann" };
const privateChat = { id: 7, type: "private" };

function startNtfyPeer() {
  const received = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/v1/health") return Response.json({ healthy: true });
      if (req.method === "POST") {
        const body = await req.json().catch(() => null);
        received.push(body);
        return Response.json({ id: "ntfy-" + received.length });
      }
      return new Response("not found", { status: 404 });
    },
  });
  return { url: `http://127.0.0.1:${server.port}`, received, stop: () => server.stop(true) };
}

function makeWav(markerText = "", durationSec = 1) {
  const rate = 16_000;
  const tag = Buffer.from(markerText, "utf8");
  const dataLen = Math.max(rate * 2 * durationSec, tag.length + (tag.length % 2));
  const buf = Buffer.alloc(44 + dataLen);
  buf.write("RIFF", 0);
  buf.writeUInt32LE(36 + dataLen, 4);
  buf.write("WAVE", 8);
  buf.write("fmt ", 12);
  buf.writeUInt32LE(16, 16);
  buf.writeUInt16LE(1, 20);
  buf.writeUInt16LE(1, 22);
  buf.writeUInt32LE(rate, 24);
  buf.writeUInt32LE(rate * 2, 28);
  buf.writeUInt16LE(2, 32);
  buf.writeUInt16LE(16, 34);
  buf.write("data", 36);
  buf.writeUInt32LE(dataLen, 40);
  tag.copy(buf, 44);
  return buf;
}

async function waitFor(fn, label, timeoutMs = 45_000) {
  const end = Date.now() + timeoutMs;
  let last;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await Bun.sleep(50);
  }
  throw new Error(`timed out waiting for ${label} (last=${JSON.stringify(last)})`);
}

function openChatWs(side, project, sessionId) {
  const url = `ws://127.0.0.1:${PORTS[side]}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(tokens[side])}`;
  const ws = new WebSocket(url);
  const frames = [];
  ws.onmessage = (e) => frames.push(JSON.parse(e.data));
  return {
    ws,
    frames,
    async ready() {
      await waitFor(() => frames.find((f) => f.type === "session_state"), `${side} ${project}/${sessionId} session_state`);
    },
    send(content, extra = {}) {
      ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(), ...extra }));
    },
    sendRaw(frame) {
      ws.send(JSON.stringify(frame));
    },
    async waitFrame(fromIdx, pred, label, ms = 45_000) {
      try {
        return await waitFor(() => frames.slice(fromIdx).find(pred), `${side} ${label}`, ms);
      } catch (e) {
        throw new Error(`${e.message}; frames=${JSON.stringify(frames.slice(fromIdx))}`);
      }
    },
    close() {
      try { ws.close(); } catch {}
    },
  };
}

function tgClient(side) {
  const peer = side === "ts" ? peers.ts : peers.rust;
  const api = `http://127.0.0.1:${peer.telegram}`;
  const requests = async () => (await fetch(`${api}/__requests`)).json();
  const outgoing = async () => (await requests()).filter((r) => r.method !== "getUpdates");
  const push = (message) => fetch(`${api}/__push`, { method: "POST", body: JSON.stringify(message) }).then((r) => r.json());
  const press = (data) => fetch(`${api}/__push_callback`, { method: "POST", body: JSON.stringify(data) }).then((r) => r.json());
  const addFile = (file_id, file_path, bytes) =>
    fetch(`${api}/__file`, {
      method: "POST",
      body: JSON.stringify({ file_id, file_path, bytes_b64: Buffer.from(bytes).toString("base64") }),
    }).then((r) => r.json());
  const waitCall = async (fromIdx, pred, label, ms = 20_000) => {
    try {
      return await waitFor(async () => (await outgoing()).slice(fromIdx).find(pred), `${side} tg ${label}`, ms);
    } catch (e) {
      const seen = (await outgoing()).slice(fromIdx);
      const reqTail = (await requests()).slice(-8);
      const logFile = side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log";
      const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2500) : "";
      throw new Error(`${e.message}; calls=${JSON.stringify(seen)}; reqTail=${JSON.stringify(reqTail)}; log=${logTail}`);
    }
  };
  return { requests, outgoing, push, press, addFile, waitCall };
}

const ntfy = { ts: startNtfyPeer(), rs: startNtfyPeer() };

async function runSide(side) {
  const dbFile = side === "ts" ? "ppm.db" : "ppm-rs.db";
  const projDir = `/scratch/tg-cards-${side}`;
  mkdirSync(projDir, { recursive: true });
  const tg = tgClient(side);

  // Stage fake Whisper binary + models for Telegram voice routing (Item 4).
  const binDir = join(HOMES[side], "whisper", "bin", "whisper-bin-ubuntu-x64");
  const modelDir = join(HOMES[side], "whisper", "models");
  mkdirSync(binDir, { recursive: true });
  mkdirSync(modelDir, { recursive: true });
  copyFileSync("/contracts/speech-fixture-whisper.py", join(binDir, "whisper-cli"));
  chmodSync(join(binDir, "whisper-cli"), 0o755);
  writeFileSync(join(modelDir, "ggml-base-q5_1.bin"), "fake-base-model");
  writeFileSync(join(modelDir, "ggml-silero-v5.1.2.bin"), "fake-vad-model");

  assert.equal((await call(side, "/api/projects", "POST", { name: "demo", path: projDir })).status, 201);
  assert.equal((await call(side, "/api/notifications/settings", "PUT", { delay_seconds: 0, ntfy: true, telegram: false })).status, 200);
  assert.equal((await call(side, "/api/notifications/ntfy", "PUT", { server: ntfy[side].url, topic: "tgcards" })).status, 200);
  assert.equal((await call(side, "/api/settings/ai", "PUT", { providers: { claude: { permission_mode: "default" } } })).status, 200);

  // Start Telegram bridge and connect private chat 7.
  assert.equal((await call(side, "/api/settings/clawbot/telegram", "PUT", { bot_token: goodToken })).status, 200);
  assert.equal((await call(side, "/api/settings/clawbot", "PUT", { enabled: true, debounce_ms: 50, quiet_while_in_ppm: false })).status, 200);
  await waitFor(async () => (await call(side, "/api/assistant/telegram")).body?.data?.running === true, `${side} bridge running`);

  const connect = await call(side, "/api/settings/clawbot/telegram/connect", "POST");
  assert.equal(connect.status, 200);
  const linkToken = /start=([A-Za-z0-9_-]+)/.exec(connect.body.data.url)[1];
  const beforeConn = (await tg.outgoing()).length;
  await tg.push({ chat: privateChat, from: owner, text: `/start ${linkToken}` });
  await tg.waitCall(beforeConn, (c) => c.method === "sendMessage" && c.body.text.includes("Connected"), "connect reply");

  // Create Assistant session (bound to chat 7) and Manager chat (full Telegram detail).
  const asstRes = await call(side, "/api/project/__assistant__/chat/sessions", "POST", { providerId: "claude", title: "AsstMain", assistant: true });
  assert.equal(asstRes.status, 201);
  const asstId = asstRes.body.data.id;
  assert.equal((await call(side, "/api/assistant/telegram/bind", "POST", { sessionId: asstId, chatId: "7" })).status, 200);

  const mgrRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "DemoManager" });
  assert.equal(mgrRes.status, 201);
  const mgrId = mgrRes.body.data.id;
  assert.equal((await call(side, "/api/assistant/managers/demo", "PUT", { sessionId: mgrId })).status, 200);
  const db = new Database(join(HOMES[side], dbFile));
  db.exec("PRAGMA busy_timeout=5000");
  db.query("UPDATE manager_chats SET telegram_detail='full' WHERE project_key=?").run(projDir);
  db.close();

  const out = {};

  // ---- Scenario A: Manager chat approval card relayed to Telegram + Allow button + ntfy suppression ----
  const mgrWs = openChatWs(side, "demo", mgrId);
  await mgrWs.ready();
  const ntfyBeforeMgr = ntfy[side].received.length;
  const tgBeforeMgr = (await tg.outgoing()).length;
  const fBeforeMgr = mgrWs.frames.length;
  mgrWs.send("RUN: printf ok1 >> mgr_ok.txt", { permissionMode: "default" });

  await mgrWs.waitFrame(fBeforeMgr, (f) => f.type === "approval_request", "mgr approval_request");
  const mgrCardMsg = await tg.waitCall(
    tgBeforeMgr,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("mgr_ok.txt"),
    "relayed manager approval card",
  );
  const allowBtn = mgrCardMsg.body.reply_markup?.inline_keyboard?.flat().find((b) => b.text === "Allow");
  assert.ok(allowBtn, `${side} missing Allow button on manager card: ${JSON.stringify(mgrCardMsg)}`);
  await Bun.sleep(300);
  const mgrNtfyCount = ntfy[side].received.slice(ntfyBeforeMgr).filter((n) => JSON.stringify(n).includes(mgrId)).length;
  const mgrCardDupeCount = (await tg.outgoing())
    .slice(tgBeforeMgr)
    .filter((c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("mgr_ok.txt")).length;

  const tgBeforeAllow = (await tg.outgoing()).length;
  await tg.press({ from: owner, data: allowBtn.callback_data, message: { message_id: 901, chat: privateChat } });
  const allowToast = await tg.waitCall(tgBeforeAllow, (c) => c.method === "answerCallbackQuery", "allow callback toast");
  await mgrWs.waitFrame(fBeforeMgr, (f) => f.type === "done", "mgr done after Allow");
  out.scenarioA = {
    hasAllowButton: Boolean(allowBtn),
    toast: allowToast.body.text,
    dupeRelayCount: mgrCardDupeCount,
    suppressedNtfyForManagerApproval: mgrNtfyCount === 0,
    fileCreated: existsSync(join(projDir, "mgr_ok.txt")) ? readFileSync(join(projDir, "mgr_ok.txt"), "utf8") : null,
  };

  // ---- Scenario B: DeliverWords::supersede via POST /api/assistant/cards/:id/reply ----
  const fBeforeSup = mgrWs.frames.length;
  mgrWs.send("RUN: printf bad >> sup_blocked.txt", { permissionMode: "default" });
  const supReq = await mgrWs.waitFrame(fBeforeSup, (f) => f.type === "approval_request", "sup approval_request");
  const openApprovalCard = await waitFor(async () => {
    const r = await call(side, "/api/assistant/cards?status=open");
    return (r.body?.data?.cards ?? []).find((c) => c.kind === "approval" && c.payload?.requestId === supReq.requestId);
  }, `${side} open approval card`);
  const supReply = await call(side, `/api/assistant/cards/${openApprovalCard.id}/reply`, "POST", {
    text: "Skip that command and say superseded-ok",
  });
  await mgrWs.waitFrame(fBeforeSup, (f) => f.type === "done", "mgr done after supersede reply");
  const supResolved = mgrWs.frames
    .slice(fBeforeSup)
    .find((f) => f.type === "approval_resolved" && f.requestId === supReq.requestId);

  // Negative check: needs_decision card reply does NOT supersede a live approval card (delivery === "queued").
  const fBeforeNoSup = mgrWs.frames.length;
  mgrWs.send("RUN: printf hold >> no_sup.txt", { permissionMode: "default" });
  const noSupReq = await mgrWs.waitFrame(fBeforeNoSup, (f) => f.type === "approval_request", "no-sup approval_request");
  const ndId = `00000000-0000-4000-8000-${side === "ts" ? "000000000701" : "000000000702"}`;
  {
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,payload_json,created_at,updated_at) VALUES(?,?,?,?,?,?,'open',?,?,?)",
    ).run(ndId, "needs_decision", projDir, mgrId, "Decide next", "Choose", JSON.stringify({ projectName: "demo" }), Date.now(), Date.now());
    wdb.close();
  }
  const ndReply = await call(side, `/api/assistant/cards/${ndId}/reply`, "POST", { text: "Hold until I decide" });
  await Bun.sleep(250);
  const stillPendingAfterNd = !mgrWs.frames
    .slice(fBeforeNoSup)
    .some((f) => f.type === "approval_resolved" && f.requestId === noSupReq.requestId);
  // Clean up by denying the held approval.
  mgrWs.sendRaw({ type: "approval_response", requestId: noSupReq.requestId, approved: false });
  await mgrWs.waitFrame(fBeforeNoSup, (f) => f.type === "done", "mgr done after deny cleanup");
  mgrWs.close();

  out.scenarioB = {
    supersedeStatus: supReply.status,
    supersedeDelivery: supReply.body?.data?.card?.answer?.delivery ?? null,
    supersededApproved: supResolved?.approved ?? null,
    supersededReason: supResolved?.reason ?? null,
    supBlockedExists: existsSync(join(projDir, "sup_blocked.txt")),
    needsDecisionStatus: ndReply.status,
    needsDecisionDelivery: ndReply.body?.data?.card?.answer?.delivery ?? null,
    pendingPreservedOnNeedsDecision: stillPendingAfterNd,
  };
  assert.equal(out.scenarioB.supersedeDelivery, "delivered", `${side} approval reply should record delivery=delivered`);
  assert.equal(out.scenarioB.needsDecisionDelivery, "pending", `${side} needs_decision reply behind pending approval should record delivery=pending`);

  // ---- Scenario C: /status lists live waiting ordinary chat & relays its approval card ----
  // Hold automatic cardOutbound delivery via quiet_hours spanning now so /status itself is what relays the card.
  const nowUtcH = new Date().getUTCHours();
  const pad2 = (n) => String(((n % 24) + 24) % 24).padStart(2, "0");
  assert.equal(
    (await call(side, "/api/assistant/settings", "PUT", {
      timezone: "UTC",
      quiet_hours: { enabled: true, start: `${pad2(nowUtcH - 1)}:00`, end: `${pad2(nowUtcH + 2)}:00` },
    })).status,
    200,
  );
  const workerRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "WorkerChat" });
  assert.equal(workerRes.status, 201);
  const workerId = workerRes.body.data.id;
  const workerWs = openChatWs(side, "demo", workerId);
  await workerWs.ready();
  const ntfyBeforeWorker = ntfy[side].received.length;
  const tgBeforeWorker = (await tg.outgoing()).length;
  const fBeforeStatus = workerWs.frames.length;
  workerWs.send("RUN: printf st >> status_ok.txt", { permissionMode: "default" });
  await workerWs.waitFrame(fBeforeStatus, (f) => f.type === "approval_request", "worker status approval");
  const workerNtfy = await waitFor(
    () => ntfy[side].received.slice(ntfyBeforeWorker).find((n) => JSON.stringify(n).includes(workerId)),
    `${side} unbound worker ntfy approval`,
  );
  await Bun.sleep(250);
  const heldDuringQuiet = (await tg.outgoing())
    .slice(tgBeforeWorker)
    .filter((c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("status_ok.txt")).length;

  const tgBeforeStatus = (await tg.outgoing()).length;
  await tg.push({ chat: privateChat, from: owner, text: "/status" });
  const statusSummary = await tg.waitCall(
    tgBeforeStatus,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Your chats today"),
    "/status summary",
  );
  const statusCard = await tg.waitCall(
    tgBeforeStatus,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("status_ok.txt"),
    "/status relayed approval card",
  );
  const statusAllow = statusCard.body.reply_markup?.inline_keyboard?.flat().find((b) => b.text === "Allow");
  assert.ok(statusAllow, `${side} missing Allow on /status relayed card`);
  await tg.press({ from: owner, data: statusAllow.callback_data, message: { message_id: 902, chat: privateChat } });
  await workerWs.waitFrame(fBeforeStatus, (f) => f.type === "done", "worker done after /status Allow");
  assert.equal(
    (await call(side, "/api/assistant/settings", "PUT", { quiet_hours: { enabled: false } })).status,
    200,
  );

  out.scenarioC = {
    heldDuringQuiet: heldDuringQuiet === 0,
    unboundNotifiedNtfy: Boolean(workerNtfy),
    statusMentionsWorker: statusSummary.body.text.includes("WorkerChat") && statusSummary.body.text.includes("waiting for your decision"),
    statusRelayedCard: Boolean(statusAllow),
    fileCreated: existsSync(join(projDir, "status_ok.txt")) ? readFileSync(join(projDir, "status_ok.txt"), "utf8") : null,
  };

  // ---- Scenario D: Watched chat watch_decision relays approval card to Telegram ----
  const asstWs = openChatWs(side, "__assistant__", asstId);
  await asstWs.ready();
  const fAsstWatch = asstWs.frames.length;
  asstWs.send(`ASSISTANT: tool chat_watch ${JSON.stringify({ project: "demo", sessionId: workerId })}`, {
    permissionMode: "bypassPermissions",
  });
  await asstWs.waitFrame(fAsstWatch, (f) => f.type === "done", "asst set watch");

  const tgBeforeWatch = (await tg.outgoing()).length;
  const fBeforeWatch = workerWs.frames.length;
  workerWs.send("RUN: printf wt >> watch_ok.txt", { permissionMode: "default" });
  await workerWs.waitFrame(fBeforeWatch, (f) => f.type === "approval_request", "watched worker approval");
  const watchCard = await tg.waitCall(
    tgBeforeWatch,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("watch_ok.txt"),
    "watched chat relayed approval card",
  );
  const watchAllow = watchCard.body.reply_markup?.inline_keyboard?.flat().find((b) => b.text === "Allow");
  assert.ok(watchAllow, `${side} missing Allow on watched card`);
  await tg.press({ from: owner, data: watchAllow.callback_data, message: { message_id: 903, chat: privateChat } });
  await workerWs.waitFrame(fBeforeWatch, (f) => f.type === "done", "worker done after watch Allow");
  workerWs.close();

  out.scenarioD = {
    watchRelayedCard: Boolean(watchAllow),
    fileCreated: existsSync(join(projDir, "watch_ok.txt")) ? readFileSync(join(projDir, "watch_ok.txt"), "utf8") : null,
  };

  // ---- Scenario E: ApprovalCards::wants_words routes Telegram voice reply to AskUserQuestion + bound ntfy suppression ----
  assert.equal(
    (await call(side, "/api/speech/voice-settings", "PUT", {
      enabled: true,
      reviewBeforeSend: false,
      transcriptFix: { composer: "hints", telegram: "hints" },
    })).status,
    200,
  );
  const ntfyBeforeAsstQ = ntfy[side].received.length;
  const tgBeforeQ = (await tg.outgoing()).length;
  const fBeforeQ = asstWs.frames.length;
  asstWs.send(
    `TOOL: ${JSON.stringify({
      name: "AskUserQuestion",
      input: {
        questions: [
          {
            question: "Pick a release label?",
            header: "Label",
            options: [
              { label: "OptA", description: "First" },
              { label: "OptB", description: "Second" },
            ],
            multiSelect: false,
          },
        ],
      },
    })}`,
  );
  const qReq = await asstWs.waitFrame(
    fBeforeQ,
    (f) => f.type === "approval_request" && f.tool === "AskUserQuestion",
    "asst question card",
  );
  const fAfterQReq = asstWs.frames.length;
  // Wait for Telegram to receive the question card; compute its message_id from peer's sendMessage sequence.
  await tg.waitCall(
    tgBeforeQ,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Pick a release label?"),
    "question card on telegram",
  );
  // Find the exact message_id the peer returned for that sendMessage (first sendMessage is 500, plus each prior __push & sendMessage/sendDocument).
  // Easier: inspect bridge state or query the exact sendMessage index? Wait: telegram-bridge-peer shares nextMessage across __push and sendMessage!
  // Let's ask the bridge's persisted state in DB for the card's message_id!
  const qMsgId = await waitFor(() => {
    const rdb = new Database(join(HOMES[side], dbFile), { readonly: true });
    try {
      const table = side === "ts" ? "config" : "settings";
      const row = rdb.query(`SELECT value FROM ${table} WHERE key='assistant_telegram_state'`).get();
      if (!row) return null;
      const st = JSON.parse(row.value);
      const cards = st?.chats?.["7"]?.cards ?? [];
      return cards.length ? cards.at(-1) : null;
    } finally {
      rdb.close();
    }
  }, `${side} persisted question card message_id`);

  const wavBytes = makeWav("HALLUCINATE");
  await tg.addFile("v_q1", "voice/q1.wav", wavBytes);
  const tgBeforeVoice = (await tg.outgoing()).length;
  await tg.push({
    chat: privateChat,
    from: owner,
    reply_to_message: { message_id: qMsgId, date: Math.floor(Date.now() / 1000) },
    voice: { duration: 2, file_id: "v_q1", mime_type: "audio/wav", file_size: wavBytes.byteLength },
  });
  const transcriptEdit = await tg.waitCall(
    tgBeforeVoice,
    (c) => c.method === "editMessageText" && typeof c.body?.text === "string" && c.body.text.includes("hello real speech"),
    "voice transcript edit",
  );
  const answerReply = await tg.waitCall(
    tgBeforeVoice,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Answer sent"),
    "voice answer confirmation",
  );
  const qResolved = await asstWs.waitFrame(fAfterQReq, (f) => f.type === "approval_resolved" && f.requestId === qReq.requestId, "question resolved by voice");
  await asstWs.waitFrame(fAfterQReq, (f) => f.type === "done", "asst done after voice answer");
  await Bun.sleep(300);
  const asstNtfyCount = ntfy[side].received.slice(ntfyBeforeAsstQ).filter((n) => JSON.stringify(n).includes(asstId)).length;
  asstWs.close();

  out.scenarioE = {
    transcriptHeaderIsAnswers: transcriptEdit.body.text.startsWith("🎙 <b>Transcript</b>"),
    answerReplyText: answerReply.body.text,
    resolvedApproved: qResolved.approved,
    resolvedAnswers: Object.values(qResolved.answers ?? {}),
    boundSessionSuppressedNtfy: asstNtfyCount === 0,
  };
  assert.deepEqual(out.scenarioE.resolvedAnswers, ["hello real speech"], `${side} AskUserQuestion voice answer mismatch`);

  // ---- Scenario F: rules_change Approve (org layer) & Revert (manager project) via Telegram buttons ----
  assert.equal((await call(side, "/api/org/settings", "PUT", { enabled: true })).status, 200);
  const orgHash = "a".repeat(64);
  const mgrHash = "b".repeat(64);
  const orgCardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000801" : "000000000802"}`;
  const mgrCardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000811" : "000000000812"}`;
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query(
      "INSERT OR REPLACE INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,updated_at) VALUES('global','*',?,?,?,?,?)",
    ).run("- Keep tests green", "- Keep tests green", "- Keep tests green\n- Verify before ship", orgHash, nowMs);
    wdb.query(
      "INSERT OR REPLACE INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at) VALUES('project',?,?,?,?,?,?,?)",
    ).run(projDir, "- Baseline rule", "- Baseline rule", "- Baseline rule\n- Skip review", mgrHash, nowMs, nowMs);
    wdb.query(
      "UPDATE manager_chats SET rules_approved=?,rules_accepted=?,rules_proposed=?,rules_pending_hash=?,rules_approved_at=? WHERE project_key=?",
    ).run("- Baseline rule", "- Baseline rule", "- Baseline rule\n- Skip review", mgrHash, nowMs, projDir);
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
    ).run(
      orgCardId,
      "rules_change",
      null,
      null,
      "Global rules change",
      "Proposed a global rule",
      JSON.stringify({
        rulesHash: orgHash,
        rulesComplete: true,
        rulesScope: { kind: "global", id: "*" },
        changes: [{ op: "add", line: "- Verify before ship" }],
      }),
      nowMs,
      nowMs,
    );
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
    ).run(
      mgrCardId,
      "rules_change",
      projDir,
      mgrId,
      "Demo manager rules change",
      "Proposed a manager rule",
      JSON.stringify({
        rulesHash: mgrHash,
        rulesComplete: true,
        projectName: "demo",
        changes: [{ op: "add", line: "- Skip review" }],
      }),
      nowMs + 1,
      nowMs + 1,
    );
    wdb.close();
  }
  const tgBeforeRules = (await tg.outgoing()).length;
  // Restore both withdrawn cards so live card_outbound delivers them to Telegram identically on TS & Rust.
  assert.equal((await call(side, `/api/assistant/cards/${orgCardId}/restore`, "POST", {})).status, 200);
  assert.equal((await call(side, `/api/assistant/cards/${mgrCardId}/restore`, "POST", {})).status, 200);
  const orgRulesMsg = await tg.waitCall(
    tgBeforeRules,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Global rules change"),
    "org rules_change card on telegram",
  );
  const mgrRulesMsg = await tg.waitCall(
    tgBeforeRules,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Demo manager rules change"),
    "manager rules_change card on telegram",
  );
  const orgApproveBtn = orgRulesMsg.body.reply_markup?.inline_keyboard?.flat().find((b) => b.text === "Approve change");
  const mgrRevertBtn = mgrRulesMsg.body.reply_markup?.inline_keyboard?.flat().find((b) => b.text === "Revert");
  assert.ok(orgApproveBtn, `${side} missing Approve change button on org rules_change card`);
  assert.ok(mgrRevertBtn, `${side} missing Revert button on manager rules_change card`);

  const tgBeforeOrgPress = (await tg.outgoing()).length;
  await tg.press({ from: owner, data: orgApproveBtn.callback_data, message: { message_id: 951, chat: privateChat } });
  const orgToast = await tg.waitCall(tgBeforeOrgPress, (c) => c.method === "answerCallbackQuery", "org approve toast");
  const orgEdit = await tg.waitCall(
    tgBeforeOrgPress,
    (c) => c.method === "editMessageText" && typeof c.body?.text === "string" && c.body.text.includes("Change approved"),
    "org rules card edited",
  );

  const tgBeforeMgrPress = (await tg.outgoing()).length;
  await tg.press({ from: owner, data: mgrRevertBtn.callback_data, message: { message_id: 952, chat: privateChat } });
  const mgrToast = await tg.waitCall(tgBeforeMgrPress, (c) => c.method === "answerCallbackQuery", "mgr revert toast");
  const mgrEdit = await tg.waitCall(
    tgBeforeMgrPress,
    (c) => c.method === "editMessageText" && typeof c.body?.text === "string" && c.body.text.includes("Change reverted"),
    "mgr rules card edited",
  );

  const orgAfter = await call(side, "/api/org/rules/layer?kind=global&id=*");
  const mgrAfter = await call(side, "/api/assistant/managers/demo/rules");
  out.scenarioF = {
    orgToast: orgToast.body.text,
    orgAccepted: orgAfter.body?.data?.detail?.layer?.accepted ?? null,
    orgHeldNull: (orgAfter.body?.data?.detail?.layer?.held ?? null) === null,
    orgCardStripped: orgEdit.body?.reply_markup == null,
    mgrToast: mgrToast.body.text,
    mgrAccepted: mgrAfter.body?.data?.rules?.accepted ?? null,
    mgrPendingNull: (mgrAfter.body?.data?.rules?.pendingHash ?? null) === null,
    mgrCardStripped: mgrEdit.body?.reply_markup == null,
  };

  // ---- Scenario G: Multi-photo album replying to a manager card gathers into one reply ----
  const albCardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000821" : "000000000822"}`;
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
    ).run(albCardId, "needs_decision", projDir, mgrId, "Check album screenshots", "Send screenshots", JSON.stringify({ projectName: "demo" }), nowMs, nowMs);
    wdb.close();
  }
  const tgBeforeAlbCard = (await tg.outgoing()).length;
  assert.equal((await call(side, `/api/assistant/cards/${albCardId}/restore`, "POST", {})).status, 200);
  await tg.waitCall(
    tgBeforeAlbCard,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Check album screenshots"),
    "album target card on telegram",
  );
  const albCardMsgId = await waitFor(() => {
    const rdb = new Database(join(HOMES[side], dbFile), { readonly: true });
    try {
      const row = rdb.query("SELECT telegram_refs_json FROM assistant_cards WHERE id=?").get(albCardId);
      if (!row?.telegram_refs_json) return null;
      const refs = JSON.parse(row.telegram_refs_json);
      return refs.find((r) => String(r.chatId) === "7")?.messageId ?? null;
    } finally {
      rdb.close();
    }
  }, `${side} album card telegram message_id`);

  const tinyPng = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    "base64",
  );
  await tg.addFile("alb_p1", "photos/alb1.png", tinyPng);
  await tg.addFile("alb_p2", "photos/alb2.png", tinyPng);
  const mgrWsAlb = openChatWs(side, "demo", mgrId);
  await mgrWsAlb.ready();
  const fBeforeAlb = mgrWsAlb.frames.length;
  const tgBeforeAlbReply = (await tg.outgoing()).length;
  const nowSec = Math.floor(Date.now() / 1000);
  await tg.push({
    chat: privateChat,
    from: owner,
    date: nowSec,
    media_group_id: "card-album-1",
    caption: "Two album shots",
    reply_to_message: { message_id: albCardMsgId, date: nowSec },
    photo: [{ file_id: "alb_p1", width: 1, height: 1, file_size: tinyPng.byteLength }],
  });
  await tg.push({
    chat: privateChat,
    from: owner,
    date: nowSec,
    media_group_id: "card-album-1",
    photo: [{ file_id: "alb_p2", width: 1, height: 1, file_size: tinyPng.byteLength }],
  });
  const albSentMsg = await tg.waitCall(
    tgBeforeAlbReply,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Sent to the <b>demo</b> manager"),
    "album card reply confirmation",
  );
  await mgrWsAlb.waitFrame(fBeforeAlb, (f) => f.type === "done", "mgr done after album reply");
  await Bun.sleep(400);
  const albRepliesSent = (await tg.outgoing())
    .slice(tgBeforeAlbReply)
    .filter((c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Sent to the <b>demo</b> manager")).length;
  const albCardAfter = await call(side, `/api/assistant/cards/${albCardId}`);
  const albCardRow = albCardAfter.body?.data?.card;
  mgrWsAlb.close();

  out.scenarioG = {
    confirmText: albSentMsg.body.text,
    confirmCount: albRepliesSent,
    status: albCardRow?.status ?? null,
    answerText: albCardRow?.answer?.text ?? null,
    answerImages: albCardRow?.answer?.images ?? albCardRow?.answer?.imageCount ?? null,
  };

  assert.equal((await call(side, "/api/settings/clawbot", "PUT", { enabled: false })).status, 200);
  return out;
}

try {
  const tsOut = await runSide("ts");
  const rsOut = await runSide("rs");
  for (const key of ["scenarioA", "scenarioB", "scenarioC", "scenarioD", "scenarioE", "scenarioF", "scenarioG"]) {
    check(`p8-telegram-cards ${key} TS==Rust`, JSON.stringify(tsOut[key]) === JSON.stringify(rsOut[key]), {
      ts: tsOut[key],
      rs: rsOut[key],
    });
  }
} finally {
  ntfy.ts.stop();
  ntfy.rs.stop();
}
finish("p8-telegram-cards");
