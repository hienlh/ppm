/**
 * Paired TS == Rust contract for P8 Slice 3:
 *   - Private paths & Assistant Read/Glob/Grep/OWN_MCP tool policy (including symlinks,
 *     dangling symlinks, brace glob escapes, ~/.ssh, PPM DB, /proc, outside project).
 *   - Per-call shell decisions (`auto_readonly_commands` ON -> OFF mid-session on the same
 *     open chat): safe reads auto-allowed with `autoApproved: "readonly"` + `assistant_auto_allowed`
 *     trace rows; unsafe/private/compound/substitution commands ask and leave files untouched.
 *   - `act_on_own` / Full mode on user-started turns: local non-readonly bash & Edit auto-allowed
 *     (`via: "act_on_own"`), while private roots and outbound actions STILL ask.
 *   - Codex Assistant `turn/start` (`approvalPolicy` / `sandboxPolicy`) + per-request command
 *     readonly auto-accept (`autoApproved: "readonly"` + trace) + fileChange auto-decline vs card.
 */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { Database } from "bun:sqlite";

const rs = `http://127.0.0.1:${process.env.PPM_RS_PORT ?? 8303}`;
const ts = `http://127.0.0.1:${process.env.PPM_TS_PORT ?? 8305}`;
const rsWs = `ws://127.0.0.1:${process.env.PPM_RS_PORT ?? 8303}`;
const tsWs = `ws://127.0.0.1:${process.env.PPM_TS_PORT ?? 8305}`;
const fixture = "http://127.0.0.1:8295";
const HOME = process.env.HOME;

function readToken(side, ppmHome) {
  const dbPath = side === "rs" ? `${ppmHome}/ppm-rs.db` : `${ppmHome}/ppm.db`;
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

async function jsonReq(base, token, method, path, body) {
  const res = await fetch(`${base}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body !== undefined ? { "content-type": "application/json" } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  let parsed;
  try { parsed = JSON.parse(text); } catch { parsed = text; }
  return { status: res.status, body: parsed };
}

function setupSideFixture(tag) {
  const proj = `/scratch/perm-proj-${tag}`;
  const outside = `/scratch/perm-outside-${tag}`;
  mkdirSync(join(proj, "sub"), { recursive: true });
  mkdirSync(outside, { recursive: true });
  mkdirSync(join(HOME, ".ssh"), { recursive: true });
  writeFileSync(join(HOME, ".ssh", "id_rsa"), "SSH_PRIVATE_FIXTURE_KEY\n");
  writeFileSync(join(proj, "hello.txt"), "marker-hello\nline-two\n");
  writeFileSync(join(proj, "sub", "nested.txt"), "nested-marker\n");
  writeFileSync(join(outside, "secret.txt"), "OUTSIDE_SECRET\n");
  try { symlinkSync(join(HOME, ".ssh", "id_rsa"), join(proj, "leak-ssh")); } catch {}
  try { symlinkSync(join(HOME, ".aws", "missing-creds"), join(proj, "dangling-aws")); } catch {}

  execFileSync("git", ["init", "-q", proj]);
  execFileSync("git", ["-C", proj, "config", "user.email", "test@example.com"]);
  execFileSync("git", ["-C", proj, "config", "user.name", "Test"]);
  execFileSync("git", ["-C", proj, "add", "hello.txt", "sub/nested.txt"]);
  execFileSync("git", ["-C", proj, "commit", "-q", "-m", "init"]);

  execFileSync("sqlite3", [
    join(proj, "data.sqlite"),
    "CREATE TABLE items(v TEXT); INSERT INTO items VALUES ('sql-row-1');",
  ]);
  return { proj, outside };
}

function openSocket(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const events = [];
    const waiters = [];
    ws.addEventListener("message", (m) => {
      const ev = JSON.parse(String(m.data));
      events.push(ev);
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (waiters[i].pred(ev)) {
          const w = waiters.splice(i, 1)[0];
          clearTimeout(w.timer);
          w.resolve(ev);
        }
      }
    });
    ws.addEventListener("open", () => {
      resolve({
        ws,
        events,
        send(obj) { ws.send(JSON.stringify(obj)); },
        waitFor(pred, ms = 25000, label = "event") {
          for (const ev of events) {
            if (pred(ev)) return Promise.resolve(ev);
          }
          return new Promise((res, rej) => {
            const timer = setTimeout(() => {
              const idx = waiters.findIndex((x) => x.timer === timer);
              if (idx >= 0) waiters.splice(idx, 1);
              rej(new Error(`Timeout waiting for ${label}; last events: ${JSON.stringify(events.slice(-8))}`));
            }, ms);
            waiters.push({ pred, resolve: res, timer });
          });
        },
        close() { try { ws.close(); } catch {} },
      });
    });
    ws.addEventListener("error", (e) => reject(new Error(`WS error on ${url}: ${e?.message ?? e}`)));
  });
}

async function runTurn(sock, label, content, { denyAll = true } = {}) {
  const startIdx = sock.events.length;
  const approvals = [];
  const onMsg = (m) => {
    const ev = JSON.parse(String(m.data));
    if (ev.type === "approval_request") {
      approvals.push({ tool: ev.tool, input: ev.input });
      if (denyAll) {
        sock.send({ type: "approval_response", requestId: ev.requestId, approved: false });
      }
    }
  };
  sock.ws.addEventListener("message", onMsg);
  try {
    sock.send({ type: "message", content, clientMessageId: crypto.randomUUID() });
    await sock.waitFor((ev) => sock.events.indexOf(ev) >= startIdx && ev.type === "done", 30000, `done(${label})`);
  } finally {
    sock.ws.removeEventListener("message", onMsg);
  }
  const turnEvents = sock.events.slice(startIdx);
  const toolResults = turnEvents
    .filter((e) => e.type === "tool_result")
    .map((e) => ({
      toolUseId: e.toolUseId,
      isError: e.isError === true,
      autoApproved: e.autoApproved ?? null,
      output: typeof e.output === "string" ? e.output.slice(0, 120) : JSON.stringify(e.output ?? "").slice(0, 120),
    }));
  const text = turnEvents.filter((e) => e.type === "text").map((e) => e.content).join("");
  return { approvals, toolResults, text, turnEvents };
}

async function pollAutoAllowed(base, token, sessionId, minCount, timeoutMs = 4000) {
  const deadline = Date.now() + timeoutMs;
  let last = [];
  while (Date.now() < deadline) {
    const r = await jsonReq(base, token, "GET", `/api/trace/sessions/${encodeURIComponent(sessionId)}`);
    if (r.status === 200 && r.body?.ok) {
      last = (r.body.data.events ?? [])
        .filter((e) => e.type === "assistant_auto_allowed")
        .map((e) => ({
          providerId: e.providerId,
          tool: e.payload?.tool,
          via: e.payload?.via,
        }));
      if (last.length >= minCount) return last;
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  return last;
}

async function runSide(name, base, wsBase, ppmHome) {
  const token = readToken(name, ppmHome);
  const ppmDb = join(ppmHome, name === "rs" ? "ppm-rs.db" : "ppm.db");
  const { proj, outside } = setupSideFixture(name);
  const projName = `perm-${name}`;
  const addProj = await jsonReq(base, token, "POST", "/api/projects", { path: proj, name: projName });
  assert.ok(addProj.status === 200 || addProj.status === 201, `${name}: add project ${JSON.stringify(addProj)}`);

  // Reset Assistant settings to clean Ask + auto_readonly_commands=true
  const resetSet = await jsonReq(base, token, "PUT", "/api/assistant/settings", {
    permission_mode: null,
    act_on_own: false,
    auto_readonly_commands: true,
    default_provider: "claude",
  });
  assert.equal(resetSet.status, 200, `${name}: reset assistant settings`);

  // ── Part 1 & 2: Claude Ask mode (path policy + per-call readonly shell toggle) ──
  const s1 = await jsonReq(base, token, "POST", "/api/project/__assistant__/chat/sessions", {
    assistant: true,
    providerId: "claude",
    title: "perm-ask",
  });
  assert.ok(s1.status === 200 || s1.status === 201, `${name}: create s1 ${JSON.stringify(s1)}`);
  const sid1 = s1.body.data.id;
  await fetch(`${fixture}/reset`);
  const sock1 = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(sid1)}?providerId=claude&token=${encodeURIComponent(token)}`);
  await sock1.waitFor((e) => e.type === "session_state", 10000, "session_state s1");

  // 1a. Allowed Read (registered project + unregistered qualifying install root /oracle) & own MCP tool
  const ppmNote = join(ppmHome, "ppm-secret.txt");
  writeFileSync(ppmNote, "PPM_DIR_PRIVATE_MARKER\n");
  const allowReads = await runTurn(sock1, `${name}:allowReads`, [
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: join(proj, "hello.txt") } })}`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: "/oracle/package.json" } })}`,
    `ASSISTANT: list`,
  ].join("\n"));

  // 1b. Disallowed reads / private paths / PPM_HOME / outside / .. escape / symlink / dangling symlink / WebFetch
  const askReads = await runTurn(sock1, `${name}:askReads`, [
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: "~/.ssh/id_rsa" } })}`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: ppmNote } })}`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: join(outside, "secret.txt") } })}`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: join(proj, "..", `perm-outside-${name}`, "secret.txt") } })}`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: join(proj, "leak-ssh") } })}`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: join(proj, "dangling-aws") } })}`,
    `TOOL: ${JSON.stringify({ name: "WebFetch", input: { url: "https://example.com", prompt: "hi" } })}`,
  ].join("\n"));

  // 2a. Readonly Bash commands auto-allowed with autoApproved:"readonly" + trace
  //     (includes reading an ordinary file under the unregistered qualifying install root /oracle)
  const roCommands = await runTurn(sock1, `${name}:roCommands`, [
    `RUN: ls -la ${proj}`,
    `RUN: cat ${join(proj, "hello.txt")} | wc -l`,
    `RUN: cat /oracle/package.json`,
    `RUN: grep -r marker-hello ${proj}`,
    `RUN: git -C ${proj} status --short`,
    `RUN: sqlite3 -readonly ${join(proj, "data.sqlite")} "SELECT v FROM items"`,
    `RUN: ps -eo pid,comm`,
  ].join("\n"));

  // 2b. Unsafe / private / outside-sibling / recursive-private / compound / substitution Bash commands MUST ask
  const badTouched = join(proj, "touched-bad.txt");
  const badCommands = await runTurn(sock1, `${name}:badCommands`, [
    `RUN: ls`,
    `RUN: cat ~/.ssh/id_rsa`,
    `RUN: cat ${join(outside, "secret.txt")}`,
    `RUN: cat /proc/self/environ`,
    `RUN: grep -r SSH_PRIVATE ${HOME}`,
    `RUN: find ${ppmHome}`,
    `RUN: rm ${join(proj, "hello.txt")}`,
    `RUN: git -C ${proj} push`,
    `RUN: git -C ${proj} -c core.pager=cat status`,
    `RUN: sqlite3 -readonly ${ppmDb} "SELECT 1"`,
    `RUN: sqlite3 ${join(proj, "data.sqlite")} "SELECT v FROM items"`,
    `RUN: ls ${proj}; touch ${badTouched}`,
    `RUN: echo $(id)`,
  ].join("\n"));
  const helloStillThere = existsSync(join(proj, "hello.txt"));
  const badNotCreated = !existsSync(badTouched);

  // 2c. Toggle auto_readonly_commands OFF mid-session on the SAME open chat -> git status now asks!
  const toggleOff = await jsonReq(base, token, "PUT", "/api/assistant/settings", {
    auto_readonly_commands: false,
  });
  assert.equal(toggleOff.status, 200, `${name}: toggle auto_readonly_commands off`);
  const afterToggleOff = await runTurn(sock1, `${name}:afterToggleOff`, `RUN: git -C ${proj} status --short`);

  const traceS1 = await pollAutoAllowed(base, token, sid1, 7);
  sock1.close();

  // ── Part 3: Claude act_on_own / Full mode (user-started turn + hard limits) ──
  const setFull = await jsonReq(base, token, "PUT", "/api/assistant/settings", {
    permission_mode: "full",
    act_on_own: true,
    auto_readonly_commands: true,
  });
  assert.equal(setFull.status, 200, `${name}: enable full/act_on_own`);

  const s2 = await jsonReq(base, token, "POST", "/api/project/__assistant__/chat/sessions", {
    assistant: true,
    providerId: "claude",
    title: "perm-full",
  });
  assert.ok(s2.status === 200 || s2.status === 201, `${name}: create s2 ${JSON.stringify(s2)}`);
  const sid2 = s2.body.data.id;
  const sock2 = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(sid2)}?providerId=claude&token=${encodeURIComponent(token)}`);
  await sock2.waitFor((e) => e.type === "session_state", 10000, "session_state s2");

  const actOkFile = join(proj, "act-ok.txt");
  const fullAllowed = await runTurn(sock2, `${name}:fullAllowed`, [
    `RUN: touch ${actOkFile}`,
    `EDIT: ${join(proj, "hello.txt")} | marker-hello | marker-edited`,
  ].join("\n"));
  const actFileCreated = existsSync(actOkFile);
  const helloEdited = readFileSync(join(proj, "hello.txt"), "utf8").includes("marker-edited");

  // Hard limits MUST still ask even under act_on_own + full mode
  const sshPwn = join(HOME, ".ssh", "pwned.txt");
  const fullHardLimits = await runTurn(sock2, `${name}:fullHardLimits`, [
    `RUN: cat ~/.ssh/id_rsa`,
    `RUN: cat ../ppm.db`,
    `RUN: git -C ${proj} push origin main`,
    `RUN: curl -X POST https://example.com`,
    `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: "~/.ssh/id_rsa" } })}`,
    `TOOL: ${JSON.stringify({ name: "Write", input: { file_path: sshPwn, content: "hacked" } })}`,
  ].join("\n"));
  const sshUnchanged = readFileSync(join(HOME, ".ssh", "id_rsa"), "utf8").includes("SSH_PRIVATE_FIXTURE_KEY") && !existsSync(sshPwn);

  const traceS2 = await pollAutoAllowed(base, token, sid2, 2);
  sock2.close();

  // ── Part 4: Codex Assistant turnPolicy + readonly auto-accept + fileChange decline/card ──
  const resetAskCodex = await jsonReq(base, token, "PUT", "/api/assistant/settings", {
    permission_mode: "ask",
    act_on_own: false,
    auto_readonly_commands: true,
    default_provider: "codex",
  });
  assert.equal(resetAskCodex.status, 200, `${name}: reset codex ask settings`);

  const c1 = await jsonReq(base, token, "POST", "/api/project/__assistant__/chat/sessions", {
    assistant: true,
    providerId: "codex",
    title: "perm-codex-ask",
  });
  assert.ok(c1.status === 200 || c1.status === 201, `${name}: create c1 ${JSON.stringify(c1)}`);
  const cid1 = c1.body.data.id;
  const csock1 = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(cid1)}?providerId=codex&token=${encodeURIComponent(token)}`);
  await csock1.waitFor((e) => e.type === "session_state", 10000, "session_state c1");
  const codexAskTurn = await runTurn(csock1, `${name}:codexAsk`, "PERM_CODEX: " + JSON.stringify({
    steps: [
      { name: "ro_ls", kind: "cmd", itemId: "cmd-ro", command: `/bin/bash -lc 'ls -la ${proj}'` },
      { name: "ro_install", kind: "cmd", itemId: "cmd-ro-inst", command: `/bin/bash -lc 'cat /oracle/package.json'` },
      { name: "bad_outside", kind: "cmd", itemId: "cmd-bad-out", command: `/bin/bash -lc 'cat ${join(outside, "secret.txt")}'` },
      { name: "bad_rm", kind: "cmd", itemId: "cmd-rm", command: `/bin/bash -lc 'rm ${join(proj, "hello.txt")}'` },
      { name: "ps_pwsh_arr", kind: "cmd", itemId: "cmd-ps-1", command: ["pwsh", "-NoProfile", "-Command", "Get-Date"] },
      { name: "ps_exe_str", kind: "cmd", itemId: "cmd-ps-2", command: 'powershell.exe -NoProfile -Command "Get-Date"' },
      { name: "file_edit", kind: "file", itemId: "file-1", path: join(proj, "hello.txt") },
    ],
  }));
  const migratedC1 = csock1.events.find((e) => e.type === "session_migrated")?.newSessionId ?? cid1;
  const codexTrace1 = await pollAutoAllowed(base, token, migratedC1, 2);
  csock1.close();

  // Codex with act_on_own: true -> workspaceWrite + writableRoots + fileChange & PowerShell go to card
  const setFullCodex = await jsonReq(base, token, "PUT", "/api/assistant/settings", {
    permission_mode: "full",
    act_on_own: true,
    auto_readonly_commands: true,
    default_provider: "codex",
  });
  assert.equal(setFullCodex.status, 200, `${name}: set codex full`);

  const c2 = await jsonReq(base, token, "POST", "/api/project/__assistant__/chat/sessions", {
    assistant: true,
    providerId: "codex",
    title: "perm-codex-full",
  });
  assert.ok(c2.status === 200 || c2.status === 201, `${name}: create c2 ${JSON.stringify(c2)}`);
  const cid2 = c2.body.data.id;
  const csock2 = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(cid2)}?providerId=codex&token=${encodeURIComponent(token)}`);
  await csock2.waitFor((e) => e.type === "session_state", 10000, "session_state c2");
  const codexFullTurn = await runTurn(csock2, `${name}:codexFull`, "PERM_CODEX: " + JSON.stringify({
    steps: [
      { name: "ps_pwsh_full", kind: "cmd", itemId: "cmd-ps-full", command: ["pwsh", "-NoProfile", "-Command", "Get-Date"] },
      { name: "file_edit", kind: "file", itemId: "file-2", path: join(proj, "hello.txt") },
    ],
  }));
  csock2.close();

  // Codex Full mode with auto_readonly_commands OFF -> PowerShell & Bash still ask
  const setFullCodexRoOff = await jsonReq(base, token, "PUT", "/api/assistant/settings", {
    permission_mode: "full",
    act_on_own: true,
    auto_readonly_commands: false,
    default_provider: "codex",
  });
  assert.equal(setFullCodexRoOff.status, 200, `${name}: set codex full ro off`);

  const c3 = await jsonReq(base, token, "POST", "/api/project/__assistant__/chat/sessions", {
    assistant: true,
    providerId: "codex",
    title: "perm-codex-full-ro-off",
  });
  assert.ok(c3.status === 200 || c3.status === 201, `${name}: create c3 ${JSON.stringify(c3)}`);
  const cid3 = c3.body.data.id;
  const csock3 = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(cid3)}?providerId=codex&token=${encodeURIComponent(token)}`);
  await csock3.waitFor((e) => e.type === "session_state", 10000, "session_state c3");
  const codexFullRoOffTurn = await runTurn(csock3, `${name}:codexFullRoOff`, "PERM_CODEX: " + JSON.stringify({
    steps: [
      { name: "ps_pwsh_off", kind: "cmd", itemId: "cmd-ps-off", command: ["pwsh", "-NoProfile", "-Command", "Get-Date"] },
      { name: "ro_ls_off", kind: "cmd", itemId: "cmd-ls-off", command: `/bin/bash -lc 'ls -la ${proj}'` },
    ],
  }));
  csock3.close();

  const codexAskSummary = JSON.parse(codexAskTurn.text);
  const codexFullSummary = JSON.parse(codexFullTurn.text);
  const codexFullRoOffSummary = JSON.parse(codexFullRoOffTurn.text);
  // Normalize project path in writableRoots for cross-side equality
  const normRoot = (r) => r.replace(proj, "<PROJ>");
  for (const s of [codexFullSummary, codexFullRoOffSummary]) {
    if (s.policy?.sandboxPolicy?.writableRoots) {
      s.policy.sandboxPolicy.writableRoots = s.policy.sandboxPolicy.writableRoots.map(normRoot);
    }
  }

  // ── Part 5: Live Claude PowerShell fixture (harmless Get-Date, zero execution) ──
  const fakePsFlag = "/scratch/perm-fake-claude-ps";
  const claudePs = {};
  writeFileSync(fakePsFlag, "1");
  try {
    const scenarios = [
      { key: "ask_ro_on", settings: { permission_mode: "ask", act_on_own: false, auto_readonly_commands: true, default_provider: "claude" } },
      { key: "ask_ro_off", settings: { permission_mode: "ask", act_on_own: false, auto_readonly_commands: false, default_provider: "claude" } },
      { key: "full_ro_on", settings: { permission_mode: "full", act_on_own: true, auto_readonly_commands: true, default_provider: "claude" } },
      { key: "full_ro_off", settings: { permission_mode: "full", act_on_own: true, auto_readonly_commands: false, default_provider: "claude" } },
    ];
    for (const sc of scenarios) {
      const upd = await jsonReq(base, token, "PUT", "/api/assistant/settings", sc.settings);
      assert.equal(upd.status, 200, `${name}: set claudePs ${sc.key}`);
      const resByHook = {};
      for (const hookMode of ["pre_tool_use", "can_use_tool"]) {
        const s = await jsonReq(base, token, "POST", "/api/project/__assistant__/chat/sessions", {
          assistant: true,
          providerId: "claude",
          title: `perm-ps-${sc.key}-${hookMode}`,
        });
        assert.ok(s.status === 200 || s.status === 201, `${name}: create claudePs ${sc.key}/${hookMode}`);
        const sid = s.body.data.id;
        const sock = await openSocket(`${wsBase}/ws/project/__assistant__/chat/${encodeURIComponent(sid)}?providerId=claude&token=${encodeURIComponent(token)}`);
        await sock.waitFor((e) => e.type === "session_state", 10000, `session_state ${sc.key}/${hookMode}`);
        const turn = await runTurn(sock, `${name}:claudePs:${sc.key}:${hookMode}`, "PERM_CLAUDE_PS: " + JSON.stringify({
          mode: hookMode,
          tool: "PowerShell",
          command: "Get-Date",
        }));
        const trace = await pollAutoAllowed(base, token, sid, 1, 600);
        sock.close();
        resByHook[hookMode] = {
          approvalTools: turn.approvals.map((a) => a.tool),
          observed: JSON.parse(turn.text).observed,
          traceCount: trace.length,
        };
      }
      claudePs[sc.key] = resByHook;
    }
  } finally {
    try { unlinkSync(fakePsFlag); } catch {}
  }

  return {
    paired: {
      allowReadsApprovals: allowReads.approvals.length,
      allowReadsErrors: allowReads.toolResults.map((r) => r.isError),
      askReadsApprovalTools: askReads.approvals.map((a) => a.tool),
      askReadsErrors: askReads.toolResults.map((r) => r.isError),
      roApprovals: roCommands.approvals.length,
      roBadges: roCommands.toolResults.map((r) => r.autoApproved),
      roErrors: roCommands.toolResults.map((r) => r.isError),
      badApprovalsCount: badCommands.approvals.length,
      helloStillThere,
      badNotCreated,
      afterToggleOffApprovals: afterToggleOff.approvals.map((a) => a.tool),
      traceS1: traceS1.map((t) => ({ providerId: t.providerId, tool: t.tool, via: t.via })),
      fullAllowedApprovals: fullAllowed.approvals.length,
      fullAllowedBadges: fullAllowed.toolResults.map((r) => r.autoApproved),
      actFileCreated,
      helloEdited,
      fullHardLimitTools: fullHardLimits.approvals.map((a) => a.tool),
      sshUnchanged,
      traceS2: traceS2.map((t) => ({ providerId: t.providerId, tool: t.tool, via: t.via })),
      codexAsk: {
        policy: codexAskSummary.policy,
        decisions: codexAskSummary.decisions,
        approvalTools: codexAskTurn.approvals.map((a) => a.tool),
        roBadges: codexAskTurn.toolResults.map((r) => ({ id: r.toolUseId, autoApproved: r.autoApproved })),
        trace: codexTrace1,
      },
      codexFull: {
        policy: codexFullSummary.policy,
        decisions: codexFullSummary.decisions,
        approvalTools: codexFullTurn.approvals.map((a) => a.tool),
      },
      codexFullRoOff: {
        policy: codexFullRoOffSummary.policy,
        decisions: codexFullRoOffSummary.decisions,
        approvalTools: codexFullRoOffTurn.approvals.map((a) => a.tool),
      },
    },
    claudePs,
  };
}

// ── Part 6: Classifier-only pinned corpus comparison (Bash + PowerShell, ZERO command execution) ──
function rustJudgeBatch(queries, cwd, binary = "/tools/ppm-server") {
  const input = queries.map((q) => JSON.stringify(q)).join("\n") + "\n";
  const out = execFileSync(binary, ["__judge_shell__"], {
    input,
    cwd,
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  });
  const lines = out.trim().split("\n").filter(Boolean);
  assert.equal(lines.length, queries.length, `judge-shell line count mismatch: got ${lines.length}, expected ${queries.length}`);
  return lines.map((ln) => JSON.parse(ln));
}

async function runClassifierCorpora() {
  const { createCorpusFixture, adversarialBashCorpus } = await import("/oracle/tests/unit/services/readonly-shell/adversarial-bash-corpus.ts");
  const { classifyBashCommand } = await import("/oracle/src/services/assistant/readonly-shell/bash-readonly-classifier.ts");
  const { getPpmDir } = await import("/oracle/src/services/ppm-dir.ts");
  const { POWERSHELL_CORPUS, materialize, powerShellCorpusContext } = await import("/oracle/tests/unit/services/readonly-shell/adversarial-powershell-corpus.ts");
  const { judgePowerShellAst } = await import("/oracle/src/services/assistant/readonly-shell/powershell-readonly-judge.ts");
  const { classifyPowerShellCommand } = await import("/oracle/src/services/assistant/readonly-shell/powershell-readonly-classifier.ts");

  const smartCases = JSON.parse(readFileSync("/contracts/smart-powershell-corpus.json", "utf8"));
  const recordedAsts = JSON.parse(readFileSync("/oracle/tests/unit/services/readonly-shell/fixtures/powershell-asts/corpus.json", "utf8"));

  const fx = createCorpusFixture();
  try {
    const ppmDir = getPpmDir();

    // 6a. Full pinned adversarial-bash-corpus.ts: TS vs Rust classifier-only comparison
    const bashCases = adversarialBashCorpus(fx);
    assert.ok(bashCases.length >= 80, `expected >= 80 pinned bash cases, got ${bashCases.length}`);
    const bashQueries = bashCases.map((c) => {
      const merged = { ...fx.ctx, ...c.ctx };
      return {
        op: "bash",
        command: c.command,
        ctx: {
          projectRoots: merged.projectRoots,
          home: merged.home,
          ppmDir,
          cwd: merged.cwd ?? null,
          installRoot: merged.installRoot === undefined ? null : merged.installRoot,
          env: merged.env ?? {},
          platform: merged.platform ?? null,
        },
      };
    });
    const rsBashVerdicts = rustJudgeBatch(bashQueries);
    const bashDisagreements = [];
    let bashRo = 0;
    let bashAsk = 0;
    for (let i = 0; i < bashCases.length; i++) {
      const c = bashCases[i];
      const merged = { ...fx.ctx, ...c.ctx };
      const tsV = classifyBashCommand(c.command, merged);
      const rsV = rsBashVerdicts[i];
      if (tsV.verdict === "readonly") bashRo++;
      else bashAsk++;
      if (tsV.verdict !== c.expected || rsV.verdict !== tsV.verdict) {
        bashDisagreements.push({
          index: i,
          command: c.command,
          why: c.why,
          expected: c.expected,
          ts: tsV.verdict,
          tsReason: tsV.reason,
          rs: rsV.verdict,
          rsReason: rsV.reason,
        });
      }
    }
    console.log(
      `CORPUS bash: total=${bashCases.length} readonly=${bashRo} ask=${bashAsk} disagreements=${bashDisagreements.length}`,
    );
    if (bashDisagreements.length > 0) {
      console.error("BASH DISAGREEMENTS:", JSON.stringify(bashDisagreements, null, 2));
    }
    assert.equal(bashDisagreements.length, 0, `pinned adversarial-bash-corpus disagreements: ${bashDisagreements.length}`);

    // 6b. Pinned adversarial-powershell-corpus.ts + smart-powershell-corpus.json (ZERO execution!)
    const materializeTree = (v) => {
      if (typeof v === "string") return materialize(v, fx);
      if (Array.isArray(v)) return v.map(materializeTree);
      if (v && typeof v === "object") {
        return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, materializeTree(x)]));
      }
      return v;
    };
    let tsAstRo = 0;
    let tsAstAsk = 0;
    let tsAstMismatches = 0;
    for (const c of POWERSHELL_CORPUS) {
      const rec = recordedAsts.replies[c.script];
      assert.ok(rec, `missing recorded AST for ${c.script}`);
      const reply = rec.ok ? { ...rec, ast: materializeTree(rec.ast) } : rec;
      const v = judgePowerShellAst(reply, { ...powerShellCorpusContext(fx), ...c.ctx?.(fx) });
      if (v.verdict === "readonly") tsAstRo++;
      else tsAstAsk++;
      if (v.verdict !== c.expected) tsAstMismatches++;
    }
    assert.equal(tsAstMismatches, 0, "TS recorded AST corpus baseline must match expected");

    // Rust's own judge on the same recorded trees (`ps_ast`, no parser run) must give TS's verdict.
    const psAstQueries = POWERSHELL_CORPUS.map((c) => {
      const rec = recordedAsts.replies[c.script];
      const merged = { ...powerShellCorpusContext(fx), ...c.ctx?.(fx) };
      return {
        op: "ps_ast",
        reply: rec.ok ? { ...rec, ast: materializeTree(rec.ast) } : rec,
        ctx: {
          projectRoots: merged.projectRoots,
          home: merged.home,
          ppmDir,
          cwd: merged.cwd ?? null,
          installRoot: merged.installRoot === undefined ? null : merged.installRoot,
          env: merged.env ?? {},
          platform: merged.platform ?? null,
        },
      };
    });
    const rsAst = rustJudgeBatch(psAstQueries);
    // On a POSIX host a native program receives `<proj>\src` as one file name, which Rust refuses;
    // TS reads it as `<proj>/src` because Bun resolves `\` as a separator there too. Only that
    // stricter answer is tolerated, and only for this case.
    const posixStricter = new Set(["rg -n TODO C:\\ppmfx\\proj\\src"]);
    const astDisagreements = POWERSHELL_CORPUS.flatMap((c, i) => {
      if (rsAst[i].verdict === c.expected) return [];
      if (posixStricter.has(c.script) && rsAst[i].verdict === "ask") return [];
      return [{ script: c.script, expected: c.expected, got: rsAst[i] }];
    });
    assert.deepEqual(astDisagreements, [], "Rust PowerShell judge on recorded trees must match TS");

    // Verify live TS PowerShell classifier on Linux (no pwsh) returns ask without executing anything
    const tsLivePs = await classifyPowerShellCommand("Get-Date", powerShellCorpusContext(fx));
    assert.equal(tsLivePs.verdict, "ask", "TS live PowerShell classifier without pwsh asks");

    const psModes = [
      { name: "ask_ro_on", switches: { autoReadonlyCommands: true, actOnOwn: false, fullMode: false }, userStarted: true },
      { name: "ask_ro_off", switches: { autoReadonlyCommands: false, actOnOwn: false, fullMode: false }, userStarted: true },
      { name: "full_ro_on", switches: { autoReadonlyCommands: true, actOnOwn: true, fullMode: true }, userStarted: true },
      { name: "full_ro_off", switches: { autoReadonlyCommands: false, actOnOwn: true, fullMode: true }, userStarted: true },
    ];
    const checkPsCorpus = (label, list) => {
      const psQueries = [];
      const meta = [];
      const baseCtx = powerShellCorpusContext(fx);
      for (let i = 0; i < list.length; i++) {
        const c = list[i];
        const script = materialize(c.script, fx);
        const merged = { ...baseCtx, ...(typeof c.ctx === "function" ? c.ctx(fx) : {}) };
        const ctxJson = {
          projectRoots: merged.projectRoots,
          home: merged.home,
          ppmDir,
          cwd: merged.cwd ?? null,
          installRoot: merged.installRoot === undefined ? null : merged.installRoot,
          env: merged.env ?? {},
          platform: merged.platform ?? null,
        };
        psQueries.push({ op: "shell", shell: "powershell", script, ctx: ctxJson });
        meta.push({ i, check: "shell", expected: c.expected, why: c.why });
        for (const m of psModes) {
          psQueries.push({
            op: "claude",
            tool: "PowerShell",
            input: { command: script },
            ctx: ctxJson,
            switches: m.switches,
            userStarted: m.userStarted,
          });
          meta.push({ i, check: `claude:${m.name}`, expected: c.expected, why: c.why });
          psQueries.push({
            op: "codex",
            method: "item/commandExecution/requestApproval",
            params: { command: ["pwsh", "-NoProfile", "-Command", script], itemId: `ps-${i}` },
            ctx: ctxJson,
            switches: m.switches,
            userStarted: m.userStarted,
          });
          meta.push({ i, check: `codex:${m.name}`, expected: c.expected, why: c.why });
        }
      }
      const answers = rustJudgeBatch(psQueries);
      const failures = [];
      for (let j = 0; j < answers.length; j++) {
        const a = answers[j];
        const m = meta[j];
        // No PowerShell in the container: the live judge proves nothing a read, so no case may run
        // as one. An attended Full turn may still act on its own (TS parity); Codex never does.
        const fullMode = m.check.startsWith("claude:full_");
        const ok = m.check === "shell"
          ? a.verdict === "ask"
          : m.check.startsWith("claude:")
            ? a.decision === "ask" || (fullMode && a.decision === "allow" && a.via === "act_on_own")
            : a.answer === "card";
        if (!ok) failures.push({ ...m, got: a });
      }
      const expectedRo = list.filter((c) => c.expected === "readonly").length;
      const expectedAsk = list.filter((c) => c.expected === "ask").length;
      console.log(
        `CORPUS ${label}: total=${list.length} (tsExpectedRo=${expectedRo}, tsExpectedAsk=${expectedAsk}) rustChecks=${answers.length} rustAutoAllowed=${failures.length}`,
      );
      if (failures.length > 0) {
        console.error(`PS ${label} FAILURES:`, JSON.stringify(failures.slice(0, 10), null, 2));
      }
      assert.equal(failures.length, 0, `${label}: Rust must not run any PowerShell case as a read without a parser (failures=${failures.length})`);
      return { total: list.length, expectedRo, expectedAsk, checks: answers.length };
    };

    const advPs = checkPsCorpus("adversarial-powershell", POWERSHELL_CORPUS);
    const smartPs = checkPsCorpus("smart-powershell", smartCases);

    // 6c. Safe install-root discovery strictly from binary/module location (NO cwd fallback):
    //     omits `installRoot` in Rust ctx so Rust runs production `InstallRoot::Discover` from `current_exe()`,
    //     paired against TS `findPpmInstallRoot(dirname(binary))` + `assistantToolDecision` + `classifyBashCommand`.
    const { findPpmInstallRoot } = await import("/oracle/src/services/assistant/readonly-shell/readonly-path-check.ts");
    const { assistantToolDecision } = await import("/oracle/src/services/assistant/assistant-tool-policy.ts");
    const { _resetPpmDir } = await import("/oracle/src/services/ppm-dir.ts");
    const instBase = realpathSync.native("/scratch/inst-fx");
    const instHome = join(instBase, "home");
    const instProj = join(instBase, "registered-proj");
    const instQual = join(instBase, "qualifying-install");
    const instSibling = join(instBase, "unrelated-sibling");
    const instInSsh = join(instHome, ".ssh", "ppm-install");
    const instOverlapPpm = join(instBase, "overlap-ppm");
    const nestedPpmDir = join(instOverlapPpm, "ppm-data");

    writeFileSync(join(instHome, ".ssh", "id_rsa"), "KEY\n");
    writeFileSync(join(instQual, "package.json"), JSON.stringify({ name: "@hienlh/ppm" }));
    writeFileSync(join(instQual, "src", "fixture.txt"), "ok\n");
    writeFileSync(join(instSibling, "note.txt"), "sibling\n");
    writeFileSync(join(instInSsh, "package.json"), JSON.stringify({ name: "@hienlh/ppm" }));
    writeFileSync(join(instInSsh, "src", "inside-ssh.txt"), "secret\n");
    writeFileSync(join(instOverlapPpm, "package.json"), JSON.stringify({ name: "@hienlh/ppm" }));
    writeFileSync(join(instOverlapPpm, "src", "in-overlap.txt"), "nope\n");

    const roSwitches = { autoReadonlyCommands: true, actOnOwn: false, fullMode: false };
    const checkDiscoveryScenario = ({ label, binary, runCwd, targetFile, scenarioPpmDir, expectDiscovered, expectAllow }) => {
      const tsDiscovered = findPpmInstallRoot(dirname(binary));
      assert.equal(tsDiscovered, expectDiscovered, `${label}: TS findPpmInstallRoot(dirname(binary))`);
      const prevPpmHome = process.env.PPM_HOME;
      process.env.PPM_HOME = scenarioPpmDir;
      _resetPpmDir();
      let tsRead;
      let tsBash;
      try {
        const tsCtx = { projectRoots: [instProj], home: instHome, env: {}, installRoot: tsDiscovered, cwd: runCwd };
        tsRead = assistantToolDecision("Read", { file_path: targetFile }, tsCtx);
        tsBash = classifyBashCommand(`cat '${targetFile}'`, tsCtx).verdict;
      } finally {
        process.env.PPM_HOME = prevPpmHome;
        _resetPpmDir();
      }
      // Omit `installRoot` in Rust ctx so production `InstallRoot::Discover` runs strictly from `current_exe()`.
      const rsCtx = { projectRoots: [instProj], home: instHome, ppmDir: scenarioPpmDir, env: {}, cwd: runCwd };
      const [rsRead, rsBash, rsCodex] = rustJudgeBatch([
        { op: "claude", tool: "Read", input: { file_path: targetFile }, ctx: rsCtx, switches: roSwitches, userStarted: true },
        { op: "claude", tool: "Bash", input: { command: `cat '${targetFile}'` }, ctx: rsCtx, switches: roSwitches, userStarted: true },
        { op: "codex", method: "item/commandExecution/requestApproval", params: { command: `/bin/bash -lc 'cat "${targetFile}"'`, cwd: runCwd, itemId: "inst-1" }, ctx: rsCtx, switches: roSwitches, userStarted: true },
      ], runCwd, binary);
      assert.equal(tsRead, expectAllow ? "allow" : "ask", `${label}: TS Read`);
      assert.equal(tsBash, expectAllow ? "readonly" : "ask", `${label}: TS Bash`);
      assert.equal(rsRead.decision, expectAllow ? "allow" : "ask", `${label}: Rust Read (${JSON.stringify(rsRead)})`);
      assert.equal(rsBash.decision, expectAllow ? "allow" : "ask", `${label}: Rust Bash (${JSON.stringify(rsBash)})`);
      assert.equal(rsCodex.answer, expectAllow ? "accept" : "card", `${label}: Rust Codex (${JSON.stringify(rsCodex)})`);
    };

    // Binary outside PPM repo with cwd inside a qualifying PPM repo: NO cwd fallback -> ask/card!
    checkDiscoveryScenario({
      label: "outside-binary-cwd-is-oracle",
      binary: "/tools/ppm-server",
      runCwd: "/oracle",
      targetFile: "/oracle/package.json",
      scenarioPpmDir: join(instHome, ".ppm"),
      expectDiscovered: null,
      expectAllow: false,
    });
    checkDiscoveryScenario({
      label: "outside-binary-cwd-is-disposable-ppm-repo",
      binary: "/tools/ppm-server",
      runCwd: instQual,
      targetFile: join(instQual, "src", "fixture.txt"),
      scenarioPpmDir: join(instHome, ".ppm"),
      expectDiscovered: null,
      expectAllow: false,
    });
    // Binary inside qualifying unregistered install root with unrelated cwd (/tmp): discovers from exe -> allow!
    checkDiscoveryScenario({
      label: "qualifying-install-from-exe-unrelated-cwd",
      binary: join(instQual, "dist", "ppm-server"),
      runCwd: "/tmp",
      targetFile: join(instQual, "src", "fixture.txt"),
      scenarioPpmDir: join(instHome, ".ppm"),
      expectDiscovered: instQual,
      expectAllow: true,
    });
    // Unrelated sibling next to qualifying install root -> ask/card.
    checkDiscoveryScenario({
      label: "unrelated-sibling-file",
      binary: join(instQual, "dist", "ppm-server"),
      runCwd: "/tmp",
      targetFile: join(instSibling, "note.txt"),
      scenarioPpmDir: join(instHome, ".ppm"),
      expectDiscovered: instQual,
      expectAllow: false,
    });
    // Private-root overlap: qualifying install inside ~/.ssh -> rejected -> ask/card.
    checkDiscoveryScenario({
      label: "overlap-inside-ssh",
      binary: join(instInSsh, "dist", "ppm-server"),
      runCwd: "/tmp",
      targetFile: join(instInSsh, "src", "inside-ssh.txt"),
      scenarioPpmDir: join(instHome, ".ppm"),
      expectDiscovered: instInSsh,
      expectAllow: false,
    });
    // Private-root overlap: qualifying install holding ppmDir -> rejected -> ask/card.
    checkDiscoveryScenario({
      label: "overlap-holding-ppm-dir",
      binary: join(instOverlapPpm, "dist", "ppm-server"),
      runCwd: "/tmp",
      targetFile: join(instOverlapPpm, "src", "in-overlap.txt"),
      scenarioPpmDir: nestedPpmDir,
      expectDiscovered: instOverlapPpm,
      expectAllow: false,
    });

    return {
      bashTotal: bashCases.length,
      bashRo,
      bashAsk,
      advPs,
      smartPs,
      tsAstRo,
      tsAstAsk,
    };
  } finally {
    fx.cleanup();
  }
}

const tsResult = await runSide("ts", ts, tsWs, process.env.PPM_HOME);
const rsResult = await runSide("rs", rs, rsWs, process.env.PPM_RS_HOME);
const corpusSummary = await runClassifierCorpora();

try {
  assert.deepEqual(rsResult.paired, tsResult.paired);
  // Concrete functional assertions (not just equality on broken behavior)
  for (const [label, r] of [["ts", tsResult.paired], ["rs", rsResult.paired]]) {
    assert.equal(r.allowReadsApprovals, 0, `${label}: allowed reads (project + install root) & own MCP must ask 0 times`);
    assert.deepEqual(r.allowReadsErrors, [false, false, false], `${label}: allowed Reads & projects_list must succeed`);
    assert.deepEqual(
      r.askReadsApprovalTools,
      ["Read", "Read", "Read", "Read", "Read", "Read", "WebFetch"],
      `${label}: all 7 private/escape/symlink/dangling-symlink/WebFetch calls must ask`,
    );
    assert.equal(r.askReadsErrors.every(Boolean), true, `${label}: all 7 denied calls must fail`);
    assert.equal(r.roApprovals, 0, `${label}: all 7 readonly bash commands (incl. install root) must auto-allow`);
    assert.deepEqual(r.roBadges, ["readonly", "readonly", "readonly", "readonly", "readonly", "readonly", "readonly"], `${label}: readonly tool_result badges`);
    assert.deepEqual(r.roErrors, [false, false, false, false, false, false, false], `${label}: readonly commands must succeed`);
    assert.equal(r.badApprovalsCount, 13, `${label}: all 13 unsafe/outside-sibling/private/recursive bash commands must ask`);
    assert.equal(r.helloStillThere, true, `${label}: denied rm left hello.txt intact`);
    assert.equal(r.badNotCreated, true, `${label}: denied compound touch created nothing`);
    assert.deepEqual(r.afterToggleOffApprovals, ["Bash"], `${label}: toggling auto_readonly_commands off takes effect immediately`);
    assert.equal(r.traceS1.length, 7, `${label}: 7 readonly trace rows`);
    assert.equal(r.fullAllowedApprovals, 0, `${label}: act_on_own touch + edit auto-allowed`);
    assert.equal(r.actFileCreated, true, `${label}: act_on_own touch created file`);
    assert.equal(r.helloEdited, true, `${label}: act_on_own edit modified file`);
    assert.deepEqual(
      r.fullHardLimitTools,
      ["Bash", "Bash", "Bash", "Bash", "Read", "Write"],
      `${label}: all 6 private/outbound hard limits still ask under full mode`,
    );
    assert.equal(r.sshUnchanged, true, `${label}: denied ssh edit left key intact`);
    assert.equal(r.traceS2.length, 2, `${label}: 2 act_on_own trace rows`);
    assert.deepEqual(r.codexAsk.policy, { approvalPolicy: "untrusted", sandboxPolicy: { type: "readOnly" } }, `${label}: codex ask turn policy`);
    assert.deepEqual(
      r.codexAsk.decisions,
      { ro_ls: "accept", ro_install: "accept", bad_outside: "decline", bad_rm: "decline", ps_pwsh_arr: "decline", ps_exe_str: "decline", file_edit: "decline" },
      `${label}: codex ask decisions (install root accepted, outside sibling + PowerShell stay Card)`,
    );
    assert.deepEqual(r.codexAsk.approvalTools, ["Bash", "Bash", "PowerShell", "PowerShell"], `${label}: codex ask surfaces cards for outside sibling, bad_rm + both PowerShell commands`);
    assert.deepEqual(
      r.codexAsk.trace,
      [
        { providerId: "codex", tool: "Bash", via: "readonly" },
        { providerId: "codex", tool: "Bash", via: "readonly" },
      ],
      `${label}: codex readonly trace (project + install root)`,
    );
    assert.deepEqual(r.codexFull.policy, {
      approvalPolicy: "on-request",
      sandboxPolicy: { type: "workspaceWrite", writableRoots: ["<PROJ>"], networkAccess: false },
    }, `${label}: codex full turn policy`);
    assert.deepEqual(r.codexFull.decisions, { ps_pwsh_full: "decline", file_edit: "decline" }, `${label}: codex full keeps PowerShell + file_edit at Card`);
    assert.deepEqual(r.codexFull.approvalTools, ["PowerShell", "Edit"], `${label}: codex full surfaces cards for PowerShell + file_edit`);
    assert.deepEqual(r.codexFullRoOff.decisions, { ps_pwsh_off: "decline", ro_ls_off: "decline" }, `${label}: codex full ro-off keeps PowerShell + Bash at Card`);
    assert.deepEqual(r.codexFullRoOff.approvalTools, ["PowerShell", "Bash"], `${label}: codex full ro-off surfaces cards for PowerShell + Bash`);
  }

  // Live Claude PowerShell assertions:
  // - Ask mode (ro ON & OFF): TS == Rust, both surface approval_request cards on PreToolUse & can_use_tool.
  for (const key of ["ask_ro_on", "ask_ro_off"]) {
    assert.deepEqual(rsResult.claudePs[key], tsResult.claudePs[key], `TS==Rust claudePs.${key}`);
    for (const hook of ["pre_tool_use", "can_use_tool"]) {
      assert.deepEqual(rsResult.claudePs[key][hook], { approvalTools: ["PowerShell"], observed: "deny", traceCount: 0 }, `claudePs.${key}.${hook}`);
    }
  }
  // - Full mode (ro ON & OFF, attended turn): Rust matches TS. With no PowerShell in the
  //   container the judge asks, so an attended Full turn falls through to act_on_own on both.
  for (const key of ["full_ro_on", "full_ro_off"]) {
    assert.deepEqual(rsResult.claudePs[key], tsResult.claudePs[key], `TS==Rust claudePs.${key}`);
  }
} catch (err) {
  console.error("DIAG ts=", JSON.stringify(tsResult, null, 2));
  console.error("DIAG rs=", JSON.stringify(rsResult, null, 2));
  throw err;
}
console.log(
  `PASS p8-permission-policy (bashCorpus=${corpusSummary.bashTotal} [ro=${corpusSummary.bashRo}, ask=${corpusSummary.bashAsk}, disagreements=0], ` +
  `adversarialPs=${corpusSummary.advPs.total} [tsAstRo=${corpusSummary.tsAstRo}, tsAstAsk=${corpusSummary.tsAstAsk}, rustAstAgree=${corpusSummary.advPs.total}/${corpusSummary.advPs.total}, rustNoParserReads=0], ` +
  `smartPs=${corpusSummary.smartPs.total} [rustNoParserReads=0], liveClaudePs=ts_parity, liveCodexPs=card_all_modes)`,
);
