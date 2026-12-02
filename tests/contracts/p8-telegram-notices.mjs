// Paired contract: Telegram silent-send card reminders + DB & Vault notices (TS == Rust).
// Runs inside bwrap via run-p1.sh p8-telegram-notices with fake Telegram API and PPM_TELEGRAM_QUIET_MS=2500.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { Database } from "bun:sqlite";
import { call, HOMES, PORTS, tokens as TOKENS } from "./basic-lib.mjs";

const PEERS = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const BOT_TOKEN = "123456:AAFakeToken01234567890123456789012345";
const dbFileOf = (side) => (side === "ts" ? "ppm.db" : "ppm-rs.db");

async function waitFor(fn, label, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    last = await fn();
    if (last) return last;
    await Bun.sleep(60);
  }
  throw new Error(`timed out waiting for ${label} (last=${JSON.stringify(last)})`);
}

function peerFor(side) {
  const peer = side === "ts" ? PEERS.ts : PEERS.rust;
  const api = `http://127.0.0.1:${peer.telegram}`;
  const requests = async () => (await fetch(`${api}/__requests`)).json();
  const outgoing = async () => (await requests()).filter((r) => r.method !== "getUpdates");
  return {
    outgoing,
    async push(msg) {
      await fetch(`${api}/__push`, {
        method: "POST",
        body: JSON.stringify(msg),
      });
    },
    async waitCall(since, pred, label, timeoutMs = 15000) {
      try {
        return await waitFor(async () => (await outgoing()).slice(since).find(pred), `${side} tg ${label}`, timeoutMs);
      } catch (e) {
        const seen = (await outgoing()).slice(since).map((c) => ({ method: c.method, body: c.body }));
        const logFile = side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log";
        const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2000) : "";
        throw new Error(`${e.message}; seen=${JSON.stringify(seen)}; log=${logTail}`);
      }
    },
  };
}

function normUrls(text, port, sid, itemId) {
  let out = String(text ?? "")
    .replaceAll(`http://localhost:${port}`, "http://localhost:PORT")
    .replaceAll(`http://127.0.0.1:${port}`, "http://localhost:PORT");
  if (sid) out = out.replaceAll(sid, "SID");
  if (itemId) out = out.replaceAll(itemId, "ITEM_ID");
  return out;
}

async function setupBridge(side, tg) {
  const bot = await call(side, "/api/settings/clawbot/telegram", "PUT", { bot_token: BOT_TOKEN });
  assert.equal(bot.status, 200, `${side} save bot: ${JSON.stringify(bot.body)}`);
  const sw = await call(side, "/api/settings/clawbot", "PUT", {
    enabled: true,
    quiet_while_in_ppm: true,
    card_reminders: true,
    card_reminder_minutes: 5,
    card_desk: false,
  });
  assert.equal(sw.status, 200, `${side} enable bridge: ${JSON.stringify(sw.body)}`);
  await waitFor(async () => (await call(side, "/api/assistant/telegram")).body?.data?.running === true, `${side} bridge running`);
  const conn = await call(side, "/api/settings/clawbot/telegram/connect", "POST", {});
  assert.equal(conn.status, 200, `${side} start connect: ${JSON.stringify(conn.body)}`);
  const match = /start=([A-Za-z0-9_-]+)/.exec(String(conn.body?.data?.url ?? ""));
  assert.ok(match, `${side} connect url missing start token: ${JSON.stringify(conn.body)}`);
  const token = match[1];

  const tgBefore = (await tg.outgoing()).length;
  await tg.push({
    chat: { id: 7, type: "private", first_name: "Owner" },
    from: { id: 7, is_bot: false, first_name: "Owner" },
    date: Math.floor(Date.now() / 1000),
    text: `/start ${token}`,
  });
  await tg.waitCall(
    tgBefore,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && /connected/i.test(c.body.text),
    "connect confirmation",
  );
  // Ensure Assistant main session exists & bind chat 7 to it.
  const asstRes = await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    providerId: "claude",
    title: "AsstMain",
    assistant: true,
  });
  assert.equal(asstRes.status, 201, `${side} create assistant session: ${JSON.stringify(asstRes.body)}`);
  const mainId = asstRes.body?.data?.id;
  assert.equal((await call(side, "/api/assistant/telegram/bind", "POST", { sessionId: mainId, chatId: "7" })).status, 200);
  return mainId;
}

async function runSide(side) {
  const tg = peerFor(side);
  const port = PORTS[side];
  const dbFile = dbFileOf(side);
  const mainId = await setupBridge(side, tg);

  const projDir = `/scratch/notices-demo-${side}`;
  mkdirSync(projDir, { recursive: true });
  assert.equal((await call(side, "/api/projects", "POST", { name: "demo", path: projDir })).status, 201);

  // Seed SQLite DB file + saved connection with aiAccess=true.
  const sqlitePath = join(projDir, "fixture.db");
  {
    const sdb = new Database(sqlitePath);
    sdb.exec("CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT, password TEXT); INSERT INTO items VALUES(1, 'seed', 'old');");
    sdb.close();
  }
  assert.equal(
    (
      await call(side, "/api/db/connections", "POST", {
        name: "scratch",
        type: "sqlite",
        connectionConfig: { path: sqlitePath },
        aiAccess: true,
        readonly: true,
      })
    ).status,
    201,
  );

  // ---- Scenario A: Silent-send card reminder (with PPM_TELEGRAM_QUIET_MS=2500) ----
  // Touch presence via /ws/global so user counts as "at PPM" for 2.5s.
  const globalWs = new WebSocket(`ws://127.0.0.1:${port}/ws/global?token=${encodeURIComponent(TOKENS[side])}`);
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`${side} global ws open timeout`)), 8000);
    globalWs.onopen = () => {
      clearTimeout(t);
      globalWs.send(JSON.stringify({ type: "presence:input" }));
      resolve();
    };
    globalWs.onerror = () => {
      clearTimeout(t);
      reject(new Error(`${side} global ws error`));
    };
  });
  await Bun.sleep(150);

  const remStayId = `00000000-0000-4000-8000-${side === "ts" ? "000000000901" : "000000000902"}`;
  const remGoneId = `00000000-0000-4000-8000-${side === "ts" ? "000000000911" : "000000000912"}`;
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    for (const [id, title, off] of [
      [remStayId, "Stay open for reminder", 0],
      [remGoneId, "Dismiss before reminder", 1],
    ]) {
      wdb
        .query(
          "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
        )
        .run(id, "needs_decision", projDir, null, title, "Waiting decision", JSON.stringify({ projectName: "demo" }), nowMs + off, nowMs + off);
    }
    wdb.close();
  }
  const tgBeforeRem = (await tg.outgoing()).length;
  assert.equal((await call(side, `/api/assistant/cards/${remStayId}/restore`, "POST", {})).status, 200);
  assert.equal((await call(side, `/api/assistant/cards/${remGoneId}/restore`, "POST", {})).status, 200);
  const staySent = await tg.waitCall(
    tgBeforeRem,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Stay open for reminder"),
    "silent stay card",
  );
  const goneSent = await tg.waitCall(
    tgBeforeRem,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Dismiss before reminder"),
    "silent gone card",
  );
  const stayMsgId = await waitFor(() => {
    const rdb = new Database(join(HOMES[side], dbFile), { readonly: true });
    try {
      const row = rdb.query("SELECT telegram_refs_json FROM assistant_cards WHERE id=?").get(remStayId);
      const refs = row?.telegram_refs_json ? JSON.parse(row.telegram_refs_json) : [];
      return refs.find((r) => String(r.chatId) === "7")?.messageId ?? null;
    } finally {
      rdb.close();
    }
  }, `${side} remStayId message_id`);
  // Dismiss the second card before the 2.5s reminder fires.
  assert.equal((await call(side, `/api/assistant/cards/${remGoneId}/dismiss`, "POST", {})).status, 200);
  const reminderMsg = await tg.waitCall(
    tgBeforeRem,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Still waiting for you"),
    "silent card reminder",
    10000,
  );
  await Bun.sleep(600);
  const reminderCount = (await tg.outgoing())
    .slice(tgBeforeRem)
    .filter((c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Still waiting for you")).length;
  globalWs.close();

  const scenarioA = {
    staySilent: staySent.body?.disable_notification === true,
    goneSilent: goneSent.body?.disable_notification === true,
    reminderText: reminderMsg.body?.text ?? null,
    reminderRepliesToStay: reminderMsg.body?.reply_parameters?.message_id === stayMsgId,
    reminderLoud: reminderMsg.body?.disable_notification !== true,
    reminderCount,
  };

  // ---- Scenario B: DB db_execute approval notice + password withholding ----
  // Wait for presence window (2.5s) to expire so notices send loudly (and don't schedule extra reminders).
  await Bun.sleep(2800);
  const dbSess = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "DB notice chat" });
  assert.equal(dbSess.status, 201);
  const dbSid = dbSess.body.data.id;

  const tgBeforeDb = (await tg.outgoing()).length;
  const dbContent = [
    "DBTOOL: " +
      JSON.stringify({
        name: "db_execute",
        input: { connection: "scratch", sql: "UPDATE items SET label='ok'", reason: "Sync status", expected_rows: 1 },
      }),
    "DBTOOL: " +
      JSON.stringify({
        name: "db_execute",
        input: { connection: "scratch", sql: "UPDATE items SET password='secret'", reason: "Rotate password" },
      }),
  ].join("\n");

  const dbWs = new WebSocket(
    `ws://127.0.0.1:${port}/ws/project/demo/chat/${dbSid}?providerId=claude&token=${encodeURIComponent(TOKENS[side])}`,
  );
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      dbWs.close();
      reject(new Error(`${side} db turn timeout`));
    }, 45000);
    let started = false;
    dbWs.onmessage = async (e) => {
      try {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !started) {
          started = true;
          dbWs.send(
            JSON.stringify({
              type: "message",
              content: dbContent,
              permissionMode: "bypassPermissions",
              clientMessageId: crypto.randomUUID(),
            }),
          );
        }
        if (f.type === "approval_request" && f.tool === "ppm:db_execute") {
          // Wait briefly so Telegram notice is enqueued while approval is live, then decline.
          await Bun.sleep(250);
          assert.equal((await call(side, `/api/db/ai-approvals/${f.requestId}`, "POST", { approved: false })).status, 200);
        }
        if (f.type === "done") {
          clearTimeout(timer);
          dbWs.close();
          resolve();
        }
      } catch (err) {
        clearTimeout(timer);
        dbWs.close();
        reject(err);
      }
    };
    dbWs.onerror = () => {
      clearTimeout(timer);
      reject(new Error(`${side} db ws error`));
    };
  });

  const dbPlainNotice = await tg.waitCall(
    tgBeforeDb,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Sync status"),
    "db plain approval notice",
  );
  const dbWithheldNotice = await tg.waitCall(
    tgBeforeDb,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Not shown here: it sets or uses a password"),
    "db password-withheld notice",
  );

  const scenarioB = {
    plainHtml: normUrls(dbPlainNotice.body?.text, port, dbSid),
    withheldHtml: normUrls(dbWithheldNotice.body?.text, port, dbSid),
    withheldLeaksSecret: String(dbWithheldNotice.body?.text ?? "").includes("secret") || String(dbWithheldNotice.body?.text ?? "").includes("Rotate password"),
  };

  // ---- Scenario C: Vault propose + read-secure notices ----
  const PW_SECURE = "VaultSecurePass!2026";
  assert.equal((await call(side, "/api/vault/tiers/secure/enable", "POST", { password: PW_SECURE })).status, 200);
  const createdItem = await call(side, "/api/vault/items", "POST", {
    tier: "secure",
    name: "Prod API Key",
    kind: "other",
    value: "SYNTH-VAULT-VAL-9988",
    password: PW_SECURE,
  });
  assert.equal(createdItem.status, 200, `${side} create secure item: ${JSON.stringify(createdItem.body)}`);
  const itemId = createdItem.body?.data?.item?.id ?? createdItem.body?.data?.id;
  assert.ok(itemId, `${side} vault item id missing: ${JSON.stringify(createdItem.body)}`);

  assert.equal(
    (
      await call(side, "/api/settings/ai", "PUT", {
        ppm_tools: { vault_list: true, vault_read: true, vault_propose: true },
      })
    ).status,
    200,
  );

  const vSess = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "Vault notice chat" });
  assert.equal(vSess.status, 201);
  const vSid = vSess.body.data.id;

  const tgBeforeVault = (await tg.outgoing()).length;
  const vaultContent = [
    "VAULTTOOL: " +
      JSON.stringify({
        name: "vault_propose",
        input: { name: "Secret Proposal", kind: "other", tier: "secure", value: "TOP-SECRET-PREFILL" },
      }),
    "VAULTTOOL: " +
      JSON.stringify({
        name: "vault_read",
        input: { items: [itemId], purpose: "PRIVATE_PURPOSE" },
      }),
  ].join("\n");

  const vWs = new WebSocket(
    `ws://127.0.0.1:${port}/ws/project/demo/chat/${vSid}?providerId=claude&token=${encodeURIComponent(TOKENS[side])}`,
  );
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      vWs.close();
      reject(new Error(`${side} vault turn timeout`));
    }, 45000);
    let started = false;
    vWs.onmessage = async (e) => {
      try {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !started) {
          started = true;
          vWs.send(
            JSON.stringify({
              type: "message",
              content: vaultContent,
              permissionMode: "bypassPermissions",
              clientMessageId: crypto.randomUUID(),
            }),
          );
        }
        if (f.type === "approval_request" && f.tool === "ppm:vault") {
          await Bun.sleep(200);
          assert.equal((await call(side, `/api/vault/cards/${f.requestId}`, "POST", { approved: false })).status, 200);
        }
        if (f.type === "done") {
          clearTimeout(timer);
          vWs.close();
          resolve();
        }
      } catch (err) {
        clearTimeout(timer);
        vWs.close();
        reject(err);
      }
    };
    vWs.onerror = () => {
      clearTimeout(timer);
      reject(new Error(`${side} vault ws error`));
    };
  });

  const proposeNotice = await tg.waitCall(
    tgBeforeVault,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Save to the vault?"),
    "vault propose notice",
  );
  const readNotice = await tg.waitCall(
    tgBeforeVault,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Vault unlock requested"),
    "vault read notice",
  );

  const scenarioC = {
    proposeHtml: normUrls(proposeNotice.body?.text, port, vSid, itemId),
    proposeLeaksAiText:
      String(proposeNotice.body?.text ?? "").includes("Secret Proposal") ||
      String(proposeNotice.body?.text ?? "").includes("TOP-SECRET-PREFILL"),
    readHtml: normUrls(readNotice.body?.text, port, vSid, itemId),
    readLeaksPurpose: String(readNotice.body?.text ?? "").includes("PRIVATE_PURPOSE"),
  };

  // ---- Scenario D: Gathered >10 silent-send cards cap at 10 with omitted count ----
  const gWsD = new WebSocket(`ws://127.0.0.1:${port}/ws/global?token=${encodeURIComponent(TOKENS[side])}`);
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`${side} global ws D open timeout`)), 8000);
    gWsD.onopen = () => {
      clearTimeout(t);
      gWsD.send(JSON.stringify({ type: "presence:input" }));
      resolve();
    };
    gWsD.onerror = () => {
      clearTimeout(t);
      reject(new Error(`${side} global ws D error`));
    };
  });
  await Bun.sleep(150);

  const orderIds = Array.from({ length: 12 }, (_, i) => {
    const n = String(i + 1).padStart(2, "0");
    return `00000000-0000-4000-8000-${side === "ts" ? "0000000008" : "0000000007"}${n}`;
  });
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    for (let i = 0; i < orderIds.length; i++) {
      const n = String(i + 1).padStart(2, "0");
      wdb
        .query(
          "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
        )
        .run(orderIds[i], "needs_decision", projDir, null, `Order card ${n}`, "Waiting decision", JSON.stringify({ projectName: "demo" }), nowMs + i, nowMs + i);
    }
    wdb.close();
  }
  // Refresh presence right before the burst so all 12 cards arrive silent within the quiet window.
  gWsD.send(JSON.stringify({ type: "presence:input" }));
  await Bun.sleep(50);
  const tgBeforeOrder = (await tg.outgoing()).length;
  for (const id of orderIds) {
    assert.equal((await call(side, `/api/assistant/cards/${id}/restore`, "POST", {})).status, 200);
  }
  const gatheredReminder = await tg.waitCall(
    tgBeforeOrder,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Still waiting for you: 12 cards"),
    "12-card gathered reminder",
    15000,
  );
  for (const id of orderIds) {
    await call(side, `/api/assistant/cards/${id}/dismiss`, "POST", {});
  }
  gWsD.close();

  // Over HTTP, async card delivery (chatLink) can deliver the 12 cards to SendQueue in arbitrary order,
  // so which 10 distinct members of 01..12 appear is order-dependent while the total (12), cap (10),
  // "…and 2 more in PPM" footer, loud flag, and exact HTML template are deterministic.
  // Exact same-clock insertion-order tie-breaking is covered deterministically in Rust unit tests.
  const rawHtml = gatheredReminder.body?.text ?? "";
  const lines = rawHtml.split("\n");
  const bulletLines = lines.filter((l) => l.startsWith("• "));
  const cardNums = bulletLines.map((l) => {
    const m = /^• demo · Order card (0[1-9]|1[0-2])$/.exec(l);
    return m ? m[1] : null;
  });
  const uniqueValid = new Set(cardNums.filter((n) => n !== null));
  const scenarioD = {
    templateHtml: rawHtml.replace(/Order card (?:0[1-9]|1[0-2])/g, "Order card NN"),
    shownCount: bulletLines.length,
    distinctValidCount: uniqueValid.size,
    reminderLoud: gatheredReminder.body?.disable_notification !== true,
  };
  assert.equal(scenarioD.shownCount, 10, `${side} expected 10 shown bullets: ${rawHtml}`);
  assert.equal(scenarioD.distinctValidCount, 10, `${side} expected 10 distinct members of 01..12: ${rawHtml}`);
  assert.equal(scenarioD.reminderLoud, true, `${side} expected loud gathered reminder`);
  assert.equal(lines.at(-1), "…and 2 more in PPM", `${side} expected omitted footer: ${rawHtml}`);

  // ---- Scenario E: Turn renderer silent-while-at-PPM (ws silent/loud-on-leave, telegram loud, switch off) ----
  assert.equal(
    (
      await call(side, "/api/settings/clawbot", "PUT", {
        enabled: true,
        debounce_ms: 50,
        quiet_while_in_ppm: true,
        show_tool_calls: true,
        card_reminders: false,
      })
    ).status,
    200,
  );
  const runWsTurn = async (content) => {
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/project/__assistant__/chat/${mainId}?providerId=claude&token=${encodeURIComponent(TOKENS[side])}`,
    );
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        ws.close();
        reject(new Error(`${side} assistant ws turn timeout (${content})`));
      }, 45000);
      let started = false;
      ws.onmessage = (e) => {
        try {
          const f = JSON.parse(e.data);
          if (f.type === "session_state" && !started) {
            started = true;
            ws.send(
              JSON.stringify({
                type: "message",
                content,
                permissionMode: "bypassPermissions",
                clientMessageId: crypto.randomUUID(),
              }),
            );
          }
          if (f.type === "approval_request") {
            ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: true }));
          }
          if (f.type === "done") {
            clearTimeout(timer);
            ws.close();
            resolve();
          }
        } catch (err) {
          clearTimeout(timer);
          ws.close();
          reject(err);
        }
      };
      ws.onerror = () => {
        clearTimeout(timer);
        reject(new Error(`${side} assistant ws error`));
      };
    });
  };

  // E1: Fast PPM WS message while quiet_while_in_ppm=true -> mirrored line & answer both silent.
  const tgBeforeE1 = (await tg.outgoing()).length;
  await runWsTurn("hello silent ppm");
  await tg.waitCall(
    tgBeforeE1,
    (c) => (c.method === "sendMessage" || c.method === "editMessageText") && typeof c.body?.text === "string" && c.body.text.includes("Scripted session"),
    "E1 silent ws answer",
  );
  await Bun.sleep(250);
  const e1Sends = (await tg.outgoing()).slice(tgBeforeE1).filter((c) => c.method === "sendMessage");
  const e1Mirror = e1Sends.find((c) => String(c.body?.text ?? "").includes("hello silent ppm"));
  const e1AnswerSends = e1Sends.filter((c) => c !== e1Mirror);

  // E2: Telegram-origin message while STILL at PPM -> answer rings loudly (never silenced).
  const tgBeforeE2 = (await tg.outgoing()).length;
  await tg.push({
    chat: { id: 7, type: "private", first_name: "Owner" },
    from: { id: 7, is_bot: false, first_name: "Owner" },
    date: Math.floor(Date.now() / 1000),
    text: "hello from phone",
  });
  await tg.waitCall(
    tgBeforeE2,
    (c) => (c.method === "sendMessage" || c.method === "editMessageText") && typeof c.body?.text === "string" && c.body.text.includes("Scripted session"),
    "E2 loud telegram answer",
  );
  await Bun.sleep(250);
  const e2Sends = (await tg.outgoing()).slice(tgBeforeE2).filter((c) => c.method === "sendMessage");

  // E3: Turn quiet_while_in_ppm=false -> PPM WS mirrored line & answer both loud.
  assert.equal((await call(side, "/api/settings/clawbot", "PUT", { quiet_while_in_ppm: false })).status, 200);
  const tgBeforeE3 = (await tg.outgoing()).length;
  await runWsTurn("hello loud ppm");
  await tg.waitCall(
    tgBeforeE3,
    (c) => (c.method === "sendMessage" || c.method === "editMessageText") && typeof c.body?.text === "string" && c.body.text.includes("Scripted session"),
    "E3 loud ws answer",
  );
  await Bun.sleep(250);
  const e3Sends = (await tg.outgoing()).slice(tgBeforeE3).filter((c) => c.method === "sendMessage");
  const e3Mirror = e3Sends.find((c) => String(c.body?.text ?? "").includes("hello loud ppm"));
  const e3AnswerSends = e3Sends.filter((c) => c !== e3Mirror);

  const scenarioE = {
    e1MirrorSilent: e1Mirror?.body?.disable_notification === true,
    e1AnswerSendsAllSilent: e1AnswerSends.length > 0 && e1AnswerSends.every((c) => c.body?.disable_notification === true),
    e2TelegramAnswerAllLoud: e2Sends.length > 0 && e2Sends.every((c) => c.body?.disable_notification !== true),
    e3QuietOffMirrorLoud: e3Mirror !== undefined && e3Mirror.body?.disable_notification !== true,
    e3QuietOffAnswerAllLoud: e3AnswerSends.length > 0 && e3AnswerSends.every((c) => c.body?.disable_notification !== true),
  };

  return { scenarioA, scenarioB, scenarioC, scenarioD, scenarioE };
}

const ts = await runSide("ts");
const rust = await runSide("rs");

for (const key of ["scenarioA", "scenarioB", "scenarioC", "scenarioD", "scenarioE"]) {
  assert.deepEqual(rust[key], ts[key], `TS != Rust on ${key}\nTS:   ${JSON.stringify(ts[key])}\nRUST: ${JSON.stringify(rust[key])}`);
  console.log(`PASS p8-telegram-notices ${key} TS==Rust`);
}
console.log("SUMMARY p8-telegram-notices: 5 pass, 0 fail");
