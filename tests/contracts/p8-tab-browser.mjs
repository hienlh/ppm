// Paired contract for the 9 browser tab tools on /api/tab-tools-mcp:
// browser_open, browser_snapshot, browser_screenshot, browser_click, browser_type,
// browser_press, browser_scroll, browser_back, browser_wait.
//
// Uses ONLY the disposable fake Chromium binary (/scratch/chrome-bin/chromium -> web-browser-fake-chrome.mjs)
// inside bwrap with real host browsers masked to /usr/bin/false. Never launches real Chrome or touches a display.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";
import { runPaired } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const root = `${H}/tab-browser`;

await runPaired("AI browser tab tools", async (kit) => {
  const { call, rec, label, port } = kit;
  const home = label === "rust" ? process.env.PPM_RS_HOME : process.env.PPM_HOME;
  const db = new Database(`${home}/${label === "rust" ? "ppm-rs.db" : "ppm.db"}`, { readonly: true });
  const { token } = db
    .query(label === "rust" ? "SELECT token FROM auth" : "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'")
    .get();
  db.close();

  mkdirSync(`${root}/app/src`, { recursive: true });
  writeFileSync(`${root}/app/src/a.txt`, "one\ntwo\nthree\n");
  assert.equal((await call("POST", "/api/projects", { path: `${root}/app`, name: "app" }))[0], 201);
  assert.equal((await call("PUT", "/api/settings/ai", { ppm_tools: { open_file: true } }))[0], 200);

  // Mint a real /api/tab-tools-mcp capability token via a Codex fixture turn (same pattern as p8-tab-tools).
  const mintCodexChat = async (title) => {
    const created = await call("POST", "/api/project/app/chat/sessions", { providerId: "codex", title });
    assert.equal(created[0], 201);
    const initialChatId = created[1].data.id;
    const chatId = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/app/chat/${initialChatId}?providerId=codex&token=${encodeURIComponent(token)}`);
      let sent = false;
      let migrated = initialChatId;
      const timer = setTimeout(() => { ws.close(); reject(new Error("codex mint turn timed out")); }, 30_000);
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({ type: "message", content: "tab tools fixture", permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "session_migrated") migrated = f.newSessionId;
        if (f.type === "tab_open") ws.send(JSON.stringify({ type: "tab_open_result", requestId: f.requestId, opened: true }));
        if (f.type === "done") { clearTimeout(timer); ws.close(); resolve(migrated); }
      };
    });
    return { chatId, mcpToken: readFileSync(`/scratch/tab-token-${port}`, "utf8") };
  };

  const { chatId: migratedChatId, mcpToken } = await mintCodexChat("Browser Research");
  const cdpLogPath = `${home}/web-browser/profile/cdp-events.jsonl`;
  const readCdpEvents = () =>
    existsSync(cdpLogPath)
      ? readFileSync(cdpLogPath, "utf8")
          .split("\n")
          .filter(Boolean)
          .map((line) => JSON.parse(line))
      : [];
  let rpcId = 1;
  const mcpRawWith = async (tok, body) => {
    const r = await fetch(`http://127.0.0.1:${port}/api/tab-tools-mcp`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${tok}` },
      body: JSON.stringify(body),
    });
    return [r.status, await r.json()];
  };
  const mcpRaw = (body) => mcpRawWith(mcpToken, body);
  const listBrowserTools = async () => {
    const [status, body] = await mcpRaw({ jsonrpc: "2.0", id: ++rpcId, method: "tools/list" });
    assert.equal(status, 200);
    return body.result.tools.filter((t) => t.name.startsWith("browser_"));
  };
  const callToolWith = async (tok, name, args = {}) => {
    const [status, body] = await mcpRawWith(tok, { jsonrpc: "2.0", id: ++rpcId, method: "tools/call", params: { name, arguments: args } });
    assert.equal(status, 200);
    return {
      error: body.error ?? null,
      isError: body.result?.isError === true,
      content: body.result?.content ?? [],
    };
  };
  const callTool = (name, args = {}) => callToolWith(mcpToken, name, args);

  // 1. Browser OFF (default): tools hidden from tools/list, calls return exact unavailable error.
  rec("1. browser off: tools/list", (await listBrowserTools()).map((t) => t.name));
  rec("1. browser off: call browser_open", await callTool("browser_open", { url: "http://example.test/page-a" }));

  // 2. Browser ON, aiControl OFF: tools still hidden, calls return aiControl-off message.
  assert.equal((await call("PUT", "/api/web-browser/settings", { enabled: true, aiControl: false }))[0], 200);
  rec("2. aiControl off: tools/list", (await listBrowserTools()).map((t) => t.name));
  rec("2. aiControl off: call browser_open", await callTool("browser_open", { url: "http://example.test/page-a" }));

  // 3. Browser ON, aiControl ON: all 9 tools appear with exact names & input schemas.
  assert.equal((await call("PUT", "/api/web-browser/settings", { enabled: true, aiControl: true }))[0], 200);
  const offered = await listBrowserTools();
  rec("3. enabled + aiControl: tools/list", offered.map((t) => ({ name: t.name, inputSchema: t.inputSchema })));

  // 4. Open chat WS for approval cards + open Web Browser viewer WS for live `ai` & `tabs` events.
  const chatWs = new WebSocket(`ws://127.0.0.1:${port}/ws/project/app/chat/${migratedChatId}?providerId=codex&token=${encodeURIComponent(token)}`);
  const approvals = [];
  const approvalWaiters = [];
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("chat ws open timed out")), 10_000);
    chatWs.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_state") { clearTimeout(timer); resolve(); }
      if (f.type === "approval_request") {
        if (approvalWaiters.length) approvalWaiters.shift()(f);
        else approvals.push(f);
      }
    };
  });
  const nextApproval = () =>
    approvals.length
      ? Promise.resolve(approvals.shift())
      : new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error("approval card timed out")), 10_000);
          approvalWaiters.push((f) => { clearTimeout(timer); resolve(f); });
        });

  const openViewer = async () => {
    const [st, body] = await call("POST", "/api/web-browser/session", {});
    assert.equal(st, 200);
    const nonce = body.data.nonce;
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/web-browser?token=${encodeURIComponent(token)}`);
    const msgs = [];
    const waiters = [];
    const notify = () => {
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (waiters[i].pred()) {
          const w = waiters.splice(i, 1)[0];
          clearTimeout(w.timer);
          w.resolve(true);
        }
      }
    };
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("viewer ws timed out")), 10_000);
      ws.onopen = () => ws.send(JSON.stringify({ type: "auth", nonce }));
      ws.onmessage = (ev) => {
        if (typeof ev.data === "string") {
          const m = JSON.parse(ev.data);
          msgs.push(m);
          if (m.type === "hello") { clearTimeout(timer); resolve(); }
          notify();
        }
      };
    });
    return {
      ws,
      msgs,
      send: (o) => ws.send(JSON.stringify(o)),
      waitFor: (pred, ms = 5000) =>
        new Promise((res) => {
          if (pred()) return res(true);
          const timer = setTimeout(() => res(false), ms);
          waiters.push({ pred, resolve: res, timer });
        }),
    };
  };
  const viewer = await openViewer();

  try {
    // The card's input without the wording the Rust server adds (how many hours one Allow lasts).
    const shape = (card) => { const { grantHours, ...input } = card.input; return { tool: card.tool, input }; };
    // 5a. Deny approval card. A second call from the chat while it waits: the reference refuses it as busy, Rust
    // shares the card, so the call ends with the same refusal once the card is denied. Either way it is an error.
    const denyCall = callTool("browser_open", { url: "http://example.test/denied" });
    const denyCard = await nextApproval();
    rec("5a. deny card shape", shape(denyCard));
    const secondCall = callTool("browser_snapshot", {});
    // Rust: the second call reads the chat's rows before it joins the card; denying first would close the card's slot.
    if (label === "rust") await new Promise((resolve) => setTimeout(resolve, 1500));
    if (label !== "rust") rec("5a. second call refused while pending", { isError: (await secondCall).isError });
    assert.equal((await call("POST", `/api/sessions-collab/approvals/${denyCard.requestId}`, { answer: "deny" }))[0], 200);
    rec("5a. deny result", await denyCall);
    if (label === "rust") {
      const shared = await secondCall;
      assert.equal(shared.isError, true, "rust: the second call is refused with the card");
      assert.ok(shared.content[0]?.text?.includes("The user said no"), "rust: it reads the same refusal");
      rec("5a. second call refused while pending", { isError: shared.isError });
    }

    // 5b. allow_once succeeds. The reference lets it cover that one call; Rust takes any Allow as the whole chat's.
    const onceCall = callTool("browser_open", { url: "http://example.test/once" });
    const onceCard = await nextApproval();
    rec("5b. allow_once card shape", shape(onceCard));
    assert.equal((await call("POST", `/api/sessions-collab/approvals/${onceCard.requestId}`, { answer: "allow_once" }))[0], 200);
    rec("5b. allow_once result", await onceCall);

    // 5c. The reference asks again and takes allow_session; Rust asks nothing (one Allow covers the chat).
    if (label === "rust") {
      rec("5c. allow_session result", await callTool("browser_open", { url: "http://example.test/page-a" }));
    } else {
      const sessCall = callTool("browser_open", { url: "http://example.test/page-a" });
      const sessCard = await nextApproval();
      assert.equal((await call("POST", `/api/sessions-collab/approvals/${sessCard.requestId}`, { answer: "allow_session" }))[0], 200);
      rec("5c. allow_session result", await sessCall);
    }

    // Viewer saw active AI control state and an AI-marked tab.
    assert.ok(await viewer.waitFor(() => viewer.msgs.some((m) => m.type === "ai" && m.active === true && m.heldByUser === false)));
    const lastTabs = [...viewer.msgs].reverse().find((m) => m.type === "tabs");
    rec("5d. viewer ai active + ai tab", {
      aiActiveSeen: viewer.msgs.some((m) => m.type === "ai" && m.active === true && m.heldByUser === false),
      hasAiTab: Boolean(lastTabs?.list?.some((t) => t.ai === true && t.url === "http://example.test/page-a")),
    });

    // 6. All 9 tools + argument/scheme validation (zero additional approval cards!).
    rec("6a. open scheme refused", await callTool("browser_open", { url: "file:///etc/passwd" }));
    rec("6b. open missing url", await callTool("browser_open", {}));
    rec("6c. snapshot", await callTool("browser_snapshot", {}));
    rec("6d. screenshot", await callTool("browser_screenshot", {}));
    rec("6e. click missing ref", await callTool("browser_click", {}));
    rec("6f. click unknown ref", await callTool("browser_click", { ref: "e99" }));
    rec("6g. click hidden ref", await callTool("browser_click", { ref: "e4" }));
    rec("6h. click valid ref", await callTool("browser_click", { ref: "e1" }));
    rec("6i. type missing text", await callTool("browser_type", {}));
    rec("6j. type into ref with submit", await callTool("browser_type", { text: "hello-ai", ref: "e2", submit: true }));
    rec("6k. snapshot after type", await callTool("browser_snapshot", {}));
    rec("6l. press missing key", await callTool("browser_press", {}));
    rec("6m. press ArrowDown", await callTool("browser_press", { key: "ArrowDown" }));
    rec("6n. scroll down", await callTool("browser_scroll", { dy: 320 }));
    rec("6o. scroll up", await callTool("browser_scroll", { dy: -150 }));
    rec("6p. scroll clamp", await callTool("browser_scroll", { dy: 99999 }));
    rec("6q. wait ms", await callTool("browser_wait", { ms: 50 }));
    rec("6r. wait text found", await callTool("browser_wait", { text: "hello-ai", ms: 1000 }));
    rec("6s. wait text timeout", await callTool("browser_wait", { text: "never-present-xyz", ms: 300 }));

    // 6s2. Documented deviation: DOM.focus failure on browser_type(ref, submit:true) must stop before insertText/Enter on Rust (TS swallows focus error).
    {
      const cdpBefore = readCdpEvents().length;
      const focusFail = await callTool("browser_type", { text: "must-not-land", ref: "e5", submit: true });
      const delta = readCdpEvents().slice(cdpBefore);
      assert.ok(delta.some((e) => e.method === "DOM.focus" && e.params?.backendNodeId === 105), `${label}: DOM.focus attempted on e5`);
      if (label === "rust") {
        assert.equal(focusFail.isError, true, "rust: focus failure returns error");
        assert.equal(focusFail.content[0]?.text, "Element e5 could not be focused; take a new snapshot.");
        assert.equal(delta.filter((e) => e.method === "Input.insertText").length, 0, "rust: no insertText after failed DOM.focus");
        assert.equal(delta.filter((e) => e.method === "Input.dispatchKeyEvent").length, 0, "rust: no Enter after failed DOM.focus");
        const snap = await callTool("browser_snapshot", {});
        assert.ok(!snap.content[0]?.text?.includes("must-not-land"), "rust: focused element text untouched");
      } else {
        assert.equal(focusFail.isError, false, "ts: swallows DOM.focus error");
        assert.ok(delta.some((e) => e.method === "Input.insertText" && e.params?.text === "must-not-land"), "ts: still sends insertText");
        assert.ok(delta.some((e) => e.method === "Input.dispatchKeyEvent" && e.params?.key === "Enter"), "ts: still sends Enter");
      }
    }

    rec("6t. open page-b", await callTool("browser_open", { url: "http://example.test/page-b" }));
    rec("6u. stale ref after navigation", await callTool("browser_click", { ref: "e1" }));
    rec("6v. back to page-a", await callTool("browser_back", {}));
    rec("6w. snapshot after back", await callTool("browser_snapshot", {}));
    assert.equal(approvals.length, 0, "no extra approval cards after allow_session");

    // 6x. Going all the way back to initial entry reaches "no earlier page".
    assert.equal((await callTool("browser_back", {})).content[0]?.text, "Went back.");
    assert.equal((await callTool("browser_back", {})).content[0]?.text, "Went back.");
    rec("6x. back at start of history", await callTool("browser_back", {}));

    // 7. User take-back (`ai.release`), give-back (`ai.return`), and user input auto-take-back.
    viewer.msgs.length = 0;
    viewer.send({ type: "ai.release" });
    assert.ok(await viewer.waitFor(() => viewer.msgs.some((m) => m.type === "ai" && m.heldByUser === true && m.active === false)));
    rec("7a. refused while held by user", await callTool("browser_snapshot", {}));

    viewer.msgs.length = 0;
    viewer.send({ type: "ai.return" });
    assert.ok(await viewer.waitFor(() => viewer.msgs.some((m) => m.type === "ai" && m.heldByUser === false)));
    const resumed = await callTool("browser_snapshot", {});
    rec("7b. resumes after ai.return", { isError: resumed.isError, hasHeader: resumed.content[0]?.text?.includes("Page:") === true });

    // User pointer input while AI is active takes control back automatically.
    viewer.msgs.length = 0;
    viewer.send({ type: "pointer", xFrac: 0.5, yFrac: 0.5, button: "left", down: true, clickCount: 1 });
    assert.ok(await viewer.waitFor(() => viewer.msgs.some((m) => m.type === "ai" && m.heldByUser === true && m.active === false)));
    rec("7c. refused after user pointer input", await callTool("browser_snapshot", {}));

    // 8. Documented deviation: turning aiControl off while an approval card is open (browser already running)
    // must refuse on approval without recording a grant or dispatching any CDP action on Rust.
    viewer.msgs.length = 0;
    viewer.send({ type: "ai.return" });
    assert.ok(await viewer.waitFor(() => viewer.msgs.some((m) => m.type === "ai" && m.heldByUser === false)));

    const chat2 = await mintCodexChat("Browser Revoke Mid-Card");
    assert.notEqual(chat2.mcpToken, mcpToken, "chat2 got distinct mcp token");
    const chatWs2 = new WebSocket(`ws://127.0.0.1:${port}/ws/project/app/chat/${chat2.chatId}?providerId=codex&token=${encodeURIComponent(token)}`);
    const approvals2 = [];
    const approvalWaiters2 = [];
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("chat2 ws open timed out")), 10_000);
      chatWs2.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_state") { clearTimeout(timer); resolve(); }
        if (f.type === "approval_request") {
          if (approvalWaiters2.length) approvalWaiters2.shift()(f);
          else approvals2.push(f);
        }
      };
    });
    const nextApproval2 = () =>
      approvals2.length
        ? Promise.resolve(approvals2.shift())
        : new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error("chat2 approval card timed out")), 10_000);
            approvalWaiters2.push((f) => { clearTimeout(timer); resolve(f); });
          });

    try {
      const cdpBefore = readCdpEvents().length;
      const midRevokeCall = callToolWith(chat2.mcpToken, "browser_open", { url: "http://example.test/revoked-mid-card" });
      const midRevokeCard = await nextApproval2();
      assert.equal(midRevokeCard.tool, "ppm:session_collab");
      assert.equal(midRevokeCard.input?.kind, "browser");

      assert.equal((await call("PUT", "/api/web-browser/settings", { enabled: true, aiControl: false }))[0], 200);
      assert.equal((await call("POST", `/api/sessions-collab/approvals/${midRevokeCard.requestId}`, { answer: label === "rust" ? "allow_once" : "allow_session" }))[0], 200);
      const midRevokeRes = await midRevokeCall;
      const delta = readCdpEvents().slice(cdpBefore);

      assert.equal((await call("PUT", "/api/web-browser/settings", { enabled: true, aiControl: true }))[0], 200);
      if (label === "rust") {
        assert.equal(midRevokeRes.isError, true, "rust: mid-card aiControl=false refuses after approval");
        assert.equal(
          midRevokeRes.content[0]?.text,
          "The user does not let AI chats drive PPM's browser (Settings → Web Browser), so nothing was done.",
        );
        assert.equal(
          delta.filter((e) => e.method === "Page.navigate" && e.params?.url === "http://example.test/revoked-mid-card").length,
          0,
          "rust: no navigation sent after mid-card aiControl revoke",
        );
        // Confirm no grant was made: re-enabling aiControl still prompts a fresh approval card.
        const againCall = callToolWith(chat2.mcpToken, "browser_open", { url: "http://example.test/after-re-enable" });
        const againCard = await nextApproval2();
        assert.equal(againCard.input?.url, "http://example.test/after-re-enable");
        assert.equal((await call("POST", `/api/sessions-collab/approvals/${againCard.requestId}`, { answer: "deny" }))[0], 200);
        const againRes = await againCall;
        assert.equal(againRes.isError, true);
        assert.ok(againRes.content[0]?.text?.includes("The user said no"));
      } else {
        assert.equal(midRevokeRes.isError, false, "ts: does not re-check aiControl after approval card");
        assert.ok(
          delta.some((e) => e.method === "Page.navigate" && e.params?.url === "http://example.test/revoked-mid-card"),
          "ts: navigates despite aiControl=false during card wait",
        );
        const afterSnap = await callToolWith(chat2.mcpToken, "browser_snapshot", {});
        assert.equal(afterSnap.isError, false, "ts: still recorded allow_session grant");
      }
    } finally {
      chatWs2.close();
    }
  } finally {
    viewer.ws.close();
    chatWs.close();
    await call("POST", "/api/web-browser/stop", {});
  }
  return kit.log;
});
