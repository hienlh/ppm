// Paired Telegram card-relay contract (TS == Rust) for ppm/15 Family 10:
// 1. Relay::overdue sends a loud waiting notice after PPM_APPROVAL_OVERDUE_MS without recording a ref.
// 2. superseded_thread threads a replacement card under the replaced card's Telegram message_id.
// 3. A 400-refused card send persists identical 300-char assistant_cards.outbound_error in SQLite.
// 4. A dropped reply-threaded card after follow-up asked threaded_in emits send_pointer under the reply.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { call, check, finish, HOMES, PORTS, tokens } from "./basic-lib.mjs";

const peers = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const goodToken = "123456789:" + "B".repeat(35);
const owner = { id: 7, first_name: "Ann", username: "ann" };
const privateChat = { id: 7, type: "private" };

async function waitFor(fn, label, timeoutMs = 30_000) {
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
    async waitFrame(fromIdx, pred, label, ms = 30_000) {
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
  const script = (method, answers) =>
    fetch(`${api}/__script`, { method: "POST", body: JSON.stringify({ method, answers }) }).then((r) => r.json());
  const waitCall = async (fromIdx, pred, label, ms = 20_000) => {
    try {
      return await waitFor(async () => (await outgoing()).slice(fromIdx).find(pred), `${side} tg ${label}`, ms);
    } catch (e) {
      const seen = (await outgoing()).slice(fromIdx);
      const logFile = side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log";
      const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2500) : "";
      throw new Error(`${e.message}; calls=${JSON.stringify(seen)}; log=${logTail}`);
    }
  };
  return { requests, outgoing, push, script, waitCall };
}

function normalizeHtml(html, sessionId) {
  return html
    .replace(/http:\/\/localhost:\d+/g, "http://localhost:PORT")
    .replaceAll(sessionId, "SESSION_ID")
    .replace(/since \d{2}:\d{2}/g, "since HH:MM");
}

function readCardDb(side, dbFile, sql, ...args) {
  const rdb = new Database(join(HOMES[side], dbFile), { readonly: true });
  try {
    rdb.exec("PRAGMA busy_timeout=5000");
    return rdb.query(sql).get(...args);
  } finally {
    rdb.close();
  }
}

async function runSide(side) {
  const dbFile = side === "ts" ? "ppm.db" : "ppm-rs.db";
  const projDir = `/scratch/tg-cards-rest-${side}`;
  mkdirSync(projDir, { recursive: true });
  const tg = tgClient(side);

  assert.equal((await call(side, "/api/projects", "POST", { name: "demo", path: projDir })).status, 201);
  assert.equal((await call(side, "/api/settings/ai", "PUT", { providers: { claude: { permission_mode: "default" } } })).status, 200);
  assert.equal((await call(side, "/api/assistant/settings", "PUT", { timezone: "UTC" })).status, 200);

  // Start Telegram bridge and connect private chat 7 (leaving Assistant session unbound so it never mirrors noise to chat 7).
  assert.equal((await call(side, "/api/settings/clawbot/telegram", "PUT", { bot_token: goodToken })).status, 200);
  assert.equal((await call(side, "/api/settings/clawbot", "PUT", { enabled: true, debounce_ms: 50, quiet_while_in_ppm: false })).status, 200);
  await waitFor(async () => (await call(side, "/api/assistant/telegram")).body?.data?.running === true, `${side} bridge running`);

  const connect = await call(side, "/api/settings/clawbot/telegram/connect", "POST");
  assert.equal(connect.status, 200);
  const linkToken = /start=([A-Za-z0-9_-]+)/.exec(connect.body.data.url)[1];
  const beforeConn = (await tg.outgoing()).length;
  await tg.push({ chat: privateChat, from: owner, text: `/start ${linkToken}` });
  await tg.waitCall(beforeConn, (c) => c.method === "sendMessage" && c.body.text.includes("Connected"), "connect reply");

  // Manager chat with full Telegram detail.
  const mgrRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "DemoManager" });
  assert.equal(mgrRes.status, 201);
  const mgrId = mgrRes.body.data.id;
  assert.equal((await call(side, "/api/assistant/managers/demo", "PUT", { sessionId: mgrId })).status, 200);
  {
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query("UPDATE manager_chats SET telegram_detail='full' WHERE project_key=?").run(projDir);
    wdb.close();
  }

  const out = {};

  // ---- Scenario 1: Relay::overdue waiting notice after PPM_APPROVAL_OVERDUE_MS ----
  const mgrWs = openChatWs(side, "demo", mgrId);
  await mgrWs.ready();
  const tgBeforeOd = (await tg.outgoing()).length;
  const fBeforeOd = mgrWs.frames.length;
  mgrWs.send("RUN: printf od >> overdue_ok.txt", { permissionMode: "default" });
  const odReq = await mgrWs.waitFrame(fBeforeOd, (f) => f.type === "approval_request", "overdue approval_request");
  await tg.waitCall(
    tgBeforeOd,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("overdue_ok.txt"),
    "initial approval card before overdue",
  );
  const odCard = await waitFor(async () => {
    const r = await call(side, "/api/assistant/cards?status=open");
    return (r.body?.data?.cards ?? []).find((c) => c.kind === "approval" && c.payload?.requestId === odReq.requestId);
  }, `${side} open approval card for overdue`);
  const refsBeforeOd = JSON.parse(
    readCardDb(side, dbFile, "SELECT telegram_refs_json FROM assistant_cards WHERE id=?", odCard.id)?.telegram_refs_json ?? "[]",
  ).length;

  const odNotice = await tg.waitCall(
    tgBeforeOd,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Still waiting for you since"),
    "overdue waiting notice",
    15_000,
  );
  await Bun.sleep(200);
  const odCardAfter = (await call(side, `/api/assistant/cards/${odCard.id}`)).body?.data?.card;
  const waitingSince = odCardAfter?.payload?.waitingSince;
  const expectedUtcClock = typeof waitingSince === "number" ? new Date(waitingSince).toISOString().slice(11, 16) : null;
  const refsAfterOd = JSON.parse(
    readCardDb(side, dbFile, "SELECT telegram_refs_json FROM assistant_cards WHERE id=?", odCard.id)?.telegram_refs_json ?? "[]",
  ).length;

  mgrWs.sendRaw({ type: "approval_response", requestId: odReq.requestId, approved: false });
  await mgrWs.waitFrame(fBeforeOd, (f) => f.type === "done", "mgr done after overdue deny");
  mgrWs.close();

  out.scenario1_overdue = {
    clockMatchesWaitingSince: Boolean(expectedUtcClock && odNotice.body.text.includes(`since ${expectedUtcClock}`)),
    normalizedText: normalizeHtml(odNotice.body.text, mgrId),
    loud: odNotice.body.disable_notification !== true,
    hasNoMarkup: odNotice.body.reply_markup == null,
    refCountUnchanged: refsAfterOd === refsBeforeOd,
  };

  // Switch to a fresh bypassPermissions manager session for Scenarios 2–4 so VAULTTOOL report_to_assistant runs without a permission prompt.
  assert.equal((await call(side, "/api/settings/ai", "PUT", { providers: { claude: { permission_mode: "bypassPermissions" } } })).status, 200);
  const mgr2Res = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "DemoManager2" });
  assert.equal(mgr2Res.status, 201);
  const mgr2Id = mgr2Res.body.data.id;
  assert.equal((await call(side, "/api/assistant/managers/demo", "PUT", { sessionId: mgr2Id })).status, 200);
  {
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query("UPDATE manager_chats SET telegram_detail='full' WHERE project_key=?").run(projDir);
    wdb.close();
  }
  const mgr2Ws = openChatWs(side, "demo", mgr2Id);
  await mgr2Ws.ready();

  // ---- Scenario 2: superseded_thread replies under replaced card's Telegram message_id ----
  const oldCardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000901" : "000000000902"}`;
  const newCardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000911" : "000000000912"}`;
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
    ).run(oldCardId, "needs_decision", projDir, mgr2Id, "Original plan", "First draft", JSON.stringify({ projectName: "demo" }), nowMs, nowMs);
    wdb.close();
  }
  const tgBeforeOld = (await tg.outgoing()).length;
  assert.equal((await call(side, `/api/assistant/cards/${oldCardId}/restore`, "POST", {})).status, 200);
  await tg.waitCall(
    tgBeforeOld,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Original plan"),
    "original card on telegram",
  );
  const oldMsgId = await waitFor(() => {
    const row = readCardDb(side, dbFile, "SELECT telegram_refs_json FROM assistant_cards WHERE id=?", oldCardId);
    if (!row?.telegram_refs_json) return null;
    return JSON.parse(row.telegram_refs_json).find((r) => String(r.chatId) === "7" && !r.followUp)?.messageId ?? null;
  }, `${side} old card telegram message_id`);

  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
    ).run(
      newCardId,
      "needs_decision",
      projDir,
      mgr2Id,
      "Updated plan",
      "Replaces original",
      JSON.stringify({ projectName: "demo", supersedes: [{ id: oldCardId, title: "Original plan" }] }),
      nowMs,
      nowMs,
    );
    wdb.close();
  }
  const tgBeforeNew = (await tg.outgoing()).length;
  assert.equal((await call(side, `/api/assistant/cards/${newCardId}/restore`, "POST", {})).status, 200);
  const newCardMsg = await tg.waitCall(
    tgBeforeNew,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Updated plan"),
    "superseded replacement card on telegram",
  );
  const newMsgId = await waitFor(() => {
    const row = readCardDb(side, dbFile, "SELECT telegram_refs_json FROM assistant_cards WHERE id=?", newCardId);
    if (!row?.telegram_refs_json) return null;
    return JSON.parse(row.telegram_refs_json).find((r) => String(r.chatId) === "7" && !r.followUp)?.messageId ?? null;
  }, `${side} new card telegram message_id`);

  out.scenario2_superseded = {
    repliesToOldCard: newCardMsg.body?.reply_parameters?.message_id === oldMsgId,
    allowSendingWithoutReply: newCardMsg.body?.reply_parameters?.allow_sending_without_reply === true,
    disableNotification: newCardMsg.body?.disable_notification ?? false,
  };

  // ---- Scenario 3: Dropped send (HTTP 400) records identical 300-char outbound_error in SQLite ----
  const dropCardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000921" : "000000000922"}`;
  const longDesc = "Bad Request: " + "e".repeat(320);
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query(
      "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
    ).run(dropCardId, "needs_decision", projDir, mgr2Id, "Will be refused", "Body", JSON.stringify({ projectName: "demo" }), nowMs, nowMs);
    wdb.close();
  }
  await tg.script("sendMessage", [{ status: 400, body: { ok: false, error_code: 400, description: longDesc } }]);
  assert.equal((await call(side, `/api/assistant/cards/${dropCardId}/restore`, "POST", {})).status, 200);
  const droppedRow = await waitFor(() => {
    const row = readCardDb(side, dbFile, "SELECT outbound_error, telegram_refs_json FROM assistant_cards WHERE id=?", dropCardId);
    return row?.outbound_error ? row : null;
  }, `${side} outbound_error stored on 400 refusal`);

  out.scenario3_outboundError = {
    error: droppedRow.outbound_error,
    length: droppedRow.outbound_error.length,
    refsEmpty: droppedRow.telegram_refs_json == null,
  };
  assert.equal(out.scenario3_outboundError.error, `400 ${longDesc}`.slice(0, 300), `${side} outbound_error mismatch`);

  // ---- Scenario 4: Dropped threaded reply card after follow-up asked threaded_in emits send_pointer ----
  // Call 1 = "Sent to the demo manager." confirmation (200 OK).
  // Call 2 = manager's new report card (429 retry_after=1s -> turn finishes & follow-up marks threaded_in asked=true).
  // Call 3 = retried report card after 1s (400 refusal -> on_dropped fires send_pointer + stores outbound_error).
  const userReplyMsgId = 8888;
  await tg.script("sendMessage", [
    { status: 200, body: { ok: true, result: { message_id: 9101 } } },
    { status: 429, body: { ok: false, error_code: 429, description: "Too Many Requests: retry after 1", parameters: { retry_after: 1 } } },
    { status: 400, body: { ok: false, error_code: 400, description: "Bad Request: threaded card refused" } },
  ]);
  const fBeforePtr = mgr2Ws.frames.length;
  const tgBeforePtr = (await tg.outgoing()).length;
  const nowSec = Math.floor(Date.now() / 1000);
  await tg.push({
    message_id: userReplyMsgId,
    chat: privateChat,
    from: owner,
    date: nowSec,
    reply_to_message: { message_id: newMsgId, date: nowSec },
    text:
      "Please report a card\nVAULTTOOL: " +
      JSON.stringify({
        name: "report_to_assistant",
        // Rust asks what OK does on a card with no choices and no draft; the TS reference refuses `does`.
        input: { kind: "needs_decision", title: "Pointer fallback card", body: "Need a decision", ...(side === "rs" ? { does: "Closes the pointer test" } : {}) },
      }),
  });
  await mgr2Ws.waitFrame(fBeforePtr, (f) => f.type === "done", "mgr done after VAULTTOOL report_to_assistant");
  const ptrMsg = await tg.waitCall(
    tgBeforePtr,
    (c) =>
      c.method === "sendMessage" &&
      typeof c.body?.text === "string" &&
      c.body.text.includes("↩ The manager answered with a new card:") &&
      c.body.text.includes("Pointer fallback card"),
    "fallback card pointer after dropped threaded card",
    20_000,
  );
  const ptrCardRow = await waitFor(() => {
    const row = readCardDb(side, dbFile, "SELECT outbound_error FROM assistant_cards WHERE title=?", "Pointer fallback card");
    return row?.outbound_error ? row : null;
  }, `${side} pointer card outbound_error`);
  mgr2Ws.close();

  out.scenario4_droppedPointer = {
    replyToUserMsg: ptrMsg.body?.reply_parameters?.message_id === userReplyMsgId,
    loud: ptrMsg.body?.disable_notification !== true,
    normalizedText: normalizeHtml(ptrMsg.body.text, mgr2Id),
    outboundError: ptrCardRow.outbound_error,
  };

  assert.equal((await call(side, "/api/settings/clawbot", "PUT", { enabled: false })).status, 200);
  return out;
}

const tsOut = await runSide("ts");
const rsOut = await runSide("rs");
for (const key of ["scenario1_overdue", "scenario2_superseded", "scenario3_outboundError", "scenario4_droppedPointer"]) {
  check(`p8-telegram-cards-rest ${key} TS==Rust`, JSON.stringify(tsOut[key]) === JSON.stringify(rsOut[key]), {
    ts: tsOut[key],
    rs: rsOut[key],
  });
}
finish("p8-telegram-cards-rest");
