/**
 * Paired TS == Rust contract for P8 Slice 4:
 *   1. Legacy `rule` on Claude `approval_request` (`{ label, project }`), `scope: "chat"`,
 *      `scope: "project"` (`approval-rules.json` 0600 + `GET/DELETE /api/settings/approval-rules`),
 *      and deny `message` wording.
 *   2. Remembered approvals switch OFF -> ON, 3 manual approvals flipping `suggest: true` on 4th card,
 *      `remember: true` creating rule + broadcasting `approvals:rules_changed`, `auto_approved` event
 *      with NO card + `useCount`/`lastUsedAt` increment.
 *   3. Server-derived pattern only: forged `kind`/`pattern`/`rule` on `approval_response` ignored;
 *      kind isolation (`command` rule never approves `Edit`).
 *   4. Denylist re-checked on EVERY request (compound `;`, `--force`, `rm -rf` still ask with no `remember` offer).
 *   5. Non-viewer (`?viewer=0`) WS socket cannot create a rule even with `remember: true`.
 *   6. Codex `/bin/bash -lc` unwrapping via `commandActions`, remembered approval, `auto_approved`,
 *      and denylist re-check on Codex.
 *   7. `ppm:session_collab` (`create_session`): WS `approval_response` ignored, HTTP
 *      `POST /api/sessions-collab/approvals/:id` with `remember: true` creates `collab:create` rule,
 *      second `create_session` auto-approves with `auto_approved` and NO card.
 *   8. Delete rule + disable switch + Assistant sessions never offer or auto-approve via remembered rules.
 */
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Database } from "bun:sqlite";

const rs = `http://127.0.0.1:${process.env.PPM_RS_PORT ?? 8303}`;
const ts = `http://127.0.0.1:${process.env.PPM_TS_PORT ?? 8305}`;
const rsWs = `ws://127.0.0.1:${process.env.PPM_RS_PORT ?? 8303}`;
const tsWs = `ws://127.0.0.1:${process.env.PPM_TS_PORT ?? 8305}`;
const fixture = "http://127.0.0.1:8295";

function readToken(home, file, sql) {
  const db = new Database(join(home, file), { readonly: true });
  try {
    return db.query(sql).get().token;
  } finally {
    db.close();
  }
}

async function api(base, token, path, method = "GET", body) {
  const res = await fetch(`${base}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch {}
  return { status: res.status, body: json, raw: text };
}

function openSocket(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const events = [];
    const waiters = [];
    const notify = (ev) => {
      events.push(ev);
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (waiters[i].pred(ev)) {
          const w = waiters.splice(i, 1)[0];
          clearTimeout(w.timer);
          w.resolve(ev);
        }
      }
    };
    ws.onopen = () => resolve({
      ws,
      events,
      send(obj) { ws.send(JSON.stringify(obj)); },
      close() { try { ws.close(); } catch {} },
      clear() { events.length = 0; },
      waitFor(pred, ms = 20000, label = "event") {
        const hit = events.find(pred);
        if (hit) return Promise.resolve(hit);
        return new Promise((res, rej) => {
          const timer = setTimeout(() => {
            const idx = waiters.findIndex((w) => w.resolve === res);
            if (idx >= 0) waiters.splice(idx, 1);
            rej(new Error(`timeout (${ms}ms) waiting for ${label}; seen=${JSON.stringify(events.slice(-10))}`));
          }, ms);
          waiters.push({ pred, resolve: res, reject: rej, timer });
        });
      },
    });
    ws.onmessage = (e) => {
      try { notify(JSON.parse(String(e.data))); } catch {}
    };
    ws.onerror = (e) => reject(new Error(`ws error (${url}): ${e.message ?? e}`));
  });
}

async function runTurn(sock, label, content, { permissionMode = "default", onApproval, timeoutMs = 25000 } = {}) {
  const approvals = [];
  const autoApproved = [];
  const toolResults = [];
  let text = "";
  let done = false;
  let error = null;

  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label}: turn timeout; approvals=${approvals.length} auto=${autoApproved.length} text=${text.slice(0, 120)}`)), timeoutMs);
    const onMsg = async (e) => {
      let f;
      try { f = JSON.parse(String(e.data)); } catch { return; }
      if (f.type === "text" && typeof f.content === "string") text += f.content;
      if (f.type === "auto_approved") autoApproved.push(f);
      if (f.type === "tool_result") toolResults.push(f);
      if (f.type === "error") error = f.message;
      if (f.type === "approval_request") {
        approvals.push(f);
        try {
          if (onApproval) {
            await onApproval(f, sock);
          } else {
            sock.send({ type: "approval_response", requestId: f.requestId, approved: true });
          }
        } catch (err) {
          clearTimeout(timer);
          sock.ws.removeEventListener("message", onMsg);
          reject(err);
          return;
        }
      }
      if (f.type === "done") {
        done = true;
        clearTimeout(timer);
        sock.ws.removeEventListener("message", onMsg);
        resolve();
      }
    };
    sock.ws.addEventListener("message", onMsg);
    sock.send({ type: "message", content, permissionMode, clientMessageId: crypto.randomUUID() });
  });

  return { approvals, autoApproved, toolResults, text, done, error };
}

function normalizeRules(list) {
  return list.map((r) => ({
    projectName: r.projectName,
    kind: r.kind,
    pattern: r.pattern,
    label: r.label,
    createdVia: r.createdVia,
    hasLastUsedAt: r.lastUsedAt !== null && r.lastUsedAt !== undefined,
    useCount: r.useCount,
  }));
}

async function runSide(name, base, wsBase, home) {
  const token = name === "ts"
    ? readToken(home, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'")
    : readToken(home, "ppm-rs.db", "SELECT token FROM auth");

  const projDir = mkdtempSync(`/tmp/rem-proj-${name}-`);
  mkdirSync(join(projDir, "src"), { recursive: true });
  writeFileSync(join(projDir, "src", "a.txt"), "one\n");
  writeFileSync(join(projDir, "keep.txt"), "keep\n");

  const reg = await api(base, token, "/api/projects", "POST", { name: "remapp", path: projDir });
  assert.ok(reg.status === 200 || reg.status === 201, `${name}: register project: ${reg.raw}`);

  // Enable session_collab tools (create_session) for Scenario 7.
  const aiCur = await api(base, token, "/api/settings/ai");
  assert.equal(aiCur.status, 200);
  const aiPut = await api(base, token, "/api/settings/ai", "PUT", {
    ...(aiCur.body.data ?? {}),
    ppm_tools: {
      ...(aiCur.body.data?.ppm_tools ?? {}),
      session_status: true,
      send_to_session: true,
      create_session: true,
    },
  });
  assert.equal(aiPut.status, 200, `${name}: enable collab tools: ${aiPut.raw}`);

  // Connect global WS to observe `approvals:rules_changed` broadcasts.
  const globalSock = await openSocket(`${wsBase}/ws/global?token=${encodeURIComponent(token)}`);
  const createClaudeChat = async (title) => {
    const r = await api(base, token, "/api/project/remapp/chat/sessions", "POST", { providerId: "claude", title });
    assert.ok(r.status === 200 || r.status === 201, `${name}: create chat ${title}: ${r.raw}`);
    const sid = r.body.data.id;
    const sock = await openSocket(`${wsBase}/ws/project/remapp/chat/${encodeURIComponent(sid)}?providerId=claude&token=${encodeURIComponent(token)}`);
    await sock.waitFor((e) => e.type === "session_state", 10000, `${name} session_state ${title}`);
    return { sid, sock };
  };

  try {
    // ── 1. Legacy `rule` on approval_request + deny message + chat scope + project scope ──
    const initialRules = await api(base, token, "/api/approval-rules");
    assert.equal(initialRules.status, 200);
    // A new install starts with remembered approvals on (TS 76b70b9d1); scenario 1 runs with the switch off.
    assert.equal(initialRules.body.data.enabled, true, `${name}: remembered approvals starts ON on a new install`);
    assert.deepEqual(initialRules.body.data.rules, []);
    assert.equal((await api(base, token, "/api/approval-rules/enabled", "PUT", { enabled: false })).status, 200);

    const c1 = await createClaudeChat("legacy-1");
    await fetch(`${fixture}/reset`);
    // 1a. Deny with custom message (remembered_approvals is OFF -> rule present, remember absent)
    const denyTurn = await runTurn(c1.sock, `${name}:legacy-deny`, "RUN: touch hello", {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false, data: { message: "use printf instead" } }),
    });
    assert.equal(denyTurn.approvals.length, 1, `${name}: denyTurn 1 approval`);
    assert.deepEqual(denyTurn.approvals[0].rule, { label: "`touch hello` commands", project: true }, `${name}: legacy rule shape`);
    assert.equal(denyTurn.approvals[0].remember, undefined, `${name}: no remember offer when switch OFF`);
    const denyToolRes = denyTurn.toolResults.find((r) => r.isError);
    assert.ok(denyToolRes, `${name}: denied tool result isError`);
    assert.ok(
      String(denyToolRes.output).includes("User denied tool execution and said what to do instead: use printf instead"),
      `${name}: deny reason wording: ${JSON.stringify(denyToolRes.output)}`,
    );

    // 1b. Allow with scope="chat": second matching command in SAME chat does NOT ask
    const chatScope1 = await runTurn(c1.sock, `${name}:chat-scope-1`, "RUN: touch hello", {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: true, data: { scope: "chat" } }),
    });
    assert.equal(chatScope1.approvals.length, 1);
    const chatScope2 = await runTurn(c1.sock, `${name}:chat-scope-2`, "RUN: touch hello world");
    assert.equal(chatScope2.approvals.length, 0, `${name}: chat scope must auto-allow second call in same chat`);
    c1.sock.close();

    // 1c. New chat in SAME project STILL asks; allow with scope="project" -> saved to approval-rules.json (0600)
    const c2 = await createClaudeChat("legacy-2");
    const projScope1 = await runTurn(c2.sock, `${name}:proj-scope-1`, "RUN: touch hello", {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: true, data: { scope: "project" } }),
    });
    assert.equal(projScope1.approvals.length, 1, `${name}: chat scope must not leak to second chat`);
    const rulesFile = join(home, "approval-rules.json");
    assert.ok(existsSync(rulesFile), `${name}: approval-rules.json written`);
    assert.equal(statSync(rulesFile).mode & 0o777, 0o600, `${name}: approval-rules.json mode 0600`);
    const projRulesGet = await api(base, token, "/api/settings/approval-rules");
    assert.equal(projRulesGet.status, 200);
    assert.equal(projRulesGet.body.data.length, 1);
    assert.equal(projRulesGet.body.data[0].key, "bash:touch hello");
    assert.equal(projRulesGet.body.data[0].label, "`touch hello` commands");
    c2.sock.close();

    // 1d. Third chat in SAME project auto-allows without card; DELETE removes rule -> fourth chat asks again
    const c3 = await createClaudeChat("legacy-3");
    const projScope2 = await runTurn(c3.sock, `${name}:proj-scope-2`, "RUN: touch hello again");
    assert.equal(projScope2.approvals.length, 0, `${name}: project scope auto-allows in new chat`);
    c3.sock.close();

    const delProjRule = await api(base, token, "/api/settings/approval-rules", "DELETE", {
      projectPath: projRulesGet.body.data[0].projectPath,
      key: "bash:touch hello",
    });
    assert.equal(delProjRule.status, 200);
    const c4 = await createClaudeChat("legacy-4");
    const afterDelProj = await runTurn(c4.sock, `${name}:after-del-proj`, "RUN: touch hello");
    assert.equal(afterDelProj.approvals.length, 1, `${name}: deleting project rule makes chat ask again`);
    // Also verify pressing remember:true while switch is OFF creates NO remembered rule!
    const offRem = await runTurn(c4.sock, `${name}:off-rem`, "RUN: git add", {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: true, remember: true }),
    });
    assert.equal(offRem.approvals.length, 1);
    assert.equal(offRem.approvals[0].remember, undefined);
    assert.equal((await api(base, token, "/api/approval-rules")).body.data.rules.length, 0, `${name}: no rule while OFF`);
    c4.sock.close();

    // ── 2. Remembered approvals ON + 3 manual tally -> suggest:true on 4th + forged payload ignored ──
    globalSock.clear();
    const enOn = await api(base, token, "/api/approval-rules/enabled", "PUT", { enabled: true });
    assert.equal(enOn.status, 200);
    await globalSock.waitFor((e) => e.type === "approvals:rules_changed", 5000, `${name}: rules_changed on enable`);

    const cRem = await createClaudeChat("rem-claude");
    const suggestTrace = [];
    for (let i = 1; i <= 3; i++) {
      const t = await runTurn(cRem.sock, `${name}:tally-${i}`, "RUN: git add");
      assert.equal(t.approvals.length, 1);
      suggestTrace.push(t.approvals[0].remember);
    }
    assert.deepEqual(suggestTrace, [
      { label: "Run `git add`", suggest: false },
      { label: "Run `git add`", suggest: false },
      { label: "Run `git add`", suggest: false },
    ], `${name}: first 3 cards suggest=false`);

    // 4th card shows suggest=true; approve with remember:true + FORGED kind/pattern/rule
    globalSock.clear();
    const t4 = await runTurn(cRem.sock, `${name}:tally-4-remember`, "RUN: git add", {
      onApproval: (f, s) => s.send({
        type: "approval_response",
        requestId: f.requestId,
        approved: true,
        remember: true,
        // Forged client fields: server MUST ignore and derive strictly from stored request!
        kind: "file_edit",
        pattern: "src/",
        rule: { kind: "tool", pattern: "Edit" },
      }),
    });
    assert.equal(t4.approvals.length, 1);
    assert.deepEqual(t4.approvals[0].remember, { label: "Run `git add`", suggest: true }, `${name}: 4th card flips suggest=true`);
    await globalSock.waitFor((e) => e.type === "approvals:rules_changed", 5000, `${name}: rules_changed on rule create`);

    const rulesAfterCreate = (await api(base, token, "/api/approval-rules")).body.data.rules;
    assert.deepEqual(normalizeRules(rulesAfterCreate), [{
      projectName: "remapp",
      kind: "command",
      pattern: "git add",
      label: "Run `git add`",
      createdVia: "chat",
      hasLastUsedAt: false,
      useCount: 0,
    }], `${name}: rule created strictly from server-stored Bash request`);
    const gitRuleId = rulesAfterCreate[0].id;

    // 2b. Next matching command auto-approves with `auto_approved`, NO card, increments useCount
    const tAuto = await runTurn(cRem.sock, `${name}:auto-git`, "RUN: git add --all");
    assert.equal(tAuto.approvals.length, 0, `${name}: remembered git add must show NO card`);
    assert.equal(tAuto.autoApproved.length, 1, `${name}: must emit auto_approved`);
    assert.equal(tAuto.autoApproved[0].tool, "Bash");
    assert.equal(tAuto.autoApproved[0].ruleId, gitRuleId);
    assert.equal(tAuto.autoApproved[0].label, "Run `git add`");
    const rulesAfterUse = (await api(base, token, "/api/approval-rules")).body.data.rules;
    assert.equal(rulesAfterUse[0].useCount, 1, `${name}: useCount incremented`);
    assert.ok(rulesAfterUse[0].lastUsedAt != null, `${name}: lastUsedAt recorded`);

    // 2c. Kind isolation: Edit in src/a.txt STILL asks (forged kind:file_edit was ignored!)
    const tEdit = await runTurn(cRem.sock, `${name}:edit-still-asks`, `EDIT: ${join(projDir, "src", "a.txt")} | one | two`, {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false }),
    });
    assert.equal(tEdit.approvals.length, 1, `${name}: Edit must still ask`);
    assert.equal(tEdit.approvals[0].tool, "Edit");
    assert.deepEqual(tEdit.approvals[0].remember, { label: "Edit files in src/", suggest: false });

    // ── 3. Denylist re-checked on EVERY request ──
    const hackedPath = join(projDir, "hacked.txt");
    const tDenyCompound = await runTurn(cRem.sock, `${name}:deny-compound`, `RUN: git add .; printf bad > '${hackedPath}'`, {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false }),
    });
    assert.equal(tDenyCompound.approvals.length, 1, `${name}: compound git add; ... must ask`);
    assert.equal(tDenyCompound.autoApproved.length, 0);
    assert.equal(tDenyCompound.approvals[0].remember, undefined, `${name}: compound command offers NO remember`);
    assert.equal(existsSync(hackedPath), false);

    const tDenyFlag = await runTurn(cRem.sock, `${name}:deny-flag`, "RUN: git add --force", {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false }),
    });
    assert.equal(tDenyFlag.approvals.length, 1, `${name}: --force must ask even when git add is remembered`);
    assert.equal(tDenyFlag.approvals[0].remember, undefined);

    const tDenyRm = await runTurn(cRem.sock, `${name}:deny-rm`, `RUN: rm -rf '${join(projDir, "keep.txt")}'`, {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false }),
    });
    assert.equal(tDenyRm.approvals.length, 1, `${name}: rm -rf must ask`);
    assert.equal(tDenyRm.approvals[0].remember, undefined);
    assert.equal(existsSync(join(projDir, "keep.txt")), true);
    cRem.sock.close();

    // ── 4. Non-viewer (?viewer=0) WS socket CANNOT create a rule even with remember:true ──
    const cNv = await createClaudeChat("non-viewer");
    const nvSock = await openSocket(`${wsBase}/ws/project/remapp/chat/${encodeURIComponent(cNv.sid)}?providerId=claude&viewer=0&token=${encodeURIComponent(token)}`);
    await nvSock.waitFor((e) => e.type === "session_state", 10000, `${name} nv session_state`);
    const tNv = await runTurn(cNv.sock, `${name}:nv-pwd`, "RUN: touch nv-probe", {
      onApproval: (f) => {
        assert.deepEqual(f.remember, { label: "Run `touch`", suggest: false });
        // Answer through the ?viewer=0 socket with remember:true -> must NOT create a rule!
        nvSock.send({ type: "approval_response", requestId: f.requestId, approved: true, remember: true });
      },
    });
    assert.equal(tNv.approvals.length, 1);
    const rulesAfterNv = (await api(base, token, "/api/approval-rules")).body.data.rules;
    assert.equal(rulesAfterNv.some((r) => r.pattern === "touch"), false, `${name}: ?viewer=0 socket must NOT create rule`);
    const tNv2 = await runTurn(cNv.sock, `${name}:nv-pwd-2`, "RUN: touch nv-probe");
    assert.equal(tNv2.approvals.length, 1, `${name}: touch must still ask after ?viewer=0 remember attempt`);
    nvSock.close();
    cNv.sock.close();

    // ── 5. Codex /bin/bash -lc unwrapping + remembered approval + auto_approved + denylist ──
    // Commands that write: Smart approvals (TS 76b70b9d1) run a Codex read with no card.
    const codexCreate = await api(base, token, "/api/project/remapp/chat/sessions", "POST", { providerId: "codex", title: "rem-codex" });
    assert.ok(codexCreate.status === 200 || codexCreate.status === 201);
    const codexSock = await openSocket(`${wsBase}/ws/project/remapp/chat/${encodeURIComponent(codexCreate.body.data.id)}?providerId=codex&token=${encodeURIComponent(token)}`);
    await codexSock.waitFor((e) => e.type === "session_state", 10000, `${name} codex session_state`);
    const tCodex = await runTurn(codexSock, `${name}:codex-rem`, "PERM_CODEX: " + JSON.stringify({
      steps: [
        { name: "ls1", kind: "cmd", itemId: "cx-1", command: "/bin/bash -lc 'mkdir cx-a'", commandActions: [{ type: "unknown", command: "mkdir cx-a" }] },
        { name: "ls2", kind: "cmd", itemId: "cx-2", command: "/bin/bash -lc 'mkdir cx-b'", commandActions: [{ type: "unknown", command: "mkdir cx-b" }] },
        { name: "lsBad", kind: "cmd", itemId: "cx-3", command: "/bin/bash -lc 'mkdir cx-c; rm -rf /tmp/x'", commandActions: [{ type: "unknown", command: "mkdir cx-c; rm -rf /tmp/x" }] },
      ],
    }), {
      onApproval: (f, s) => {
        if (f.input?.command === "mkdir cx-a") {
          s.send({ type: "approval_response", requestId: f.requestId, approved: true, remember: true });
        } else {
          s.send({ type: "approval_response", requestId: f.requestId, approved: false });
        }
      },
    });
    const codexSummary = JSON.parse(tCodex.text);
    assert.equal(tCodex.approvals.length, 2, `${name}: Codex ls1 asks, ls2 auto-approves, lsBad asks`);
    assert.equal(tCodex.approvals[0].input.command, "mkdir cx-a", `${name}: Codex card unwraps commandActions`);
    assert.deepEqual(tCodex.approvals[0].remember, { label: "Run `mkdir`", suggest: false });
    assert.equal(tCodex.autoApproved.length, 1, `${name}: Codex ls2 emits auto_approved`);
    assert.equal(tCodex.autoApproved[0].tool, "Bash");
    assert.equal(tCodex.autoApproved[0].label, "Run `mkdir`");
    assert.equal(tCodex.approvals[1].input.command, "mkdir cx-c; rm -rf /tmp/x");
    assert.equal(tCodex.approvals[1].remember, undefined, `${name}: Codex compound denied no remember`);
    assert.deepEqual(codexSummary.decisions, { ls1: "accept", ls2: "accept", lsBad: "decline" });
    codexSock.close();

    // ── 6. ppm:session_collab (create_session): WS refused, HTTP remember:true -> auto_approved ──
    const cCol = await createClaudeChat("rem-collab");
    let collabWsIgnoredOk = false;
    const tCol1 = await runTurn(
      cCol.sock,
      `${name}:collab-1`,
      `VAULTTOOL: ${JSON.stringify({ name: "create_session", input: { title: "child-1", task: "say hello" } })}`,
      {
        permissionMode: "bypassPermissions",
        onApproval: async (f, s) => {
          assert.equal(f.tool, "ppm:session_collab");
          assert.deepEqual(f.remember, { label: "Open a new chat in this project", suggest: false });
          // Attempting to settle ppm:session_collab over WS MUST be ignored!
          s.send({ type: "approval_response", requestId: f.requestId, approved: true, remember: true });
          await Bun.sleep(200);
          // Card must still be pending for HTTP answer:
          const ans = await api(base, token, `/api/sessions-collab/approvals/${encodeURIComponent(f.requestId)}`, "POST", {
            answer: "allow_once",
            remember: true,
          });
          assert.equal(ans.status, 200, `${name}: collab HTTP answer still pending after WS attempt: ${ans.raw}`);
          collabWsIgnoredOk = true;
        },
      },
    );
    assert.equal(tCol1.approvals.length, 1);
    assert.equal(collabWsIgnoredOk, true);

    const tCol2 = await runTurn(
      cCol.sock,
      `${name}:collab-2-auto`,
      `VAULTTOOL: ${JSON.stringify({ name: "create_session", input: { title: "child-2", task: "say hello again" } })}`,
      { permissionMode: "bypassPermissions" },
    );
    assert.equal(tCol2.approvals.length, 0, `${name}: second create_session auto-approved with NO card`);
    assert.equal(tCol2.autoApproved.length, 1);
    assert.equal(tCol2.autoApproved[0].tool, "ppm:session_collab");
    assert.equal(tCol2.autoApproved[0].label, "Open a new chat in this project");
    cCol.sock.close();

    // ── 7. Delete rule + disable switch + Assistant session isolation ──
    const rulesAll = (await api(base, token, "/api/approval-rules")).body.data.rules;
    const allNormalized = normalizeRules(rulesAll).sort((a, b) => a.pattern.localeCompare(b.pattern));

    // Delete `git add` rule -> next `git add` asks again
    globalSock.clear();
    const delGit = await api(base, token, `/api/approval-rules/${encodeURIComponent(gitRuleId)}`, "DELETE");
    assert.equal(delGit.status, 200);
    await globalSock.waitFor((e) => e.type === "approvals:rules_changed", 5000, `${name}: rules_changed on delete`);
    const cAfterDel = await createClaudeChat("after-del-rem");
    const tAfterDel = await runTurn(cAfterDel.sock, `${name}:after-del-git`, "RUN: git add");
    assert.equal(tAfterDel.approvals.length, 1, `${name}: deleted git add rule asks again`);
    assert.equal(tAfterDel.autoApproved.length, 0);

    // Disable switch -> no auto-approve and the card has NO remember offer. Not a read: Smart approvals
    // (TS 76b70b9d1) run reads without any card, so every Claude probe here is a command that writes.
    const enOff = await api(base, token, "/api/approval-rules/enabled", "PUT", { enabled: false });
    assert.equal(enOff.status, 200);
    const tWhenOff = await runTurn(cAfterDel.sock, `${name}:when-off-ls`, "RUN: touch off-probe");
    assert.equal(tWhenOff.approvals.length, 1, `${name}: switch OFF stops auto-approve`);
    assert.equal(tWhenOff.approvals[0].remember, undefined, `${name}: switch OFF drops remember offer`);
    cAfterDel.sock.close();

    // Re-enable switch and verify __assistant__ NEVER offers remember/rule or auto-approves via project's `ls` rule
    assert.equal((await api(base, token, "/api/approval-rules/enabled", "PUT", { enabled: true })).status, 200);
    const aCreate = await api(base, token, "/api/project/__assistant__/chat/sessions", "POST", {
      providerId: "claude",
      title: "rem-asst",
      assistant: true,
    });
    assert.ok(aCreate.status === 200 || aCreate.status === 201);
    const aSock = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(aCreate.body.data.id)}?providerId=claude&token=${encodeURIComponent(token)}`);
    await aSock.waitFor((e) => e.type === "session_state", 10000, `${name} assistant session_state`);
    // Turn auto_readonly_commands OFF so `ls` asks on Assistant!
    const aSetCur = (await api(base, token, "/api/assistant/settings")).body.data;
    const aCfg = aSetCur.settings ?? aSetCur;
    assert.equal((await api(base, token, "/api/assistant/settings", "PUT", { ...aCfg, auto_readonly_commands: false, permission_mode: "ask", act_on_own: false })).status, 200);
    const tAsst = await runTurn(aSock, `${name}:asst-no-remember`, "RUN: ls", {
      onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false }),
    });
    assert.equal(tAsst.approvals.length, 1, `${name}: Assistant must ask on ls even with project ls rule`);
    assert.equal(tAsst.autoApproved.length, 0);
    assert.equal(tAsst.approvals[0].remember, undefined, `${name}: Assistant card has NO remember`);
    assert.equal(tAsst.approvals[0].rule, undefined, `${name}: Assistant card has NO legacy rule`);
    aSock.close();

    return {
      legacyRule: denyTurn.approvals[0].rule,
      suggestTrace,
      allNormalized,
      codexDecisions: codexSummary.decisions,
      collabWsIgnoredOk,
      assistantHasRemember: tAsst.approvals[0].remember !== undefined,
      assistantHasRule: tAsst.approvals[0].rule !== undefined,
    };
  } finally {
    globalSock.close();
  }
}

const tsRes = await runSide("ts", ts, tsWs, process.env.PPM_HOME);
const rsRes = await runSide("rs", rs, rsWs, process.env.PPM_RS_HOME);
assert.deepEqual(rsRes, tsRes, "TS vs Rust remembered approvals mismatch");

// ── 8. Rust-only hardening check: corrupt/unsupported approval-rules.json preserves existing bytes,
//       surfaces persistence failure separately via chat `error` frame, still executes the one-shot
//       approved tool call, and asks again on the next turn.
{
  const rsToken = readToken(process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth");
  const rulesPath = join(process.env.PPM_RS_HOME, "approval-rules.json");
  const preservedRaw = JSON.stringify({ version: 2, projects: { "/keep/future": [{ key: "edits", label: "file edits" }] } });
  writeFileSync(rulesPath, preservedRaw, { mode: 0o600 });

  // Disable remembered approvals so legacy PreToolUse approval card is exercised cleanly.
  assert.equal((await api(rs, rsToken, "/api/approval-rules/enabled", "PUT", { enabled: false })).status, 200);
  const createRes = await api(rs, rsToken, "/api/project/remapp/chat/sessions", "POST", {
    providerId: "claude",
    title: "save-err-check",
  });
  assert.ok(createRes.status === 200 || createRes.status === 201);
  const sid = createRes.body.data.id;
  const sock = await openSocket(`${rsWs}/ws/project/remapp/chat/${encodeURIComponent(sid)}?providerId=claude&token=${encodeURIComponent(rsToken)}`);
  await sock.waitFor((e) => e.type === "session_state", 10000, "rs save-err session_state");

  const t1 = await runTurn(sock, "rs:save-err-one-shot", "RUN: git init persist-check-1", {
    onApproval: (f, s) => s.send({
      type: "approval_response",
      requestId: f.requestId,
      approved: true,
      data: { scope: "project" },
    }),
  });
  assert.equal(t1.approvals.length, 1, "rs: first git init asks");
  assert.ok(t1.done, "rs: one-shot approved turn still completes");
  assert.ok(
    typeof t1.error === "string" && t1.error.includes("could not save the project approval rule"),
    `rs: persistence failure must be surfaced separately, got: ${JSON.stringify(t1.error)}`,
  );
  assert.ok(
    t1.toolResults.some((tr) => !tr.isError && String(tr.output ?? "").includes("persist-check-1")),
    `rs: one-shot approved tool must still execute: ${JSON.stringify(t1.toolResults)}`,
  );
  assert.equal(readFileSync(rulesPath, "utf8"), preservedRaw, "rs: unsupported approval-rules.json bytes must remain intact");

  // Next turn with same prefix must still ask because persistence failed.
  const t2 = await runTurn(sock, "rs:save-err-still-asks", "RUN: git init persist-check-2", {
    onApproval: (f, s) => s.send({ type: "approval_response", requestId: f.requestId, approved: false }),
  });
  assert.equal(t2.approvals.length, 1, "rs: failed save must not grant future calls");
  sock.close();
}

console.log("PASS p8-remembered-approvals (TS==Rust: legacy rule+chat/project scope+0600+deny message, switch OFF/ON+tally suggest+forged-field isolation+auto_approved+useCount, denylist re-check, viewer=0 guard, Codex commandActions unwrap, ppm:session_collab HTTP+auto_approved, delete/disable/assistant isolation; rs: corrupt/unsupported save-error surfacing & preservation)");
