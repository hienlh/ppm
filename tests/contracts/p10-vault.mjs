// Paired contract fixture for /api/vault (18 routes).
// Uses synthetic secrets only; never logs or prints any secret value.
import assert from "node:assert/strict";
import { copyFileSync, existsSync, mkdirSync, readFileSync, utimesSync } from "node:fs";
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { call, check, compare, compareIds, compareSides, finish, HOMES, PORTS, tokens } from "./basic-lib.mjs";

const HANDLE_A = "vault-test-handle-aaaaaaaaaaaaaaaaaaaaaaaaaa01";
const HANDLE_B = "vault-test-handle-bbbbbbbbbbbbbbbbbbbbbbbbbb02";
const PW_SECURE = "synthetic-secure-pw-alpha-01";
const PW_SECURE_2 = "synthetic-secure-pw-beta-02";
const PW_SEALED = "synthetic-sealed-pw-gamma-03";
const PW_WRONG = "synthetic-wrong-pw-0000000000";

const SECRET_SEC_1 = "SYNTH-SEC-CANARY-77192";
const SECRET_SEC_2 = "SYNTH-SEC-CANARY-88241";
const SECRET_SEAL_1 = "SYNTH-SEAL-CANARY-99352";
const NOTE_SEC_1 = "SYNTH-NOTE-CANARY-55104";

const PNG_BYTES = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
  0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
  0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
]);
const PDF_BYTES = Buffer.from("%PDF-1.4\n%synthetic-fixture\n%%EOF\n", "ascii");
const SVG_BYTES = Buffer.from("<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>", "utf8");

function normStatus(r) {
  if (!r.body?.ok) return r;
  const d = structuredClone(r.body.data);
  const normObj = (st) => {
    for (const t of ["secure", "sealed"]) {
      if (st.tiers?.[t]) {
        st.tiers[t].lockedUntil = st.tiers[t].lockedUntil > 0 ? "FUTURE" : 0;
        st.tiers[t].settingsOpenUntil = st.tiers[t].settingsOpenUntil > 0 ? "FUTURE" : 0;
      }
    }
    if (Array.isArray(st.grants)) {
      st.grants = st.grants.map((g) => ({ ...g, expiresAt: g.expiresAt > 0 ? "FUTURE" : 0 }));
    }
  };
  if (d.tiers) normObj(d);
  if (d.status?.tiers) normObj(d.status);
  return { ...r, body: { ...r.body, data: d } };
}

function normItem(item) {
  if (!item || typeof item !== "object") return item;
  const copy = { ...item };
  if (typeof copy.id === "string") copy.id = "ID";
  if (typeof copy.createdAt === "number") copy.createdAt = "TS";
  if (typeof copy.updatedAt === "number") copy.updatedAt = "TS";
  if (Array.isArray(copy.attachments)) {
    copy.attachments = copy.attachments.map(normAtt);
  }
  return copy;
}

function normAtt(a) {
  if (!a || typeof a !== "object") return a;
  return {
    ...a,
    id: typeof a.id === "string" ? "ATT_ID" : a.id,
    itemId: typeof a.itemId === "string" ? "ITEM_ID" : a.itemId,
    createdAt: typeof a.createdAt === "number" ? "TS" : a.createdAt,
    updatedAt: typeof a.updatedAt === "number" ? "TS" : a.updatedAt,
  };
}

const normItemResp = (r) =>
  r.body?.ok ? { ...r, body: { ...r.body, data: normItem(r.body.data) } } : r;
const normItemsResp = (r) =>
  r.body?.ok ? { ...r, body: { ...r.body, data: r.body.data.map(normItem) } } : r;
const normAttResp = (r) =>
  r.body?.ok ? { ...r, body: { ...r.body, data: normAtt(r.body.data) } } : r;
const normRetry = (r) => {
  if (r.body && typeof r.body === "object") {
    const b = { ...r.body };
    if (typeof b.retryAfterMs === "number") b.retryAfterMs = b.retryAfterMs > 0 ? "POS" : 0;
    if (typeof b.error === "string") b.error = b.error.replace(/\d+ seconds\./, "N seconds.");
    return { ...r, body: b };
  }
  return r;
};

// 1. Initial status & items
await compare("initial status", "/api/vault/status", "GET", undefined, { expectStatus: 200 });
await compare("initial items", "/api/vault/items", "GET", undefined, { expectStatus: 200 });

// 2. Enable tiers (validation + auth-token refusal + cross-tier refusal + success)
await compare("enable public refused", "/api/vault/tiers/public/enable", "POST", { password: PW_SECURE }, { expectStatus: 400 });
await compare("enable secure short", "/api/vault/tiers/secure/enable", "POST", { password: "short" }, { expectStatus: 400 });
await compare("enable sealed short", "/api/vault/tiers/sealed/enable", "POST", { password: "twelve-chars" }, { expectStatus: 400 });
await compareSides("enable secure with auth token refused", "/api/vault/tiers/secure/enable", "POST", {
  ts: { password: tokens.ts },
  rs: { password: tokens.rs },
});
await compare("enable secure", "/api/vault/tiers/secure/enable", "POST", { password: PW_SECURE }, { normalize: normStatus, expectStatus: 200 });
await compare("enable secure duplicate", "/api/vault/tiers/secure/enable", "POST", { password: PW_SECURE }, { expectStatus: 409 });
await compare("enable sealed same as secure refused", "/api/vault/tiers/sealed/enable", "POST", { password: PW_SECURE }, { expectStatus: 400 });
await compare("status after cross-tier check", "/api/vault/status", "GET", undefined, { normalize: normStatus, expectStatus: 200 });
await compare("enable sealed", "/api/vault/tiers/sealed/enable", "POST", { password: PW_SEALED }, { normalize: normStatus, expectStatus: 200 });

// 3. Create items (public, secure, sealed) + validation + reveal + patch
await compare("create invalid tier", "/api/vault/items", "POST", { tier: "nope", name: "X", kind: "other", value: "Y" }, { expectStatus: 400 });
await compare("create public empty name", "/api/vault/items", "POST", { tier: "public", name: "  ", kind: "other", value: "Y" }, { expectStatus: 400 });
await compare("create public multiline name", "/api/vault/items", "POST", { tier: "public", name: "A\nB", kind: "other", value: "Y" }, { expectStatus: 400 });
await compare("create public bad kind", "/api/vault/items", "POST", { tier: "public", name: "A", kind: "bad", value: "Y" }, { expectStatus: 400 });
await compare("create public empty value", "/api/vault/items", "POST", { tier: "public", name: "A", kind: "other", value: "" }, { expectStatus: 400 });

const [pubTs, pubRs] = await compare("create public item", "/api/vault/items", "POST", {
  tier: "public", name: "Office Address", kind: "address", value: "10 Downing St\r\nLondon",
}, { normalize: normItemResp, expectStatus: 200 });
const pubIds = { ts: pubTs.body.data.id, rs: pubRs.body.data.id };

await compareIds("reveal public item", pubIds, (id) => `/api/vault/items/${id}/reveal`, "POST", {}, { normalize: normItemResp });
await compareIds("patch public item", pubIds, (id) => `/api/vault/items/${id}`, "PATCH", {
  name: "Office HQ", value: "11 Downing St",
}, { normalize: normItemResp });
await compareIds("reveal public item after patch", pubIds, (id) => `/api/vault/items/${id}/reveal`, "POST", {}, { normalize: normItemResp });
await compare("patch missing item", "/api/vault/items/00000000-0000-0000-0000-000000000000", "PATCH", { name: "X" }, { expectStatus: 404 });

// Locked tier item creation: missing password -> 423, wrong password -> 403, valid -> 200
await compare("create secure no password", "/api/vault/items", "POST", {
  tier: "secure", name: "Tax Ref", kind: "ni_number", value: SECRET_SEC_1,
}, { expectStatus: 423 });
await compare("create secure wrong password", "/api/vault/items", "POST", {
  tier: "secure", name: "Tax Ref", kind: "ni_number", value: SECRET_SEC_1, password: PW_WRONG,
}, { expectStatus: 403 });
const [secTs, secRs] = await compare("create secure item with handle", "/api/vault/items", "POST", {
  tier: "secure", name: "Tax Ref", kind: "ni_number", value: SECRET_SEC_1, note: NOTE_SEC_1, password: PW_SECURE, handle: HANDLE_A,
}, { normalize: normItemResp, expectStatus: 200 });
const secIds = { ts: secTs.body.data.id, rs: secRs.body.data.id };

// Handle A now holds a 5-min Settings unlock for secure!
await compare("status shows secure grant", "/api/vault/status", "GET", undefined, { normalize: normStatus, expectStatus: 200 });
await compareIds("reveal secure using open handle", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_A }, { normalize: normItemResp });
await compareIds("reveal secure using wrong handle refused", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_B });
await compareIds("patch secure using open handle", secIds, (id) => `/api/vault/items/${id}`, "PATCH", {
  value: SECRET_SEC_2, note: null, handle: HANDLE_A,
}, { normalize: normItemResp });
await compareIds("reveal secure after patch clears note", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_A }, { normalize: normItemResp });

// Sealed tier: never stays open even with handle
const [sealTs, sealRs] = await compare("create sealed item", "/api/vault/items", "POST", {
  tier: "sealed", name: "Passport", kind: "passport", value: SECRET_SEAL_1, password: PW_SEALED, handle: HANDLE_A,
}, { normalize: normItemResp, expectStatus: 200 });
const sealIds = { ts: sealTs.body.data.id, rs: sealRs.body.data.id };
await compareIds("reveal sealed without password refused", sealIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_A });
await compareIds("reveal sealed with password", sealIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { password: PW_SEALED }, { normalize: normItemResp });

// 4. Unlock & lock routes
await compare("unlock sealed refused", "/api/vault/tiers/sealed/unlock", "POST", { password: PW_SEALED, handle: HANDLE_A }, { expectStatus: 400 });
await compare("unlock secure bad handle refused", "/api/vault/tiers/secure/unlock", "POST", { password: PW_SECURE, handle: "short" }, { expectStatus: 400 });
await compare("unlock secure with handle B", "/api/vault/tiers/secure/unlock", "POST", { password: PW_SECURE, handle: HANDLE_B }, {
  normalize: (r) => (r.body?.ok ? { ...r, body: { ...r.body, data: { openUntil: r.body.data.openUntil > 0 ? "FUTURE" : 0 } } } : r),
  expectStatus: 200,
});
// Handle A was replaced by Handle B
await compareIds("handle A no longer valid", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_A });
await compareIds("handle B works", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_B }, { normalize: normItemResp });
await compare("lock all tiers", "/api/vault/lock", "POST", {}, { expectStatus: 200 });
await compare("lock again closes 0", "/api/vault/lock", "POST", { tier: "secure" }, { expectStatus: 200 });
await compareIds("handle B refused after lock", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { handle: HANDLE_B });

// 5. File attachments (4 routes)
const makeForm = (bytes, filename, extra = {}) => {
  const f = new FormData();
  if (bytes !== null) f.append("file", new Blob([bytes]), filename);
  for (const [k, v] of Object.entries(extra)) f.append(k, v);
  return f;
};
await compare("upload file to missing item", "/api/vault/items/00000000-0000-0000-0000-000000000000/files", "POST", makeForm(PNG_BYTES, "a.png", { password: PW_SECURE }), { expectStatus: 404 });
await compareIds("upload file to public item refused", pubIds, (id) => `/api/vault/items/${id}/files`, "POST", () => makeForm(PNG_BYTES, "a.png"));
await compareIds("upload missing file part refused", secIds, (id) => `/api/vault/items/${id}/files`, "POST", () => makeForm(null, "", { password: PW_SECURE }));
await compareIds("upload svg refused", secIds, (id) => `/api/vault/items/${id}/files`, "POST", () => makeForm(SVG_BYTES, "bad.svg", { password: PW_SECURE }));

const [att1Ts, att1Rs] = await compareIds("upload png to secure", secIds, (id) => `/api/vault/items/${id}/files`, "POST", () => makeForm(PNG_BYTES, "front scan.png", { password: PW_SECURE, handle: HANDLE_A }), { normalize: normAttResp });
const att1Ids = { ts: att1Ts.body.data.id, rs: att1Rs.body.data.id };

const [att2Ts, att2Rs] = await compareIds("upload pdf with label", secIds, (id) => `/api/vault/items/${id}/files`, "POST", () => makeForm(PDF_BYTES, "doc.pdf", { label: "Tax Notice", handle: HANDLE_A }), { normalize: normAttResp });
const att2Ids = { ts: att2Ts.body.data.id, rs: att2Rs.body.data.id };

await compare("list items includes attachments", "/api/vault/items", "GET", undefined, { normalize: normItemsResp, expectStatus: 200 });

await compare("rename missing file", "/api/vault/files/00000000-0000-0000-0000-000000000000", "PATCH", { label: "X" }, { expectStatus: 404 });
await compareIds("rename file", att1Ids, (id) => `/api/vault/files/${id}`, "PATCH", { label: "Front Scan", handle: HANDLE_A }, { normalize: normAttResp });

await compare("content missing file", "/api/vault/files/00000000-0000-0000-0000-000000000000/content", "POST", {}, { expectStatus: 404 });
await compareIds("read file inline", att1Ids, (id) => `/api/vault/files/${id}/content`, "POST", { handle: HANDLE_A }, {
  binary: true,
  headers: ["content-type", "cache-control", "x-content-type-options", "content-security-policy", "content-disposition"],
});
await compareIds("read file attachment download", att2Ids, (id) => `/api/vault/files/${id}/content`, "POST", { handle: HANDLE_A, download: true }, {
  binary: true,
  headers: ["content-type", "cache-control", "x-content-type-options", "content-security-policy", "content-disposition"],
});

await compare("delete missing file", "/api/vault/files/00000000-0000-0000-0000-000000000000/delete", "POST", {}, { expectStatus: 404 });
await compareIds("delete second file", att2Ids, (id) => `/api/vault/files/${id}/delete`, "POST", { handle: HANDLE_A });

// 6. Move items across tiers
await compare("move missing item", "/api/vault/items/00000000-0000-0000-0000-000000000000/move", "POST", { to: "public" }, { expectStatus: 404 });
await compareIds("move invalid target tier", secIds, (id) => `/api/vault/items/${id}/move`, "POST", { to: "nope" });
// Moving secure -> public MUST require password even though handle A is open
await compareIds("move secure to public without password refused", secIds, (id) => `/api/vault/items/${id}/move`, "POST", { to: "public", handle: HANDLE_A });
// Moving secure -> public WITH password still refused because att1 is attached
await compareIds("move secure with attachment to public refused", secIds, (id) => `/api/vault/items/${id}/move`, "POST", {
  to: "public", passwords: { secure: PW_SECURE },
});
// Move secure -> sealed re-encrypts item AND attachment!
await compareIds("move secure with attachment to sealed", secIds, (id) => `/api/vault/items/${id}/move`, "POST", {
  to: "sealed", handle: HANDLE_A, passwords: { sealed: PW_SEALED },
}, { normalize: normItemResp });
// Moved item & attachment now open under sealed password!
await compareIds("reveal moved item under sealed", secIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { password: PW_SEALED }, { normalize: normItemResp });
await compareIds("read moved attachment under sealed", att1Ids, (id) => `/api/vault/files/${id}/content`, "POST", { password: PW_SEALED }, {
  binary: true,
  headers: ["content-type", "content-disposition"],
});
// Move public -> secure
await compareIds("move public to secure", pubIds, (id) => `/api/vault/items/${id}/move`, "POST", {
  to: "secure", handle: HANDLE_A,
}, { normalize: normItemResp });
// Move secure (no attachments) -> public with explicit password
await compareIds("move secure to public with password", pubIds, (id) => `/api/vault/items/${id}/move`, "POST", {
  to: "public", passwords: { secure: PW_SECURE },
}, { normalize: normItemResp });

// 7. Delete items
await compare("delete missing item", "/api/vault/items/00000000-0000-0000-0000-000000000000/delete", "POST", {}, { expectStatus: 404 });
await compareIds("delete public item", pubIds, (id) => `/api/vault/items/${id}/delete`, "POST", {});
await compareIds("delete sealed item with attachment", secIds, (id) => `/api/vault/items/${id}/delete`, "POST", { password: PW_SEALED });

// 8. Change password
await compare("change password invalid tier", "/api/vault/tiers/public/password", "POST", { oldPassword: PW_SECURE, newPassword: PW_SECURE_2 }, { expectStatus: 400 });
await compare("change password weak new", "/api/vault/tiers/secure/password", "POST", { oldPassword: PW_SECURE, newPassword: "short" }, { expectStatus: 400 });
await compare("change password wrong old", "/api/vault/tiers/secure/password", "POST", { oldPassword: PW_WRONG, newPassword: PW_SECURE_2 }, { expectStatus: 403 });
await compare("change password same as sealed refused", "/api/vault/tiers/secure/password", "POST", { oldPassword: PW_SECURE, newPassword: PW_SEALED }, { expectStatus: 400 });
await compare("change secure password", "/api/vault/tiers/secure/password", "POST", { oldPassword: PW_SECURE, newPassword: PW_SECURE_2 }, { normalize: normStatus, expectStatus: 200 });
// Old password fails, new password works
await compare("unlock with old secure password fails", "/api/vault/tiers/secure/unlock", "POST", { password: PW_SECURE, handle: HANDLE_A }, { expectStatus: 403 });
await compare("unlock with new secure password succeeds", "/api/vault/tiers/secure/unlock", "POST", { password: PW_SECURE_2, handle: HANDLE_A }, {
  normalize: (r) => (r.body?.ok ? { ...r, body: { ...r.body, data: { openUntil: r.body.data.openUntil > 0 ? "FUTURE" : 0 } } } : r),
  expectStatus: 200,
});

// 8b. Live production card flow via ppm-sessions MCP (vault_propose, vault_read, prefill, decision, second answer, session cancel)
const SECRET_PREFILL = "SYNTH-PREFILL-CANARY-4411";
const SECRET_CANCEL = "SYNTH-CANCEL-CANARY-5522";
await compare("enable vault tools in AI settings", "/api/settings/ai", "PUT", {
  ppm_tools: { vault_list: true, vault_read: true, vault_propose: true },
}, { expectStatus: 200 });

async function runLiveCardFlow(side) {
  const dir = `/scratch/vault-card-${side}`;
  mkdirSync(dir, { recursive: true });
  const proj = await call(side, "/api/projects", "POST", { name: "vaultdemo", path: dir });
  assert.equal(proj.status, 201);
  const sess = await call(side, "/api/project/vaultdemo/chat/sessions", "POST", { providerId: "claude", title: "Vault card fixture" });
  assert.equal(sess.status, 201);
  const sid = sess.body.data.id;

  const runTurn = (targetSid, content, onCard) => new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/vaultdemo/chat/${targetSid}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
    const out = { cards: [], origins: [], toolResults: [], cancelled: false };
    let started = false;
    let cardPromise = Promise.resolve();
    const finishTurn = async () => {
      await cardPromise;
      clearTimeout(timer);
      ws.close();
      resolve(out);
    };
    const timer = setTimeout(() => { ws.close(); reject(Error(`vault card turn timeout on ${side}`)); }, 45000);
    ws.onmessage = async (e) => {
      try {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !started) {
          started = true;
          ws.send(JSON.stringify({ type: "message", content, permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "approval_request" && f.tool === "ppm:vault") {
          out.cards.push(f.input);
          // PPM's own card says so on the wire (TS `ppmApprovalEvent`).
          out.origins.push(f.origin ?? null);
          cardPromise = Promise.resolve(onCard(f, ws, out));
          await cardPromise;
        }
        if (f.type === "tool_result") out.toolResults.push(String(f.output ?? ""));
        if (f.type === "done" || (out.cancelled && f.type === "phase_changed" && f.phase === "idle")) {
          await finishTurn();
        }
      } catch (err) {
        clearTimeout(timer);
        ws.close();
        reject(err);
      }
    };
    ws.onerror = () => { clearTimeout(timer); reject(Error(`ws error on ${side}`)); };
  });

  // A: propose -> prefill -> wrong password (403) -> approve (200) -> second answer (404) -> prefill after (404)
  let proposeChecks = null;
  const t1 = await runTurn(
    sid,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_propose", input: { name: "Card Secret", kind: "other", tier: "secure", value: SECRET_PREFILL } })}`,
    async (card) => {
      assert.ok(!JSON.stringify(card).includes(SECRET_PREFILL), `${side}: prefill leaked in WS card`);
      const pre = await call(side, `/api/vault/cards/${card.requestId}/prefill`, "GET");
      const badAns = await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: true, tier: "secure", password: PW_WRONG });
      const okAns = await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: true, tier: "secure", password: PW_SECURE_2 });
      const secondAns = await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: true, tier: "secure", password: PW_SECURE_2 });
      const preAfter = await call(side, `/api/vault/cards/${card.requestId}/prefill`, "GET");
      proposeChecks = {
        prefillStatus: pre.status,
        prefillMatches: pre.body?.data?.value === SECRET_PREFILL,
        badStatus: badAns.status,
        badError: badAns.body?.error,
        okStatus: okAns.status,
        okBody: okAns.body,
        secondStatus: secondAns.status,
        secondError: secondAns.body?.error,
        preAfterStatus: preAfter.status,
        preAfterError: preAfter.body?.error,
      };
    },
  );
  const savedItems = await call(side, "/api/vault/items", "GET");
  const cardItem = savedItems.body.data.find((i) => i.name === "Card Secret");
  assert.ok(cardItem, `${side}: proposed item saved`);
  const rev = await call(side, `/api/vault/items/${cardItem.id}/reveal`, "POST", { password: PW_SECURE_2 });
  assert.equal(rev.body?.data?.value, SECRET_PREFILL);

  // B: vault_read -> decline -> second answer 404
  let declineChecks = null;
  const t2 = await runTurn(
    sid,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [cardItem.id], purpose: "Verify decline path" } })}`,
    async (card) => {
      const dec = await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: false });
      const dec2 = await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: false });
      declineChecks = {
        kind: card.input.kind,
        decStatus: dec.status,
        decBody: dec.body,
        dec2Status: dec2.status,
        dec2Error: dec2.body?.error,
      };
    },
  );

  // C: propose -> prefill -> WS cancel -> card cancelled (prefill 404, answer 404)
  let cancelChecks = null;
  await runTurn(
    sid,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_propose", input: { name: "Cancelled Secret", kind: "other", tier: "secure", value: SECRET_CANCEL } })}`,
    async (card, ws, out) => {
      const preBefore = await call(side, `/api/vault/cards/${card.requestId}/prefill`, "GET");
      out.cancelled = true;
      ws.send(JSON.stringify({ type: "cancel" }));
      let preAfter;
      for (let i = 0; i < 40; i++) {
        preAfter = await call(side, `/api/vault/cards/${card.requestId}/prefill`, "GET");
        if (preAfter.status === 404) break;
        await Bun.sleep(50);
      }
      const ansAfter = await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: true, tier: "secure", password: PW_SECURE_2 });
      cancelChecks = {
        preBeforeStatus: preBefore.status,
        preBeforeMatches: preBefore.body?.data?.value === SECRET_CANCEL,
        preAfterStatus: preAfter.status,
        ansAfterStatus: ansAfter.status,
        ansAfterError: ansAfter.body?.error,
      };
    },
  );

  // D: vault_read with 5-minute window grant -> single session delete immediately revokes grant
  await call(side, "/api/vault/lock", "POST", {});
  let windowApproveStatus = 0;
  const t4 = await runTurn(
    sid,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [cardItem.id], purpose: "Verify window grant revoked on delete" } })}`,
    async (card) => {
      const okWin = await call(side, `/api/vault/cards/${card.requestId}`, "POST", {
        approved: true,
        itemIds: [cardItem.id],
        mode: "window",
        minutes: 5,
        password: PW_SECURE_2,
      });
      windowApproveStatus = okWin.status;
    },
  );
  const statusWithGrant = normStatus(await call(side, "/api/vault/status", "GET"));
  const delSingle = await call(side, `/api/project/vaultdemo/chat/sessions/${sid}`, "DELETE");
  const statusAfterSingleDel = normStatus(await call(side, "/api/vault/status", "GET"));

  // E: second session with 5-minute window grant -> bulk old-session delete immediately revokes grant
  const sess2 = await call(side, "/api/project/vaultdemo/chat/sessions", "POST", { providerId: "claude", title: "Old window session" });
  assert.equal(sess2.status, 201);
  const sid2 = sess2.body.data.id;
  let bulkApproveStatus = 0;
  const t5 = await runTurn(
    sid2,
    `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [cardItem.id], purpose: "Verify window grant revoked on bulk delete" } })}`,
    async (card) => {
      const okWin = await call(side, `/api/vault/cards/${card.requestId}`, "POST", {
        approved: true,
        itemIds: [cardItem.id],
        mode: "window",
        minutes: 5,
        password: PW_SECURE_2,
      });
      bulkApproveStatus = okWin.status;
    },
  );
  const statusWithBulkGrant = normStatus(await call(side, "/api/vault/status", "GET"));
  await Bun.sleep(1500); // let CLI finish flushing transcript
  const slug = dir.replace(/[^a-zA-Z0-9]/g, "-");
  const transcriptPath = `/scratch/home/.claude/projects/${slug}/${sid2}.jsonl`;
  assert.ok(existsSync(transcriptPath), `${side}: expected transcript at ${transcriptPath}`);
  const oldWhen = new Date(Date.now() - 40 * 86400_000);
  utimesSync(transcriptPath, oldWhen, oldWhen);
  const delBulk = await call(side, "/api/project/vaultdemo/chat/sessions?providerId=claude&olderThanDays=30", "DELETE");
  const statusAfterBulkDel = normStatus(await call(side, "/api/vault/status", "GET"));

  return {
    proposeCard: t1.cards[0],
    cardOrigins: [t1, t2, t4, t5].flatMap((t) => t.origins),
    proposeChecks,
    proposeResult: t1.toolResults.map((s) => s.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, "UUID")),
    declineChecks,
    declineResult: t2.toolResults,
    cancelChecks,
    windowSingleDelete: {
      approveStatus: windowApproveStatus,
      gotSecret: t4.toolResults.some((s) => s.includes(SECRET_PREFILL)),
      grantsBefore: statusWithGrant.body.data.grants,
      deleteStatus: delSingle.status,
      grantsAfter: statusAfterSingleDel.body.data.grants,
    },
    windowBulkDelete: {
      approveStatus: bulkApproveStatus,
      gotSecret: t5.toolResults.some((s) => s.includes(SECRET_PREFILL)),
      grantsBefore: statusWithBulkGrant.body.data.grants,
      deleteStatus: delBulk.status,
      deleteBody: delBulk.body,
      grantsAfter: statusAfterBulkDel.body.data.grants,
    },
  };
}

const [liveTs, liveRs] = [await runLiveCardFlow("ts"), await runLiveCardFlow("rs")];
assert.deepEqual(liveRs, liveTs);
check("live card flow (propose, prefill, approve, second answer, decline, cancel) TS==Rust", true, "matched");
check(
  "session delete revokes chat window grant TS==Rust",
  liveRs.windowSingleDelete.grantsBefore.length === 1
    && liveRs.windowSingleDelete.grantsBefore[0].settings === false
    && liveRs.windowSingleDelete.grantsAfter.length === 0,
  "single delete",
);
check(
  "bulk session delete revokes chat window grant TS==Rust",
  liveRs.windowBulkDelete.deleteBody?.data?.deleted === 1
    && liveRs.windowBulkDelete.grantsBefore.length === 1
    && liveRs.windowBulkDelete.grantsBefore[0].settings === false
    && liveRs.windowBulkDelete.grantsAfter.length === 0,
  "bulk delete",
);

// Snapshot TS-created encrypted secure item + attachment BEFORE section 10 deletes secure tier (for section 13 interop)
const SECRET_INTEROP = "SYNTH-INTEROP-CANARY-6633";
const NOTE_INTEROP = "SYNTH-INTEROP-NOTE-7744";
const tsInteropItem = await call("ts", "/api/vault/items", "POST", {
  tier: "secure", name: "TS Interop Secret", kind: "other", value: SECRET_INTEROP, note: NOTE_INTEROP, password: PW_SECURE_2,
});
assert.equal(tsInteropItem.status, 200);
const tsInteropId = tsInteropItem.body.data.id;
const tsInteropAtt = await call("ts", `/api/vault/items/${tsInteropId}/files`, "POST", makeForm(PNG_BYTES, "interop.png", { label: "TS Photo", password: PW_SECURE_2 }));
assert.equal(tsInteropAtt.status, 200);
const tsInteropAttId = tsInteropAtt.body.data.id;
let interopSnapshot;
{
  const tsDb = new Database(join(HOMES.ts, "ppm.db"), { readonly: true });
  try {
    const keyRow = tsDb.query("SELECT * FROM vault_keys WHERE tier = 'secure'").get();
    const itemRow = tsDb.query("SELECT * FROM vault_items WHERE id = ?").get(tsInteropId);
    const attRow = tsDb.query("SELECT * FROM vault_attachments WHERE id = ?").get(tsInteropAttId);
    const binBytes = readFileSync(join(HOMES.ts, "vault-files", `${attRow.file_id}.bin`));
    interopSnapshot = { keyRow, itemRow, attRow, binBytes };
  } finally {
    tsDb.close();
  }
}
// Remove the temporary interop item from TS so TS and Rust item counts stay identical for sections 9-12
assert.equal((await call("ts", `/api/vault/items/${tsInteropId}/delete`, "POST", { password: PW_SECURE_2 })).status, 200);

// 9. Lockout on sealed tier (3 free tries; note cross-tier check used 1 already? No, changePassword failed on sealed match AFTER recordFailure(sealed)!)
// Check current status and drain remaining attempts on sealed until locked out.
const [stTs] = [await call("ts", "/api/vault/status")];
const leftBefore = stTs.body.data.tiers.sealed.attemptsLeft;
for (let i = 0; i < leftBefore; i++) {
  await compareIds(`sealed wrong attempt ${i + 1}`, sealIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { password: PW_WRONG }, {
    normalize: normRetry,
  });
}
await compareIds("sealed lockout check", sealIds, (id) => `/api/vault/items/${id}/reveal`, "POST", { password: PW_SEALED }, { normalize: normRetry });

// 10. Delete tier
await compare("delete invalid tier", "/api/vault/tiers/public/delete", "POST", { password: PW_SECURE_2 }, { expectStatus: 400 });
await compare("delete secure wrong password", "/api/vault/tiers/secure/delete", "POST", { password: PW_WRONG }, { expectStatus: 403 });
await compare("delete secure tier", "/api/vault/tiers/secure/delete", "POST", { password: PW_SECURE_2 }, { normalize: normStatus, expectStatus: 200 });
await compare("unlock disabled secure tier", "/api/vault/tiers/secure/unlock", "POST", { password: PW_SECURE_2, handle: HANDLE_A }, { expectStatus: 409 });
await compare("re-enable secure while sealed locked out refused", "/api/vault/tiers/secure/enable", "POST", { password: PW_SECURE_2 }, { normalize: normRetry, expectStatus: 423 });

// 11. Card endpoints (not waiting -> 404)
await compare("card answer missing", "/api/vault/cards/nonexistent-card-id", "POST", { approved: false }, { expectStatus: 404 });
await compare("card prefill missing", "/api/vault/cards/nonexistent-card-id/prefill", "GET", undefined, { expectStatus: 404 });

// 12. Redaction & encryption-at-rest checks
const allSecrets = [PW_SECURE, PW_SECURE_2, PW_SEALED, SECRET_SEC_1, SECRET_SEC_2, SECRET_SEAL_1, NOTE_SEC_1, SECRET_PREFILL, SECRET_CANCEL, SECRET_INTEROP, NOTE_INTEROP];
const [itemsTs, itemsRs] = await compare("final items list", "/api/vault/items", "GET", undefined, { normalize: normItemsResp, expectStatus: 200 });
const [statusTs, statusRs] = await compare("final status", "/api/vault/status", "GET", undefined, { normalize: normStatus, expectStatus: 200 });
const surfaces = [
  ["ts items", JSON.stringify(itemsTs.body)],
  ["rs items", JSON.stringify(itemsRs.body)],
  ["ts status", JSON.stringify(statusTs.body)],
  ["rs status", JSON.stringify(statusRs.body)],
  ["ts log", readFileSync("/scratch/reference.log", "utf8")],
  ["rs log", readFileSync("/scratch/rust.log", "utf8")],
];
for (const [label, text] of surfaces) {
  check(`no secret leak in ${label}`, allSecrets.every((s) => !text.includes(s)), label);
}
for (const [side, file] of [["ts", "ppm.db"], ["rs", "ppm-rs.db"]]) {
  const db = new Database(join(HOMES[side], file), { readonly: true });
  const rows = db.query("SELECT tier, value_plain, ciphertext FROM vault_items WHERE tier <> 'public'").all();
  db.close();
  check(`${side} locked rows have no plaintext`, rows.every((r) => r.value_plain === null && r.ciphertext != null && !Buffer.from(r.ciphertext).includes(Buffer.from(SECRET_PREFILL))), `${side} count=${rows.length}`);
  const rawDb = readFileSync(join(HOMES[side], file));
  const neverInChat = [SECRET_SEAL_1, SECRET_SEC_1, SECRET_SEC_2, NOTE_SEC_1, PW_SECURE, PW_SECURE_2, PW_SEALED];
  check(`${side} db binary contains no vault secret or password`, neverInChat.every((s) => !rawDb.includes(Buffer.from(s))), side);
}

// 13. Interop: TS-created encrypted vault key, item, and attachment opened by Rust
{
  const { keyRow, itemRow, attRow, binBytes } = interopSnapshot;
  const rsDb = new Database(join(HOMES.rs, "ppm-rs.db"));
  try {
    rsDb.query("INSERT INTO vault_keys (tier, kdf, kdf_params, salt, dek_nonce, wrapped_dek, created_at, failed_attempts, locked_until) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
      .run(keyRow.tier, keyRow.kdf, keyRow.kdf_params, keyRow.salt, keyRow.dek_nonce, keyRow.wrapped_dek, keyRow.created_at, keyRow.failed_attempts, keyRow.locked_until);
    rsDb.query("INSERT INTO vault_items (id, tier, name, kind, value_plain, ciphertext, nonce, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
      .run(itemRow.id, itemRow.tier, itemRow.name, itemRow.kind, itemRow.value_plain, itemRow.ciphertext, itemRow.nonce, itemRow.created_at, itemRow.updated_at);
    rsDb.query("INSERT INTO vault_attachments (id, item_id, tier, label, mime, size, file_id, meta_nonce, meta_ciphertext, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
      .run(attRow.id, attRow.item_id, attRow.tier, attRow.label, attRow.mime, attRow.size, attRow.file_id, attRow.meta_nonce, attRow.meta_ciphertext, attRow.created_at, attRow.updated_at);
    mkdirSync(join(HOMES.rs, "vault-files"), { recursive: true });
    await Bun.write(join(HOMES.rs, "vault-files", `${attRow.file_id}.bin`), binBytes);
  } finally {
    rsDb.close();
  }
}

const rsRevealInterop = await call("rs", `/api/vault/items/${tsInteropId}/reveal`, "POST", { password: PW_SECURE_2 });
check("Rust decrypts TS-created encrypted vault item", rsRevealInterop.status === 200 && rsRevealInterop.body?.data?.value === SECRET_INTEROP && rsRevealInterop.body?.data?.note === NOTE_INTEROP, rsRevealInterop.status);
const rsFileInterop = await call("rs", `/api/vault/files/${tsInteropAttId}/content`, "POST", { password: PW_SECURE_2 }, { binary: true });
const pngSha = createHash("sha256").update(PNG_BYTES).digest("hex");
check("Rust decrypts TS-created encrypted vault file", rsFileInterop.status === 200 && rsFileInterop.body?.sha256 === pngSha && rsFileInterop.headers["content-disposition"] === "inline; filename*=UTF-8''interop.png", rsFileInterop.status);

finish("p10-vault");
