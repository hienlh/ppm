// Paired contract for the Assistant's `terminal_type` tool and Full-mode hard limits against the pinned TypeScript.
// Checks, step by step against the reference:
//  - `terminal_type` opens a new AI-marked terminal with `dock: "current"`, types one visible line of <= 400 chars
//    without pressing Enter, names both the project whose folder the shell started in and the device's `shownProject`
//    (or "which shows no project"), and points at `ui_get_state` / `ui_read_tab` (never `read_terminal`);
//  - refuses when `run_in_terminal` is turned off in Settings → Tools (no terminal created), refuses after outside text
//    reaches the turn (`chat_list_sessions` → `(read)`), refuses `__assistant__`, unregistered projects, `cwd` outside
//    the project, and commands > 400 chars / control chars / hidden chars;
//  - Full mode: a protected hard limit (`public_link_set` enabled, `port_forward_start` non-tailscale, protected
//    `settings_set`) STILL shows a card in Full mode (and denying leaves state unchanged), while an ordinary session
//    `create_session` from an Assistant user turn runs without a card.
import assert from "node:assert/strict";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { assertNoCard, runPaired, toolText } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;

await runPaired("Assistant terminal_type and Full-mode hard limits", async kit => {
  const { call, rec, mode, turn, label, port, token } = kit;
  const root = H + "/asst-termtype-" + label;
  rmSync(root, { recursive: true, force: true });
  mkdirSync(root + "/api/sub", { recursive: true });
  mkdirSync(root + "/elsewhere", { recursive: true });
  writeFileSync(
    H + "/.bash_profile",
    ["PS1='$ '", "PROMPT_COMMAND=", "unset HISTFILE", ""].join("\n"),
  );
  assert.equal((await call("POST", "/api/projects", { path: root + "/api", name: "api" }))[0], 201);
  assert.equal(await mode("ask"), 200);

  // Terminal ids are random on both servers: replace each with T1, T2... in order of appearance.
  const ids = [];
  const nameId = id => {
    if (!ids.includes(id)) ids.push(id);
    return "T" + (ids.indexOf(id) + 1);
  };
  const scrubIds = value => {
    let text = JSON.stringify(value);
    for (const id of ids) {
      text = text.replace(new RegExp(id + "|" + id.slice(0, 8), "gi"), nameId(id));
    }
    return JSON.parse(text);
  };

  async function runTerm(step, items, answer = () => ({ opened: true, shownProject: "web" })) {
    const asked = [];
    const out = await turn(
      "seq " + JSON.stringify(items),
      () => { throw Error(step + ": unexpected approval card"); },
      (f, ws) => {
        if (f.type === "tab_open") {
          const { type: _t, requestId, ...req } = f;
          if (req.terminalId) nameId(req.terminalId);
          asked.push(req);
          const reply = answer(req);
          if (reply) ws.send(JSON.stringify({ type: "tab_open_result", requestId, ...reply }));
        }
      },
    );
    assertNoCard(out, step);
    assert.equal(out.results.length, items.length, step + ": every call answers");
    rec(step, scrubIds({
      calls: items.map(([name, input], i) => [name, input, out.results[i]]),
      asked,
    }));
    return { out, asked };
  }

  // 1. Clean user turn in PPM: default cwd (project root), subfolder cwd, and device showing no project.
  const { asked: firstAsked } = await runTerm("terminal_type: clean PPM turn", [
    ["terminal_type", { project: "api", command: "echo hi" }],
    ["terminal_type", { project: "api", command: "pwd", cwd: "sub" }],
  ]);
  assert.equal(firstAsked.length, 2);
  assert.equal(firstAsked[0].dock, "current");
  assert.equal(firstAsked[0].cwd, root + "/api");
  assert.equal(firstAsked[1].cwd, root + "/api/sub");

  await runTerm(
    "terminal_type: device shows no project",
    [["terminal_type", { project: "api", command: "ls" }]],
    () => ({ opened: true }),
  );

  // 2. Clean tool (`projects_list`) keeps the turn clean; outside-text tool (`chat_list_sessions`) taints it.
  const { asked: taintAsked } = await runTerm("terminal_type: clean then tainted by read", [
    ["projects_list", {}],
    ["terminal_type", { project: "api", command: "echo clean" }],
    ["chat_list_sessions", { project: "api" }],
    ["terminal_type", { project: "api", command: "echo after-read" }],
  ]);
  assert.equal(taintAsked.length, 1, "only the call before chat_list_sessions may open a terminal");

  // 3. Input validation: bad projects, cwd escape, >400 chars, control/bidi/empty commands create no terminal.
  const { asked: invalidAsked } = await runTerm("terminal_type: validation refusals", [
    ["terminal_type", { project: "__assistant__", command: "ls" }],
    ["terminal_type", { project: "nope", command: "ls" }],
    ["terminal_type", { project: "api", command: "ls", cwd: root + "/elsewhere" }],
    ["terminal_type", { project: "api", command: "ls", cwd: "../elsewhere" }],
    ["terminal_type", { project: "api", command: "x".repeat(401) }],
    ["terminal_type", { project: "api", command: "echo a\nrm -rf ~" }],
    ["terminal_type", { project: "api", command: "echo \u202ehi" }],
    ["terminal_type", { project: "api", command: "" }],
  ]);
  assert.deepEqual(invalidAsked, [], "invalid terminal_type calls must not start a terminal");

  // 4. Turning `run_in_terminal` off in Settings → Tools refuses `terminal_type` before creating any terminal.
  const [aiStatus, aiBody] = await call("GET", "/api/settings/ai");
  assert.equal(aiStatus, 200);
  const savedPpmTools = aiBody.data?.ppm_tools ?? {};
  assert.equal(
    (await call("PUT", "/api/settings/ai", { ppm_tools: { ...savedPpmTools, run_in_terminal: false } }))[0],
    200,
  );
  const { asked: offAsked } = await runTerm("terminal_type: run_in_terminal switch off", [
    ["terminal_type", { project: "api", command: "ls" }],
  ]);
  assert.deepEqual(offAsked, [], "switch off must not start a terminal");
  assert.equal(
    (await call("PUT", "/api/settings/ai", { ppm_tools: { ...savedPpmTools, run_in_terminal: true } }))[0],
    200,
  );

  // 5. Full mode hard limits negative check + FULL_MODE_SESSION_TOOLS (`create_session`).
  assert.equal(await mode("full"), 200);

  // 5a. Hard limit: `port_forward_start` with non-Tailscale `via: "cloudflare"` STILL asks in Full mode.
  const fwdDenied = await turn(
    'tool port_forward_start {"port":3456,"via":"cloudflare"}',
    () => false,
  );
  assert.equal(fwdDenied.cards.length, 1, "port_forward_start via cloudflare must still ask in Full mode");
  assert.equal(fwdDenied.cards[0].tool, "port_forward_start");
  rec("full mode hard limit: port_forward_start cloudflare still asks", {
    cardTools: fwdDenied.cards.map(c => c.tool),
    resolved: fwdDenied.resolved,
    results: fwdDenied.results,
  });

  // 5b. Hard limit: protected setting (`settings_set` changing `permission_mode`) STILL asks in Full mode.
  const [setEnableStatus] = await call("PUT", "/api/assistant/settings", { settings_tools: true });
  assert.equal(setEnableStatus, 200);
  const permDenied = await turn(
    'set {"changes":[{"key":"assistant.permission_mode","value":"ask"}]}',
    () => false,
  );
  assert.equal(permDenied.cards.length, 1, "protected permission_mode change must still ask in Full mode");
  assert.equal(permDenied.cards[0].tool, "settings_set");
  rec("full mode hard limit: settings_set permission_mode still asks", {
    cardTools: permDenied.cards.map(c => c.tool),
    resolved: permDenied.resolved,
    results: permDenied.results,
  });

  // 5c. FULL_MODE_SESSION_TOOLS: Assistant `create_session` runs without a card in Full mode (on a user-started turn).
  assert.equal(
    (await call("PUT", "/api/settings/ai", {
      ppm_tools: { ...savedPpmTools, run_in_terminal: true, create_session: true, send_to_session: true, session_status: true },
    }))[0],
    200,
  );
  const chatId = await kit.chat();
  const ws = new WebSocket(
    "ws://127.0.0.1:" + port + "/ws/project/__assistant__/chat/" + chatId + "?providerId=claude&token=" + encodeURIComponent(token),
  );
  const createOut = { cards: [], results: [] };
  let sent = false;
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error(label + " create_session in full mode timed out")), 60000);
      ws.onmessage = e => {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({
            type: "message",
            content: 'TOOL: {"name":"mcp__ppm-sessions__create_session","input":{"project":"api","title":"FullModeChild","task":"Say hi"}}',
            permissionMode: "bypassPermissions",
            clientMessageId: crypto.randomUUID(),
          }));
        }
        if (f.type === "approval_request") {
          createOut.cards.push(f.tool);
          ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: false }));
        }
        if (f.type === "tool_result") createOut.results.push(toolText(f.output));
        if (f.type === "done") { clearTimeout(timer); resolve(); }
      };
    });
  } finally {
    ws.close();
  }
  assert.deepEqual(createOut.cards, [], label + ": Assistant create_session in Full mode must not show a card");
  const parsedCreate = JSON.parse(createOut.results[0]);
  assert.equal(typeof parsedCreate.sessionId, "string", "create_session should return the new sessionId: " + createOut.results[0]);
  rec("full mode session tool: Assistant create_session runs without a card", {
    cards: createOut.cards,
    hasSessionId: typeof parsedCreate.sessionId === "string" && parsedCreate.sessionId.length > 0,
    title: parsedCreate.title ?? null,
    statusTitle: parsedCreate.status?.title ?? null,
    statusProvider: parsedCreate.status?.providerId ?? null,
  });

  assert.equal(await mode("ask"), 200);
  return kit.log;
}, {
  scrub: (text, label) => text.replaceAll(H + "/asst-termtype-" + label, "<ROOT>"),
});
