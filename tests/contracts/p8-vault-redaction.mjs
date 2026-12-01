// Paired TS-vs-Rust contract for P8 vault redaction:
// 1. Public vault values are never held, never block ppm-sessions tools, and stay unredacted in transcripts.
// 2. Locked (secure) vault values read via vault_read are held for the session:
//    - send_to_session and create_session refuse payloads containing the value (exact or loose spacing/case),
//      returning the exact refusal message.
//    - Post-turn JSONL transcript redaction rewrites matching lines in place to `[vault:<name>]` while keeping every
//      line valid JSON and leaving public values untouched.
// 3. Deleting the session releases its held secrets so another session is no longer blocked by the deleted session's hold.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";

const PORTS = {
  rs: Number(process.env.PPM_RS_PORT || 8383),
  ts: Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8385),
};
const HOMES = {
  rs: process.env.PPM_RS_HOME,
  ts: process.env.PPM_HOME,
};
assert.ok(HOMES.rs?.startsWith("/scratch/") && HOMES.ts?.startsWith("/scratch/"));

function readToken(side) {
  const dbPath = side === "rs" ? `${HOMES.rs}/ppm-rs.db` : `${HOMES.ts}/ppm.db`;
  const sql = side === "rs"
    ? "SELECT token FROM auth"
    : "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'";
  const db = new Database(dbPath, { readonly: true });
  try {
    return db.query(sql).get().token;
  } finally {
    db.close();
  }
}

const tokens = { rs: readToken("rs"), ts: readToken("ts") };

async function call(side, path, method = "GET", body) {
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${tokens[side]}`,
      ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  let json = null;
  try { json = await res.json(); } catch {}
  return { status: res.status, body: json };
}

function toolText(output) {
  let v = output;
  if (typeof v === "string" && v.startsWith('[{"type":"text"')) {
    try { v = JSON.parse(v); } catch {}
  }
  const text = Array.isArray(v) ? v.map((b) => b?.text ?? "").join("") : typeof v === "string" ? v : JSON.stringify(v);
  // Claude CLI appends a deferred-schema hint after the first blank line on error results; keep the tool's own text.
  const idx = text.indexOf("\n\nThis tool's input schema was not in your prompt");
  return idx >= 0 ? text.slice(0, idx) : text;
}

const PW_SECURE = "VaultRedactionPass!2026";
const PUBLIC_VAL = "SYNTH-PUB-OPEN-9012";
const SECURE_VAL = "QQ 12 34 56 C";
const EXPECTED_REFUSAL =
  'Refused: this contains the value of the vault item "NI number". Vault values never go to another chat, a report or a schedule; refer to the item by name instead.';

async function runSide(side) {
  // 1. Setup secure tier and two vault items (public + secure)
  assert.equal((await call(side, "/api/vault/tiers/secure/enable", "POST", { password: PW_SECURE })).status, 200);
  const pubItem = await call(side, "/api/vault/items", "POST", {
    tier: "public", name: "Public Tag", kind: "other", value: PUBLIC_VAL,
  });
  assert.equal(pubItem.status, 200);
  const secItem = await call(side, "/api/vault/items", "POST", {
    tier: "secure", name: "NI number", kind: "ni_number", value: SECURE_VAL, password: PW_SECURE,
  });
  assert.equal(secItem.status, 200);

  // 2. Enable vault + collab tools
  const ai = await call(side, "/api/settings/ai", "PUT", {
    ppm_tools: {
      vault_list: true,
      vault_read: true,
      send_to_session: true,
      create_session: true,
    },
  });
  assert.equal(ai.status, 200);

  // 3. Create project + sessions
  const dir = `/scratch/redaction-${side}`;
  mkdirSync(dir, { recursive: true });
  assert.equal((await call(side, "/api/projects", "POST", { name: "redactiondemo", path: dir })).status, 201);
  const sender = (await call(side, "/api/project/redactiondemo/chat/sessions", "POST", {
    providerId: "claude", title: "Vault Redaction Sender",
  })).body.data.id;
  const receiver = (await call(side, "/api/project/redactiondemo/chat/sessions", "POST", {
    providerId: "claude", title: "Vault Redaction Receiver",
  })).body.data.id;
  const other = (await call(side, "/api/project/redactiondemo/chat/sessions", "POST", {
    providerId: "claude", title: "Vault Redaction Other",
  })).body.data.id;

  const runTurn = (sid, content, onCard) => new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/redactiondemo/chat/${sid}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
    const results = [];
    let started = false;
    let cardWork = Promise.resolve();
    const timer = setTimeout(() => { ws.close(); reject(new Error(`${side}: turn timeout`)); }, 45000);
    ws.onmessage = async (e) => {
      try {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !started) {
          started = true;
          ws.send(JSON.stringify({ type: "message", content, permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "approval_request" && f.tool === "ppm:vault" && onCard) {
          cardWork = Promise.resolve(onCard(f));
          await cardWork;
        }
        if (f.type === "tool_result") results.push(toolText(f.output));
        if (f.type === "done") {
          await cardWork;
          clearTimeout(timer);
          ws.close();
          resolve(results);
        }
      } catch (err) {
        clearTimeout(timer);
        ws.close();
        reject(err);
      }
    };
    ws.onerror = () => { clearTimeout(timer); reject(new Error(`${side}: ws error`)); };
  });

  // 4. Read public item, then send_to_session with the public value (to unknown session to avoid spawning a child turn) -> NOT vault-refused
  const pubRead = await runTurn(
    sender,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [pubItem.body.data.id], purpose: "Check public read" } })}\n`
    + `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: "00000000-0000-4000-8000-000000000000", message: `Public ref ${PUBLIC_VAL}` } })}`,
  );
  assert.ok(pubRead[0]?.includes(PUBLIC_VAL), `${side}: expected public value in read result`);

  // 5. Read secure item via card approval -> secret held for sender
  const secRead = await runTurn(
    sender,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [secItem.body.data.id], purpose: "Need NI number" } })}`,
    async (card) => {
      const ans = await call(side, `/api/vault/cards/${card.requestId}`, "POST", {
        approved: true, itemIds: [secItem.body.data.id], mode: "once", password: PW_SECURE,
      });
      assert.equal(ans.status, 200);
    },
  );
  assert.ok(secRead[0]?.includes(SECURE_VAL), `${side}: expected secure value in approved vault_read`);

  // 6. Attempt to leak loose forms (`qq123456c` and `qq  12 34\n56c`) via send_to_session & create_session -> both refused
  const leakSend = await runTurn(
    sender,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: receiver, message: "her id is qq123456c" } })}`,
  );
  const leakCreate = await runTurn(
    sender,
    `VAULTTOOL: ${JSON.stringify({ name: "create_session", input: { prompt: "check qq  12 34\n56c please" } })}`,
  );

  // 7. Wait for post-turn JSONL transcript redaction (SETTLE_MS=3000 + STABLE_MS=1000)
  const slug = dir.replace(/[^a-zA-Z0-9]/g, "-");
  const transcriptPath = `/scratch/home/.claude/projects/${slug}/${sender}.jsonl`;
  assert.ok(existsSync(transcriptPath), `${side}: expected transcript at ${transcriptPath}`);
  let transcriptText = "";
  let redacted = false;
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    transcriptText = readFileSync(transcriptPath, "utf8");
    if (!transcriptText.includes(SECURE_VAL) && transcriptText.includes("[vault:NI number]")) {
      redacted = true;
      break;
    }
    await Bun.sleep(250);
  }
  const allLinesValidJson = transcriptText.trim().split("\n").every((line) => {
    try { JSON.parse(line); return true; } catch { return false; }
  });
  const transcriptCheck = {
    redacted,
    hasRawSecure: transcriptText.includes(SECURE_VAL),
    hasLooseSecure: /qq\s*12\s*34\s*56\s*c/i.test(transcriptText),
    hasTag: transcriptText.includes("[vault:NI number]"),
    keptPublic: transcriptText.includes(PUBLIC_VAL),
    allLinesValidJson,
  };

  // 8. Delete sender session -> held secrets released -> fresh session calling send_to_session with qq123456c is NO LONGER vault-refused
  assert.equal((await call(side, `/api/project/redactiondemo/chat/sessions/${sender}?providerId=claude`, "DELETE")).status, 200);
  const afterRelease = await runTurn(
    other,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: "00000000-0000-4000-8000-000000000000", message: "after release qq123456c" } })}`,
  );

  return {
    pubVaultRefused: pubRead[1]?.startsWith("Refused: this contains the value of the vault item") ?? true,
    secReadGotValue: secRead[0]?.includes(SECURE_VAL) ?? false,
    leakSend: leakSend[0] ?? "",
    leakCreate: leakCreate[0] ?? "",
    transcriptCheck,
    afterReleaseVaultRefused: afterRelease[0]?.startsWith("Refused: this contains the value of the vault item") ?? true,
  };
}

const [ts, rs] = [await runSide("ts"), await runSide("rs")];
assert.deepEqual(rs, ts);
assert.equal(rs.pubVaultRefused, false);
assert.equal(rs.secReadGotValue, true);
assert.equal(rs.leakSend, EXPECTED_REFUSAL);
assert.equal(rs.leakCreate, EXPECTED_REFUSAL);
assert.deepEqual(rs.transcriptCheck, {
  redacted: true,
  hasRawSecure: false,
  hasLooseSecure: false,
  hasTag: true,
  keptPublic: true,
  allLinesValidJson: true,
});
assert.equal(rs.afterReleaseVaultRefused, false);
console.log("PASS p8-vault-redaction (TS==Rust: public pass-through, locked send/create refusal, JSONL transcript redaction, delete release)");
