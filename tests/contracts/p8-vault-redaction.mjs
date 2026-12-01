// Paired TS-vs-Rust contract for P8 vault redaction:
// 1. Public vault values are never held, never block ppm-sessions tools, and stay unredacted in transcripts.
// 2. Locked (secure) vault values read via vault_read are held for the session:
//    - send_to_session and create_session refuse payloads containing the value (exact or loose spacing/case),
//      returning the exact refusal message.
//    - Post-turn JSONL transcript redaction rewrites matching lines in place to `[vault:<name>]` while keeping every
//      line valid JSON and leaving public values untouched.
//    - Depth 64 and depth 65 string leaves are redacted in persisted transcript bytes on both TS and Rust,
//      while a depth 66 string leaf stops at the container depth cutoff on both.
// 3. Deleting the session releases its held secrets so another session is no longer blocked by the deleted session's hold.
// 4. Rust-only bounded line cap check (documented in docs/deviations.md): a >50 MiB single-line subagent transcript
//    aborts without corrupting the original bytes, leaves zero temp files, and logs a non-silent oversized warning,
//    while a sibling normal subagent transcript is still redacted.
import assert from "node:assert/strict";
import { createWriteStream, existsSync, mkdirSync, readdirSync, readFileSync, statSync, utimesSync, writeFileSync } from "node:fs";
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
  const idx = text.indexOf("\n\nThis tool's input schema was not in your prompt");
  return idx >= 0 ? text.slice(0, idx) : text;
}

// Builds a JSON object whose string leaf sits at exact traversal depth `leafDepth` from root:
// depth 0 = root object; depth 1 = value of root key; ... depth N = leaf after N nested objects.
function exactDepthLine(leafDepth, leaf) {
  let v = leaf;
  for (let i = 0; i < leafDepth; i++) v = { n: v };
  return JSON.stringify(v);
}

const PW_SECURE = "VaultRedactionPass!2026";
const PUBLIC_VAL = "SYNTH-PUB-OPEN-9012";
const SECURE_VAL = "QQ 12 34 56 C";
const EMOJI_FRAG = "🔑🔐🔒ab7"; // 6 Unicode scalars, 9 UTF-16 code units + digit (must be held as fragment)
const EMOJI_MULTI = `short\n${EMOJI_FRAG}\nplain`;
const BULK_VAL = "SYNTH-BULK-DEL-8899";
const EXPECTED_REFUSAL =
  'Refused: this contains the value of the vault item "NI number". Vault values never go to another chat, a report or a schedule; refer to the item by name instead.';
const EXPECTED_EMOJI_REFUSAL =
  'Refused: this contains the value of the vault item "Emoji Codes". Vault values never go to another chat, a report or a schedule; refer to the item by name instead.';
const EXPECTED_BULK_REFUSAL =
  'Refused: this contains the value of the vault item "Bulk Secret". Vault values never go to another chat, a report or a schedule; refer to the item by name instead.';

async function writeOversizedLineFile(filePath, secret) {
  await new Promise((resolve, reject) => {
    const out = createWriteStream(filePath);
    out.on("error", reject);
    out.on("finish", resolve);
    out.write('{"type":"assistant","pad":"');
    const chunk = Buffer.alloc(1024 * 1024, "z");
    for (let i = 0; i < 51; i++) out.write(chunk);
    out.end(`","secret":"${secret}"}\n`);
  });
}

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
  const emojiItem = await call(side, "/api/vault/items", "POST", {
    tier: "secure", name: "Emoji Codes", kind: "other", value: EMOJI_MULTI, password: PW_SECURE,
  });
  assert.equal(emojiItem.status, 200);
  const bulkItem = await call(side, "/api/vault/items", "POST", {
    tier: "secure", name: "Bulk Secret", kind: "other", value: BULK_VAL, password: PW_SECURE,
  });
  assert.equal(bulkItem.status, 200);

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
  const active2 = (await call(side, "/api/project/redactiondemo/chat/sessions", "POST", {
    providerId: "claude", title: "Vault Redaction Active2",
  })).body.data.id;
  const bulkOld = (await call(side, "/api/project/redactiondemo/chat/sessions", "POST", {
    providerId: "claude", title: "Vault Redaction BulkOld",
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

  // 4. Read public item, then send_to_session with the public value -> NOT vault-refused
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

  // 7. Wait for initial post-turn JSONL transcript redaction (SETTLE_MS=3000 + STABLE_MS=1000)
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

  // 8. Paired depth-64 / depth-65 / depth-66 boundary check on persisted subagent transcript bytes!
  // Placing them in `subagents/agent-depth.jsonl` guarantees neither CLI overwrites them while both
  // servers' post-turn redactors scan `<session>/subagents/*.jsonl` on the next turn end.
  const subDir = `/scratch/home/.claude/projects/${slug}/${sender}/subagents`;
  mkdirSync(subDir, { recursive: true });
  const depthFile = `${subDir}/agent-depth.jsonl`;
  const d64Orig = exactDepthLine(64, `DEPTH64 ${SECURE_VAL}`);
  const d65Orig = exactDepthLine(65, `DEPTH65 ${SECURE_VAL}`);
  const d66Orig = exactDepthLine(66, `DEPTH66 ${SECURE_VAL}`);
  writeFileSync(depthFile, `${d64Orig}\n${d65Orig}\n${d66Orig}\n`);

  // On Rust, also stage a >50 MiB single-line subagent file beside `agent-depth.jsonl` to verify
  // the bounded line policy live (documented in docs/deviations.md).
  const oversizedFile = `${subDir}/agent-oversized.jsonl`;
  let oversizedBeforeSize = 0;
  let oversizedBeforeMtime = 0;
  if (side === "rs") {
    await writeOversizedLineFile(oversizedFile, SECURE_VAL);
    const st = statSync(oversizedFile);
    oversizedBeforeSize = st.size;
    oversizedBeforeMtime = st.mtimeMs;
  }

  // Trigger one more quick turn on `sender` so post-turn redaction runs on `subagents/*.jsonl`
  await runTurn(
    sender,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_list", input: {} })}`,
  );

  let depthLines = [];
  const depthDeadline = Date.now() + 20_000;
  while (Date.now() < depthDeadline) {
    const raw = readFileSync(depthFile, "utf8").trim().split("\n");
    if (raw.length === 3 && raw[0].includes("DEPTH64 [vault:NI number]")) {
      depthLines = raw;
      break;
    }
    await Bun.sleep(250);
  }
  assert.equal(depthLines.length, 3, `${side}: depth subagent transcript was not redacted in time`);

  const depthCheck = {
    d64Redacted: depthLines[0].includes("DEPTH64 [vault:NI number]") && !depthLines[0].includes(SECURE_VAL),
    d65Redacted: depthLines[1].includes("DEPTH65 [vault:NI number]") && !depthLines[1].includes(SECURE_VAL),
    d66Untouched: depthLines[2] === d66Orig,
  };

  if (side === "rs") {
    // Wait briefly so any pass that touched `agent-oversized.jsonl` has finished logging & cleaning up.
    const logDeadline = Date.now() + 10_000;
    let sawOversizedWarn = false;
    while (Date.now() < logDeadline) {
      if (existsSync("/scratch/rust.log")) {
        const logText = readFileSync("/scratch/rust.log", "utf8");
        if (logText.includes("agent-oversized.jsonl") && logText.includes("original preserved untouched")) {
          sawOversizedWarn = true;
          break;
        }
      }
      await Bun.sleep(200);
    }
    const stAfter = statSync(oversizedFile);
    const leftoverTemps = readdirSync(subDir).filter((n) => n.includes(".vault-"));
    assert.equal(stAfter.size, oversizedBeforeSize, "rs: oversized transcript size must remain unchanged");
    assert.equal(stAfter.mtimeMs, oversizedBeforeMtime, "rs: oversized transcript mtime must remain unchanged");
    assert.deepEqual(leftoverTemps, [], "rs: oversized abort must leave no temp files");
    assert.equal(sawOversizedWarn, true, "rs: oversized transcript must log warning rather than silently returning Clean");
  }

  // 9. Second active session reads multiline non-BMP item -> fragment `🔑🔐🔒ab7` (6 chars, 9 UTF-16 units + digit) is refused
  const emojiRead = await runTurn(
    active2,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [emojiItem.body.data.id], purpose: "Need emoji recovery code" } })}`,
    async (card) => {
      const ans = await call(side, `/api/vault/cards/${card.requestId}`, "POST", {
        approved: true, itemIds: [emojiItem.body.data.id], mode: "once", password: PW_SECURE,
      });
      assert.equal(ans.status, 200);
    },
  );
  assert.ok(emojiRead[0]?.includes(EMOJI_FRAG), `${side}: expected emoji secret in approved vault_read`);
  const leakEmojiBefore = await runTurn(
    active2,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: receiver, message: `code ${EMOJI_FRAG}` } })}`,
  );

  // 10. Delete sender session -> sender's NI secret is released, while active2's Emoji Codes stays held!
  assert.equal((await call(side, `/api/project/redactiondemo/chat/sessions/${sender}?providerId=claude`, "DELETE")).status, 200);
  const afterRelease = await runTurn(
    other,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: "00000000-0000-4000-8000-000000000000", message: "after release qq123456c" } })}`,
  );
  const active2StillHeld = await runTurn(
    other,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: receiver, message: `still held ${EMOJI_FRAG}` } })}`,
  );

  // 11. Bulk delete (`olderThanDays=30`): bulkOld reads Bulk Secret, its transcript is aged 40d,
  //     bulk delete removes bulkOld and releases Bulk Secret while active2's Emoji Codes remains held!
  const bulkRead = await runTurn(
    bulkOld,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [bulkItem.body.data.id], purpose: "Need bulk secret" } })}`,
    async (card) => {
      const ans = await call(side, `/api/vault/cards/${card.requestId}`, "POST", {
        approved: true, itemIds: [bulkItem.body.data.id], mode: "once", password: PW_SECURE,
      });
      assert.equal(ans.status, 200);
    },
  );
  assert.ok(bulkRead[0]?.includes(BULK_VAL), `${side}: expected bulk secret in approved vault_read`);
  const leakBulkBefore = await runTurn(
    other,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: receiver, message: `before bulk ${BULK_VAL}` } })}`,
  );
  const bulkTranscript = `/scratch/home/.claude/projects/${slug}/${bulkOld}.jsonl`;
  for (let i = 0; i < 40 && !existsSync(bulkTranscript); i++) await Bun.sleep(100);
  assert.ok(existsSync(bulkTranscript), `${side}: expected bulk transcript at ${bulkTranscript}`);
  const aged = new Date(Date.now() - 40 * 86400_000);
  utimesSync(bulkTranscript, aged, aged);
  const bulkDel = await call(side, "/api/project/redactiondemo/chat/sessions?providerId=claude&olderThanDays=30", "DELETE");
  assert.equal(bulkDel.status, 200);
  const afterBulkRelease = await runTurn(
    other,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: "00000000-0000-4000-8000-000000000000", message: `after bulk ${BULK_VAL}` } })}`,
  );
  const active2AfterBulk = await runTurn(
    other,
    `VAULTTOOL: ${JSON.stringify({ name: "send_to_session", input: { session_id: receiver, message: `after bulk still held ${EMOJI_FRAG}` } })}`,
  );

  return {
    pubVaultRefused: pubRead[1]?.startsWith("Refused: this contains the value of the vault item") ?? true,
    secReadGotValue: secRead[0]?.includes(SECURE_VAL) ?? false,
    leakSend: leakSend[0] ?? "",
    leakCreate: leakCreate[0] ?? "",
    leakEmojiBefore: leakEmojiBefore[0] ?? "",
    transcriptCheck,
    depthCheck,
    afterReleaseVaultRefused: afterRelease[0]?.startsWith("Refused: this contains the value of the vault item") ?? true,
    active2StillHeld: active2StillHeld[0] ?? "",
    leakBulkBefore: leakBulkBefore[0] ?? "",
    bulkDeleted: bulkDel.body?.data?.deleted ?? 0,
    afterBulkVaultRefused: afterBulkRelease[0]?.startsWith("Refused: this contains the value of the vault item") ?? true,
    active2AfterBulk: active2AfterBulk[0] ?? "",
  };
}

const [ts, rs] = [await runSide("ts"), await runSide("rs")];
assert.deepEqual(rs, ts);
assert.equal(rs.pubVaultRefused, false);
assert.equal(rs.secReadGotValue, true);
assert.equal(rs.leakSend, EXPECTED_REFUSAL);
assert.equal(rs.leakCreate, EXPECTED_REFUSAL);
assert.equal(rs.leakEmojiBefore, EXPECTED_EMOJI_REFUSAL);
assert.deepEqual(rs.transcriptCheck, {
  redacted: true,
  hasRawSecure: false,
  hasLooseSecure: false,
  hasTag: true,
  keptPublic: true,
  allLinesValidJson: true,
});
assert.deepEqual(rs.depthCheck, {
  d64Redacted: true,
  d65Redacted: true,
  d66Untouched: true,
});
assert.equal(rs.afterReleaseVaultRefused, false);
assert.equal(rs.active2StillHeld, EXPECTED_EMOJI_REFUSAL);
assert.equal(rs.leakBulkBefore, EXPECTED_BULK_REFUSAL);
assert.equal(rs.bulkDeleted, 1);
assert.equal(rs.afterBulkVaultRefused, false);
assert.equal(rs.active2AfterBulk, EXPECTED_EMOJI_REFUSAL);
console.log("PASS p8-vault-redaction (TS==Rust: public pass-through, locked send/create refusal, non-BMP UTF-16 fragments, JSONL redaction, depth 64/65/66 parity, >50 MiB bounded line preservation, single+bulk delete release isolating active chats)");
