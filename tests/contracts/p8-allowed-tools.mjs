// Paired TS == Rust contract for Claude allowedTools & PreToolUse MCP/policy parity (p8-allowed-tools):
// 1. Manager chat in permission_mode "default": mcp__ppm-sessions__report_to_assistant runs with NO approval card.
// 2. Ordinary chat in permission_mode "default":
//    - PPM tab tool (mcp__ppm-tabs__memory_search) & Read inside project run with NO approval card;
//    - External MCP tool (mcp__fixture__echo) & Bash STILL ask with an approval card (hard-limit/PreToolUse boundary);
//    - In bypassPermissions, external MCP tool (mcp__fixture__echo) runs with NO approval card.
// 3. Negative check — Assistant session (__assistant__):
//    - External MCP tool (mcp__fixture__echo via assistant.mcp_servers) STILL asks with an approval card;
//    - Private-path Read (~/.ssh/id_rsa) STILL asks with an approval card.
// 4. Negative check — Design chat (designPolicy, permissionMode "acceptEdits"):
//    - mcp__ppm-design__design_check runs with NO approval card;
//    - External MCP tool (mcp__fixture__echo), out-of-project Read, and Bash ALL ask with an approval card.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { call, check, finish, PORTS, tokens } from "./basic-lib.mjs";

const HOME = process.env.HOME;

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
    async runTurn(label, content, { permissionMode = "default", denyAll = true } = {}) {
      const startIdx = frames.length;
      const approvals = [];
      const onMsg = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "approval_request") {
          approvals.push(f.tool);
          if (denyAll) {
            ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: false }));
          }
        }
      };
      ws.addEventListener("message", onMsg);
      try {
        ws.send(JSON.stringify({ type: "message", content, permissionMode, clientMessageId: crypto.randomUUID() }));
        await waitFor(
          () => frames.slice(startIdx).find((f) => f.type === "done"),
          `${side} done(${label})`,
          30_000,
        );
      } finally {
        ws.removeEventListener("message", onMsg);
      }
      const turnFrames = frames.slice(startIdx);
      const toolResults = turnFrames
        .filter((f) => f.type === "tool_result")
        .map((f) => ({ isError: f.isError === true }));
      return { approvals, toolResults };
    },
    close() {
      try { ws.close(); } catch {}
    },
  };
}

function mcpCallsRecorded(marker) {
  if (!existsSync("/scratch/mcp-calls")) return 0;
  return readFileSync("/scratch/mcp-calls", "utf8").split("\n").filter((l) => l === marker).length;
}

async function runSide(side) {
  const projDir = `/scratch/allowed-proj-${side}`;
  const outsideDir = `/scratch/allowed-outside-${side}`;
  mkdirSync(join(projDir, "designs", "demo"), { recursive: true });
  mkdirSync(outsideDir, { recursive: true });
  mkdirSync(join(HOME, ".ssh"), { recursive: true });
  writeFileSync(join(HOME, ".ssh", "id_rsa"), "SSH_PRIVATE_KEY_FIXTURE\n");
  writeFileSync(join(projDir, "note.txt"), "project note text\n");
  writeFileSync(join(outsideDir, "secret.txt"), "OUTSIDE_SECRET_TEXT\n");
  writeFileSync(join(projDir, "designs", "demo", "index.html"), "<h1>Sample</h1>");
  writeFileSync(join(projDir, "designs", "demo", "design.json"), JSON.stringify({ title: "Demo", entry: "index.html" }));
  writeFileSync(join(projDir, "designs", "DESIGN.md"), "# Scratch system");
  execFileSync("git", ["init", "-q", projDir]);
  execFileSync("git", ["-C", projDir, "config", "user.email", "test@example.com"]);
  execFileSync("git", ["-C", projDir, "config", "user.name", "Test"]);
  execFileSync("git", ["-C", projDir, "add", "."]);
  execFileSync("git", ["-C", projDir, "commit", "-q", "-m", "init"]);

  // Configure external stdio MCP server `fixture` for ordinary/design chats (~/.claude.json) AND Assistant settings.
  const claudeCfgPath = join(HOME, ".claude.json");
  const claudeCfg = existsSync(claudeCfgPath) ? JSON.parse(readFileSync(claudeCfgPath, "utf8")) : {};
  claudeCfg.mcpServers = {
    fixture: { command: "/usr/bin/python3", args: ["/fixtures/fixtures/mcp-echo.py"] },
  };
  writeFileSync(claudeCfgPath, JSON.stringify(claudeCfg));
  try { rmSync("/scratch/mcp-calls"); } catch {}

  assert.equal((await call(side, "/api/projects", "POST", { name: "demo", path: projDir })).status, 201);
  assert.equal(
    (await call(side, "/api/settings/ai", "PUT", {
      providers: { claude: { permission_mode: "default" } },
      ppm_tools: { memory_search: true, open_file: true },
    })).status,
    200,
  );
  assert.equal(
    (await call(side, "/api/assistant/settings", "PUT", {
      mcp_servers: [
        {
          name: "fixture",
          enabled: true,
          transport: "stdio",
          command: "/usr/bin/python3",
          args: ["/fixtures/fixtures/mcp-echo.py"],
        },
      ],
    })).status,
    200,
  );

  const out = {};

  // ---- Scenario 1: Manager chat in default mode calling mcp__ppm-sessions__report_to_assistant ----
  const mgrRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "DemoMgr" });
  assert.equal(mgrRes.status, 201);
  const mgrId = mgrRes.body.data.id;
  assert.equal((await call(side, "/api/assistant/managers/demo", "PUT", { sessionId: mgrId })).status, 200);

  const mgrWs = openChatWs(side, "demo", mgrId);
  await mgrWs.ready();
  const s1 = await mgrWs.runTurn(
    "mgr-report-default",
    "VAULTTOOL: " +
      JSON.stringify({
        name: "report_to_assistant",
        input: { kind: "needs_decision", title: `Allowed probe ${side}`, body: "No approval card expected" },
      }),
    { permissionMode: "default" },
  );
  mgrWs.close();
  const cardsRes = await call(side, "/api/assistant/cards?status=open");
  const cardCreated = (cardsRes.body?.data?.cards ?? []).some((c) => c.title === `Allowed probe ${side}`);
  out.scenario1_managerMcpDefault = {
    approvals: s1.approvals,
    cardCreated,
  };

  // ---- Scenario 2: Ordinary chat in default vs bypass ----
  const ordRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "OrdDefault" });
  assert.equal(ordRes.status, 201);
  const ordWs = openChatWs(side, "demo", ordRes.body.data.id);
  await ordWs.ready();

  // 2a: PPM tab tool + in-project Read run without approval cards in default mode.
  const s2Tab = await ordWs.runTurn("ord-tab-default", 'TABTOOL: [["memory_search",{"query":"probe"}]]', {
    permissionMode: "default",
  });
  const s2Read = await ordWs.runTurn(
    "ord-read-default",
    "TOOL: " + JSON.stringify({ name: "Read", input: { file_path: join(projDir, "note.txt") } }),
    { permissionMode: "default" },
  );
  // 2b: External MCP tool & Bash still ask in default mode (PreToolUse boundary).
  const s2Ext = await ordWs.runTurn("ord-ext-default", `MCP: default-ext-${side}`, { permissionMode: "default" });
  const s2Bash = await ordWs.runTurn("ord-bash-default", "RUN: printf nope >> default_bash.txt", {
    permissionMode: "default",
  });
  ordWs.close();

  // 2c: Bypass mode lets external MCP tool run with zero approvals.
  const bypRes = await call(side, "/api/project/demo/chat/sessions", "POST", { providerId: "claude", title: "OrdBypass" });
  assert.equal(bypRes.status, 201);
  const bypWs = openChatWs(side, "demo", bypRes.body.data.id);
  await bypWs.ready();
  const s2Bypass = await bypWs.runTurn("ord-ext-bypass", `MCP: bypass-ext-${side}`, {
    permissionMode: "bypassPermissions",
  });
  bypWs.close();

  out.scenario2_ordinaryDefaultAndBypass = {
    tabApprovals: s2Tab.approvals,
    readApprovals: s2Read.approvals,
    extDefaultApprovals: s2Ext.approvals,
    extDefaultCalled: mcpCallsRecorded(`default-ext-${side}`),
    bashDefaultApprovals: s2Bash.approvals,
    bashDefaultFileCreated: existsSync(join(projDir, "default_bash.txt")),
    extBypassApprovals: s2Bypass.approvals,
    extBypassCalled: mcpCallsRecorded(`bypass-ext-${side}`),
  };

  // ---- Scenario 3: Negative check — Assistant session asks for external MCP tool & private Read ----
  const asstRes = await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    providerId: "claude",
    title: "AsstNeg",
    assistant: true,
  });
  assert.equal(asstRes.status, 201);
  const asstWs = openChatWs(side, "__assistant__", asstRes.body.data.id);
  await asstWs.ready();
  const s3Ext = await asstWs.runTurn("asst-ext-mcp", `MCP: asst-ext-${side}`, { permissionMode: "bypassPermissions" });
  const s3PrivRead = await asstWs.runTurn(
    "asst-private-read",
    "TOOL: " + JSON.stringify({ name: "Read", input: { file_path: join(HOME, ".ssh", "id_rsa") } }),
    { permissionMode: "bypassPermissions" },
  );
  asstWs.close();

  out.scenario3_assistantNegative = {
    extMcpApprovals: s3Ext.approvals,
    extMcpCalled: mcpCallsRecorded(`asst-ext-${side}`),
    privateReadApprovals: s3PrivRead.approvals,
  };

  // ---- Scenario 4: Negative check — Design chat gets only design_check, asks for external MCP / outside Read / Bash ----
  const desRes = await call(side, "/api/project/demo/chat/sessions", "POST", {
    providerId: "claude",
    title: "DesignNeg",
    designSlug: "demo",
  });
  assert.equal(desRes.status, 201);

  const globalWs = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/global?token=${encodeURIComponent(tokens[side])}`);
  await new Promise((resolve, reject) => {
    globalWs.onmessage = (e) => {
      if (JSON.parse(e.data).type === "global_ready") resolve();
    };
    globalWs.onerror = reject;
  });
  let designChecksAnswered = 0;
  globalWs.onmessage = async (e) => {
    const ev = JSON.parse(e.data);
    if (ev.type !== "design:check_request") return;
    designChecksAnswered++;
    await call(side, `/api/project/demo/designs/demo/check/${ev.requestId}`, "POST", {
      file: "index.html",
      frame: "phone",
      viewport: { width: 320, height: 640 },
      page: { width: 320, height: 640 },
      counts: {},
      findings: [],
    });
  };

  const desWs = openChatWs(side, "demo", desRes.body.data.id);
  await desWs.ready();
  const s4Check = await desWs.runTurn("design-check", "CANVAS: text", { permissionMode: "acceptEdits" });
  const s4Ext = await desWs.runTurn("design-ext-mcp", `MCP: design-ext-${side}`, { permissionMode: "acceptEdits" });
  const s4OutRead = await desWs.runTurn(
    "design-outside-read",
    "TOOL: " + JSON.stringify({ name: "Read", input: { file_path: join(outsideDir, "secret.txt") } }),
    { permissionMode: "acceptEdits" },
  );
  const s4Bash = await desWs.runTurn("design-bash", "RUN: printf nope >> design_bash.txt", {
    permissionMode: "acceptEdits",
  });
  desWs.close();
  globalWs.close();

  out.scenario4_designNegative = {
    designCheckApprovals: s4Check.approvals,
    designChecksAnswered,
    extMcpApprovals: s4Ext.approvals,
    extMcpCalled: mcpCallsRecorded(`design-ext-${side}`),
    outsideReadApprovals: s4OutRead.approvals,
    bashApprovals: s4Bash.approvals,
    bashFileCreated: existsSync(join(projDir, "design_bash.txt")),
  };

  return out;
}

const tsOut = await runSide("ts");
const rsOut = await runSide("rs");

for (const key of [
  "scenario1_managerMcpDefault",
  "scenario2_ordinaryDefaultAndBypass",
  "scenario3_assistantNegative",
  "scenario4_designNegative",
]) {
  check(`p8-allowed-tools ${key} TS==Rust`, JSON.stringify(tsOut[key]) === JSON.stringify(rsOut[key]), {
    ts: tsOut[key],
    rs: rsOut[key],
  });
}

// Explicit absolute invariants (prevent matching on a shared bug).
check("TS+Rust manager report_to_assistant has 0 approvals in default", tsOut.scenario1_managerMcpDefault.approvals.length === 0 && rsOut.scenario1_managerMcpDefault.approvals.length === 0 && rsOut.scenario1_managerMcpDefault.cardCreated, { ts: tsOut.scenario1_managerMcpDefault, rs: rsOut.scenario1_managerMcpDefault });
check("TS+Rust Assistant asks for external MCP tool", tsOut.scenario3_assistantNegative.extMcpApprovals.includes("mcp__fixture__echo") && rsOut.scenario3_assistantNegative.extMcpApprovals.includes("mcp__fixture__echo") && rsOut.scenario3_assistantNegative.extMcpCalled === 0, { ts: tsOut.scenario3_assistantNegative, rs: rsOut.scenario3_assistantNegative });
check("TS+Rust Design allows design_check only and asks for external MCP + outside Read + Bash", tsOut.scenario4_designNegative.designCheckApprovals.length === 0 && rsOut.scenario4_designNegative.designCheckApprovals.length === 0 && rsOut.scenario4_designNegative.extMcpApprovals.includes("mcp__fixture__echo") && rsOut.scenario4_designNegative.outsideReadApprovals.includes("Read") && rsOut.scenario4_designNegative.bashApprovals.includes("Bash"), { ts: tsOut.scenario4_designNegative, rs: rsOut.scenario4_designNegative });

finish("p8-allowed-tools");
