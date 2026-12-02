// Paired contract (TS == Rust) for Telegram path links (ppm/15 Family 4):
// 1. Manager card relay (`card_relay`): primes paths before formatting.
// 2. Card reply follow-up (`card_followups`): primes paths before formatting.
// 3. Assistant final answer (`turn_renderer`): primes paths before formatting.
// Verifies existing files (prose + :line, inline code with spaces/parens/#L, ~/), folders,
// missing paths, relative paths, ~/.ssh, symlink into ~/.ssh, PPM_HOME, symlink into PPM_HOME,
// and /net/host/x produce byte-identical Telegram HTML between TS and Rust.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Database } from "bun:sqlite";
import { call, HOMES, PORTS } from "./basic-lib.mjs";

const PEERS = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const BOT_TOKEN = "123456:AAFakeTokenPathLinks01234567890123456";
const OWNER = { id: 7, is_bot: false, first_name: "Owner", username: "owner" };
const CHAT = { id: 7, type: "private", first_name: "Owner" };
const dbFileOf = (side) => (side === "ts" ? "ppm.db" : "ppm-rs.db");

async function waitFor(fn, label, timeoutMs = 25000) {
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
      await fetch(`${api}/__push`, { method: "POST", body: JSON.stringify(msg) });
    },
    async waitCall(since, pred, label, timeoutMs = 25000) {
      try {
        return await waitFor(async () => (await outgoing()).slice(since).find(pred), `${side} tg ${label}`, timeoutMs);
      } catch (e) {
        const seen = (await outgoing()).slice(since).map((c) => ({ method: c.method, body: c.body }));
        const logFile = side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log";
        const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2500) : "";
        throw new Error(`${e.message}; seen=${JSON.stringify(seen)}; log=${logTail}`);
      }
    },
  };
}

function normHtml(text, side, mgrId) {
  const port = PORTS[side];
  const home = HOMES[side];
  const sideDir = `/scratch/tg-pathlinks-${side}`;
  let out = String(text ?? "")
    .replaceAll(`http://localhost:${port}`, "http://localhost:PORT")
    .replaceAll(`http://127.0.0.1:${port}`, "http://localhost:PORT")
    .replaceAll(encodeURIComponent(home), encodeURIComponent("/PPM_HOME"))
    .replaceAll(home, "/PPM_HOME")
    .replaceAll(encodeURIComponent(sideDir), encodeURIComponent("/scratch/tg-pathlinks-SIDE"))
    .replaceAll(sideDir, "/scratch/tg-pathlinks-SIDE");
  if (mgrId) out = out.replaceAll(mgrId, "MGR_ID");
  return out;
}

function assertLinks(html, label) {
  // Allowed paths become <a href="http://localhost:PORT/files?path=...">...</a>
  assert.ok(
    html.includes(
      '<a href="http://localhost:PORT/files?path=%2Fscratch%2Ftg-pathlinks%2Fdocs%2Fguide.md">/scratch/tg-pathlinks/docs/guide.md:12</a>',
    ),
    `${label} missing prose file link: ${html}`,
  );
  assert.ok(
    html.includes(
      '<a href="http://localhost:PORT/files?path=%2Fscratch%2Ftg-pathlinks%2Fmy%20folder%2Fnotes%20(1).txt">/scratch/tg-pathlinks/my folder/notes (1).txt#L5-L9</a>',
    ),
    `${label} missing inline-code spaced file link: ${html}`,
  );
  assert.ok(
    html.includes('<a href="http://localhost:PORT/files?path=~%2Fnotes%2Fok.md">~/notes/ok.md</a>'),
    `${label} missing ~/ file link: ${html}`,
  );
  assert.ok(
    html.includes('<a href="http://localhost:PORT/files?path=%2Fscratch%2Ftg-pathlinks%2Fsub">/scratch/tg-pathlinks/sub</a>'),
    `${label} missing folder link: ${html}`,
  );
  // Disallowed / missing / relative paths never get an <a href=...>.
  for (const forbidden of [
    "missing.txt",
    "id_rsa",
    "link-to-ssh.txt",
    "ppm-secret.txt",
    "link-to-ppm.txt",
    "/net/host/x",
    "docs/guide.md",
  ]) {
    // Only check exact href target absence (docs/guide.md appears inside the absolute path href, so check relative separately).
    if (forbidden === "docs/guide.md") {
      assert.ok(!html.includes('href="http://localhost:PORT/files?path=docs%2Fguide.md"'), `${label} linked relative path: ${html}`);
      continue;
    }
    assert.ok(
      !new RegExp(`<a href="[^"]*${forbidden.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}[^"]*">`).test(html),
      `${label} must not link ${forbidden}: ${html}`,
    );
  }
}

function stageSharedFixture() {
  const shared = "/scratch/tg-pathlinks";
  mkdirSync(join(shared, "docs"), { recursive: true });
  mkdirSync(join(shared, "my folder"), { recursive: true });
  mkdirSync(join(shared, "sub"), { recursive: true });
  writeFileSync(join(shared, "docs", "guide.md"), "# Guide\n");
  writeFileSync(join(shared, "my folder", "notes (1).txt"), "notes\n");

  const homeNotes = "/scratch/home/notes";
  mkdirSync(homeNotes, { recursive: true });
  writeFileSync(join(homeNotes, "ok.md"), "home note\n");

  const sshDir = "/scratch/home/.ssh";
  mkdirSync(sshDir, { recursive: true });
  writeFileSync(join(sshDir, "id_rsa"), "PRIVATE KEY FIXTURE\n");
  const sshLink = join(shared, "link-to-ssh.txt");
  if (!existsSync(sshLink)) symlinkSync(join(sshDir, "id_rsa"), sshLink);
}

function sampleMarkdown(side, tag) {
  const sideDir = `/scratch/tg-pathlinks-${side}`;
  const ppmSecret = join(HOMES[side], "ppm-secret.txt");
  const ppmLink = join(sideDir, "link-to-ppm.txt");
  return [
    `${tag}: Check /scratch/tg-pathlinks/docs/guide.md:12 and \`/scratch/tg-pathlinks/my folder/notes (1).txt#L5-L9\`.`,
    `Home ~/notes/ok.md and folder /scratch/tg-pathlinks/sub.`,
    `Skip /scratch/tg-pathlinks/missing.txt, ~/.ssh/id_rsa, /scratch/tg-pathlinks/link-to-ssh.txt, \`${ppmSecret}\`, ${ppmLink}, /net/host/x and docs/guide.md.`,
  ].join("\n");
}

async function runSide(side) {
  const tg = peerFor(side);
  const dbFile = dbFileOf(side);
  const sideDir = `/scratch/tg-pathlinks-${side}`;
  mkdirSync(sideDir, { recursive: true });
  const ppmSecret = join(HOMES[side], "ppm-secret.txt");
  writeFileSync(ppmSecret, "ppm-internal\n");
  const ppmLink = join(sideDir, "link-to-ppm.txt");
  if (!existsSync(ppmLink)) symlinkSync(ppmSecret, ppmLink);

  assert.equal((await call(side, "/api/projects", "POST", { name: "demo", path: sideDir })).status, 201);
  assert.equal((await call(side, "/api/settings/clawbot/telegram", "PUT", { bot_token: BOT_TOKEN })).status, 200);
  assert.equal(
    (
      await call(side, "/api/settings/clawbot", "PUT", {
        enabled: true,
        debounce_ms: 50,
        quiet_while_in_ppm: false,
        card_desk: false,
      })
    ).status,
    200,
  );
  await waitFor(async () => (await call(side, "/api/assistant/telegram")).body?.data?.running === true, `${side} bridge running`);

  const conn = await call(side, "/api/settings/clawbot/telegram/connect", "POST", {});
  assert.equal(conn.status, 200);
  const linkToken = /start=([A-Za-z0-9_-]+)/.exec(String(conn.body?.data?.url ?? ""))?.[1];
  assert.ok(linkToken, `${side} missing link token`);
  const beforeConn = (await tg.outgoing()).length;
  await tg.push({ chat: CHAT, from: OWNER, date: Math.floor(Date.now() / 1000), text: `/start ${linkToken}` });
  await tg.waitCall(beforeConn, (c) => c.method === "sendMessage" && /connected/i.test(String(c.body?.text ?? "")), "connect reply");

  const asstRes = await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    providerId: "claude",
    title: "AsstPathLinks",
    assistant: true,
  });
  assert.equal(asstRes.status, 201);
  const asstId = asstRes.body.data.id;
  assert.equal((await call(side, "/api/assistant/telegram/bind", "POST", { sessionId: asstId, chatId: "7" })).status, 200);

  const mgrRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "DemoMgr" });
  assert.equal(mgrRes.status, 201);
  const mgrId = mgrRes.body.data.id;
  assert.equal((await call(side, "/api/assistant/managers/demo", "PUT", { sessionId: mgrId })).status, 200);
  {
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb.query("UPDATE manager_chats SET telegram_detail='full' WHERE project_key=?").run(sideDir);
    wdb.close();
  }

  // ---- 1. Manager card relay (card_relay) ----
  const cardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000a01" : "000000000a02"}`;
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFile));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb
      .query(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,answer_json,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'dismissed','{\"by\":\"ai\",\"channel\":\"ppm\",\"at\":1000,\"withdrawn\":true}',?,'pending',?,?)",
      )
      .run(cardId, "needs_decision", sideDir, mgrId, "Review paths", sampleMarkdown(side, "CARD_PATHS"), JSON.stringify({ projectName: "demo" }), nowMs, nowMs);
    wdb.close();
  }
  const tgBeforeCard = (await tg.outgoing()).length;
  assert.equal((await call(side, `/api/assistant/cards/${cardId}/restore`, "POST", {})).status, 200);
  const cardMsg = await tg.waitCall(
    tgBeforeCard,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("CARD_PATHS"),
    "manager card with path links",
  );
  const cardMsgId = await waitFor(() => {
    const rdb = new Database(join(HOMES[side], dbFile), { readonly: true });
    try {
      const row = rdb.query("SELECT telegram_refs_json FROM assistant_cards WHERE id=?").get(cardId);
      const refs = row?.telegram_refs_json ? JSON.parse(row.telegram_refs_json) : [];
      return refs.find((r) => String(r.chatId) === "7")?.messageId ?? null;
    } finally {
      rdb.close();
    }
  }, `${side} card message_id`);
  const cardHtml = normHtml(cardMsg.body.text, side, mgrId);
  assertLinks(cardHtml, `${side} card_relay`);

  // ---- 2. Card reply follow-up (card_followups) ----
  const tgBeforeFollow = (await tg.outgoing()).length;
  const followupEcho = sampleMarkdown(side, "FOLLOWUP_PATHS")
    .split("\n")
    .map((line) => `ECHO: ${line}`)
    .join("\n");
  await tg.push({
    chat: CHAT,
    from: OWNER,
    date: Math.floor(Date.now() / 1000),
    reply_to_message: { message_id: cardMsgId, chat: CHAT },
    text: followupEcho,
  });
  const followMsg = await tg.waitCall(
    tgBeforeFollow,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("FOLLOWUP_PATHS"),
    "card reply followup with path links",
  );
  const followHtml = normHtml(followMsg.body.text, side, mgrId);
  assertLinks(followHtml, `${side} card_followups`);

  // ---- 3. Assistant final answer (turn_renderer) ----
  const tgBeforeAsst = (await tg.outgoing()).length;
  const asstEcho = sampleMarkdown(side, "ASST_PATHS")
    .split("\n")
    .map((line) => `ECHO: ${line}`)
    .join("\n");
  await tg.push({
    chat: CHAT,
    from: OWNER,
    date: Math.floor(Date.now() / 1000),
    text: asstEcho,
  });
  const asstMsg = await tg.waitCall(
    tgBeforeAsst,
    (c) =>
      (c.method === "sendMessage" || c.method === "editMessageText") &&
      typeof c.body?.text === "string" &&
      c.body.text.includes("ASST_PATHS") &&
      c.body.text.includes("docs/guide.md.") &&
      !c.body.text.trimEnd().endsWith("…"),
    "assistant final answer with path links",
  );
  const asstHtml = normHtml(asstMsg.body.text, side, mgrId);
  assertLinks(asstHtml, `${side} turn_renderer`);

  return { cardHtml, followHtml, asstHtml };
}

stageSharedFixture();
const [ts, rs] = await Promise.all([runSide("ts"), runSide("rs")]);

assert.equal(rs.cardHtml, ts.cardHtml, `card_relay mismatch:\nRS: ${rs.cardHtml}\nTS: ${ts.cardHtml}`);
assert.equal(rs.followHtml, ts.followHtml, `card_followups mismatch:\nRS: ${rs.followHtml}\nTS: ${ts.followHtml}`);
assert.equal(rs.asstHtml, ts.asstHtml, `turn_renderer mismatch:\nRS: ${rs.asstHtml}\nTS: ${ts.asstHtml}`);

console.log("p8-telegram-path-links: TS == Rust OK (card_relay, card_followups, turn_renderer)");
