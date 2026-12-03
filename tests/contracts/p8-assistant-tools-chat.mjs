// Paired contract for Slice 4 of Assistant MCP (Chat tools, 8 tools) against pinned TS (b22b8718):
//  - chat_list_sessions (refusals, excludes Assistant sessions, pinned/manager order, tag, query, pagination)
//  - chat_search (refusals, title match, content match with <mark> stripped)
//  - chat_read_messages (refusals, newest messages oldest-first, tools array, before pagination)
//  - chat_organize (refusals, clean-turn skip-card, tainted-turn card deny/allow, unchanged fast path,
//    manager rename warning, read refused while waiting on card, recent-unpin tracking)
//  - chat_stop (refusals when idle, card summary + allow stops live turn, stale when turn ends while card waits)
//  - chat_delete (refusals for manager & branched chat, card shows recent-unpin warning, deny/allow, stale on pin change)
//  - chat_changes & chat_changes_answer (refusals, file list & turns, per-file diff + block keys + turn attribution,
//    keep clean vs tainted card, reopen without card, revert by block + undo, revert_turn + undo)
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, utimesSync, writeFileSync } from "node:fs";
import { assertNoCard, runPaired, toolText } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const P = H + "/amcp-chat-proj";
const sha256 = (text) => createHash("sha256").update(text).digest("hex");
const parseFirst = (t) => JSON.parse(t.results[0]);

function seedClaudeTranscript(projectPath, sessionId, messages, mtimeOffsetSec = 0) {
  const base = process.env.CLAUDE_CONFIG_DIR || H + "/.claude";
  const slug = projectPath.replace(/[/\\:.]/g, "-");
  const dir = `${base}/projects/${slug}`;
  mkdirSync(dir, { recursive: true });
  let parentUuid = null;
  const lines = [];
  const uuids = [];
  for (let i = 0; i < messages.length; i++) {
    const m = messages[i];
    const uuid = crypto.randomUUID();
    uuids.push(uuid);
    const ts = new Date(Date.UTC(2026, 11, 1, 8, 0, i + mtimeOffsetSec)).toISOString();
    if (m.role === "user") {
      lines.push(
        JSON.stringify({
          type: "user",
          sessionId,
          uuid,
          parentUuid,
          promptId: `p-${i}`,
          timestamp: ts,
          message: { role: "user", content: m.text },
        }),
      );
    } else {
      const blocks = [];
      if (m.text) blocks.push({ type: "text", text: m.text });
      for (const tc of m.tools ?? []) {
        blocks.push({ type: "tool_use", id: tc.id, name: tc.name, input: tc.input });
      }
      lines.push(
        JSON.stringify({
          type: "assistant",
          sessionId,
          uuid,
          parentUuid,
          timestamp: ts,
          message: {
            role: "assistant",
            model: "fixture",
            type: "message",
            id: `msg-${i}`,
            content: blocks,
            stop_reason: "end_turn",
            usage: { input_tokens: 5, output_tokens: 2 },
          },
        }),
      );
    }
    parentUuid = uuid;
  }
  const file = `${dir}/${sessionId}.jsonl`;
  writeFileSync(file, lines.join("\n") + "\n");
  const t = new Date(Date.UTC(2026, 11, 1, 9, 0, mtimeOffsetSec));
  utimesSync(file, t, t);
  return { uuids, file, mtime: t };
}

function seedBaselineAndHistory(ppmHome, sessionId, filePath, beforeText, afterText, callId) {
  const dir = `${ppmHome}/session-baselines/${sessionId}`;
  const histDir = `${dir}/history`;
  mkdirSync(histDir, { recursive: true });
  const key = sha256(filePath);
  writeFileSync(
    `${dir}/${key}.json`,
    JSON.stringify({
      path: filePath,
      existed: true,
      content: beforeText,
      capturedAt: "2026-12-01T08:00:00.000Z",
    }),
  );
  const hBefore = sha256(beforeText).slice(0, 16);
  const hAfter = sha256(afterText).slice(0, 16);
  const histLines = [
    JSON.stringify({ v: 1, path: filePath }),
    JSON.stringify({ at: 1764576001000, c: callId, p: "b", h: hBefore, f: beforeText }),
    JSON.stringify({ at: 1764576002000, c: callId, p: "a", h: hAfter, f: afterText }),
  ];
  writeFileSync(`${histDir}/${key}.jsonl`, histLines.join("\n") + "\n");
}

await runPaired(
  "Assistant MCP chat tools",
  async (kit) => {
    const { call, rec, turn, tool, refusals, port, token, label } = kit;
    const ppmHome = label === "rust" ? process.env.PPM_RS_HOME : process.env.PPM_HOME;
    const alphaDir = `${P}/${label}-alpha`;
    mkdirSync(alphaDir, { recursive: true });
    assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);

    const [tagSt, tagBody] = await call("POST", "/api/project/alpha/tags", { name: "Urgent", color: "#ef4444" });
    assert.equal(tagSt, 201, JSON.stringify(tagBody));

    const notePath = `${alphaDir}/note.txt`;
    const beforeNote = "alpha\nbeta\ngamma\n";
    const afterNote = "alpha\nBETA\ngamma\n";
    writeFileSync(notePath, afterNote);

    const createChat = async (title, messages, mtimeOffsetSec) => {
      const [st, body] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title });
      assert.equal(st, 201, JSON.stringify(body));
      const sid = body.data.id;
      const { uuids, file, mtime } = seedClaudeTranscript(alphaDir, sid, messages, mtimeOffsetSec);
      const [pst] = await call("PATCH", `/api/project/alpha/chat/sessions/${sid}`, { title });
      assert.equal(pst, 200);
      // TS sdkRenameSession appends a custom-title record to the JSONL, bumping its mtime; restore the deterministic mtime.
      utimesSync(file, mtime, mtime);
      return { sid, uuids };
    };

    const { sid: chatRev } = await createChat(
      "Review Session",
      [
        { role: "user", text: "Update the note for zephyr" },
        {
          role: "assistant",
          text: "Updated note.txt for zephyr",
          tools: [{ id: "call-turn-1", name: "Edit", input: { file_path: notePath } }],
        },
        { role: "user", text: "Check the file" },
        {
          role: "assistant",
          text: "Looks good",
          tools: [
            { id: "call-turn-2a", name: "Read", input: { file_path: notePath } },
            { id: "call-turn-2b", name: "Read", input: { file_path: notePath } },
          ],
        },
      ],
      10,
    );
    seedBaselineAndHistory(ppmHome, chatRev, notePath, beforeNote, afterNote, "call-turn-1");

    const { sid: chatPinned } = await createChat(
      "Pinned Build",
      [
        { role: "user", text: "Build release" },
        { role: "assistant", text: "Build green" },
      ],
      5,
    );
    assert.equal((await call("PUT", `/api/project/alpha/chat/sessions/${chatPinned}/pin`))[0], 200);

    const runWsMessage = (sessionId, payload) =>
      new Promise((resolve, reject) => {
        const ws = new WebSocket(
          `ws://127.0.0.1:${port}/ws/project/alpha/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
        );
        let sent = false;
        const timer = setTimeout(() => {
          ws.close();
          reject(Error(`ws turn timed out for ${sessionId}`));
        }, 30000);
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", clientMessageId: crypto.randomUUID(), ...payload }));
          }
          if (f.type === "done") {
            clearTimeout(timer);
            ws.close();
            resolve(f.resultSubtype ?? "success");
          }
        };
        ws.onerror = () => {
          clearTimeout(timer);
          reject(Error(`ws error for ${sessionId}`));
        };
      });

    const [draftSt, draftBody] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Draft Notes" });
    assert.equal(draftSt, 201, JSON.stringify(draftBody));
    const chatDraft = draftBody.data.id;
    await runWsMessage(chatDraft, { content: "Jot notes", permissionMode: "default" });
    assert.equal((await call("PATCH", `/api/project/alpha/chat/sessions/${chatDraft}`, { title: "Draft Notes" }))[0], 200);

    const { sid: chatMgr } = await createChat(
      "Alpha Lead",
      [
        { role: "user", text: "Lead alpha" },
        { role: "assistant", text: "Ready" },
      ],
      1,
    );
    // Assign chatMgr as alpha's manager via manager_assign (so both TS and Rust tables match)
    const assignMgr = await turn(tool("manager_assign", { project: "alpha", sessionId: chatMgr }), () => true);
    assert.equal(parseFirst(assignMgr).outcome, "assigned");

    const { sid: chatParent, uuids: parentUuids } = await createChat(
      "Branched Root",
      [
        { role: "user", text: "First question" },
        { role: "assistant", text: "First answer" },
      ],
      2,
    );
    await new Promise((r) => setTimeout(r, 50));
    const [forkSt, forkBody] = await call("POST", `/api/project/alpha/chat/sessions/${chatParent}/fork?providerId=claude`, {
      messageId: parentUuids[0],
    });
    assert.equal(forkSt, 201, JSON.stringify(forkBody));
    const chatChild = forkBody.data.id;

    // Seed an Assistant session id to verify refusals against Assistant chats
    const assistantChat = await kit.chat();

    // Helper: open a project chat waiting on a Bash approval card (keeps turn running cleanly)
    const openWaitingChat = async (sessionId, content) => {
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/alpha/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      let doneResolve;
      const donePromise = new Promise((r) => {
        doneResolve = r;
      });
      let cardSeen = false;
      const card = await new Promise((resolve, reject) => {
        let sent = false;
        const timer = setTimeout(() => {
          ws.close();
          reject(Error(`waiting card timed out for ${sessionId}`));
        }, 25000);
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", content, permissionMode: "default", clientMessageId: crypto.randomUUID() }));
          }
          if (f.type === "approval_request") {
            cardSeen = true;
            clearTimeout(timer);
            resolve(f);
          }
          if (cardSeen && (f.type === "done" || (f.type === "phase_changed" && f.phase === "idle"))) doneResolve(f);
        };
        ws.onerror = () => {
          clearTimeout(timer);
          reject(Error(`ws error for ${sessionId}`));
        };
      });
      return {
        card,
        waitEnd: () =>
          Promise.race([
            donePromise,
            new Promise((_, rej) => setTimeout(() => rej(Error(`end timed out for ${sessionId}`)), 20000)),
          ]),
        answerDirectly: (approved) =>
          ws.send(JSON.stringify({ type: "approval_response", requestId: card.requestId, approved })),
        close: () => ws.close(),
      };
    };

    // ---- 1. chat_list_sessions ----
    await refusals("chat_list_sessions refusals", "chat_list_sessions", [
      ["missing project", {}],
      ["assistant project", { project: "__assistant__" }],
      ["unknown project", { project: "nope" }],
      ["bad limit", { project: "alpha", limit: 0 }],
      ["bad offset", { project: "alpha", offset: -1 }],
      ["non-string query", { project: "alpha", query: 123 }],
    ]);

    const listAll = await turn(tool("chat_list_sessions", { project: "alpha", limit: 30 }));
    assertNoCard(listAll, "chat_list_sessions");
    const listAllData = parseFirst(listAll);
    assert.ok(!listAllData.sessions.some((s) => s.sessionId === assistantChat), "assistant excluded");
    // Order: manager (Alpha Lead) first, then pinned (Pinned Build), then remaining by activity desc
    rec("chat_list_sessions order & fields", {
      project: listAllData.project,
      titles: listAllData.sessions.map((s) => ({ title: s.title, pinned: s.pinned ?? false, providerId: s.providerId })),
      hasNext: "nextOffset" in listAllData,
    });

    const listQuery = await turn(tool("chat_list_sessions", { project: "alpha", query: "pinned" }));
    assertNoCard(listQuery, "chat_list_sessions query");
    const listQueryData = parseFirst(listQuery);
    rec("chat_list_sessions query", {
      count: listQueryData.sessions.length,
      titles: listQueryData.sessions.map((s) => s.title),
    });

    const listPage1 = await turn(tool("chat_list_sessions", { project: "alpha", limit: 2, offset: 0 }));
    const listPage1Data = parseFirst(listPage1);
    const listPage2 = await turn(tool("chat_list_sessions", { project: "alpha", limit: 2, offset: 2 }));
    const listPage2Data = parseFirst(listPage2);
    rec("chat_list_sessions pagination", {
      page1Next: listPage1Data.nextOffset,
      page2Count: listPage2Data.sessions.length,
      page2HasNext: "nextOffset" in listPage2Data,
    });

    // ---- 2. chat_search ----
    await refusals("chat_search refusals", "chat_search", [
      ["unknown project", { project: "nope", query: "hi" }],
      ["empty query", { project: "alpha", query: "   " }],
      ["bad limit", { project: "alpha", query: "hi", limit: 99 }],
    ]);

    const searchTitle = await turn(tool("chat_search", { project: "alpha", query: "Pinned" }));
    assertNoCard(searchTitle, "chat_search title");
    const searchTitleData = parseFirst(searchTitle);
    rec("chat_search title match", {
      project: searchTitleData.project,
      hits: searchTitleData.results.map((r) => ({ title: r.title, matchedIn: r.matchedIn, snippet: r.snippet })),
    });

    // Trigger content index backfill and wait briefly for FTS content hit on "zephyr"
    let contentData = null;
    for (let i = 0; i < 15; i++) {
      const r = await turn(tool("chat_search", { project: "alpha", query: "zephyr" }));
      assertNoCard(r, "chat_search content");
      const parsed = parseFirst(r);
      if (parsed.results.some((h) => h.matchedIn === "content")) {
        contentData = parsed;
        break;
      }
      await new Promise((res) => setTimeout(res, 250));
    }
    assert.ok(contentData, "expected FTS content match for zephyr");
    assert.ok(!contentData.results[0].snippet.includes("<mark>"), "mark tags must be stripped");
    rec("chat_search content match", {
      count: contentData.results.length,
      matchedIn: contentData.results[0].matchedIn,
      title: contentData.results[0].title,
      hasZephyr: contentData.results[0].snippet.toLowerCase().includes("zephyr"),
      hasMark: contentData.results[0].snippet.includes("<mark>"),
    });

    // ---- 3. chat_read_messages ----
    await refusals("chat_read_messages refusals", "chat_read_messages", [
      ["unknown project", { project: "nope", sessionId: chatRev }],
      ["bad sessionId", { project: "alpha", sessionId: "bad" }],
      ["assistant session", { project: "alpha", sessionId: assistantChat }],
      ["bad providerId", { project: "alpha", sessionId: chatRev, providerId: "mock" }],
      ["bad limit", { project: "alpha", sessionId: chatRev, limit: 0 }],
      ["bad before", { project: "alpha", sessionId: chatRev, before: -1 }],
    ]);

    const readLatest = await turn(tool("chat_read_messages", { project: "alpha", sessionId: chatRev, limit: 2 }));
    assertNoCard(readLatest, "chat_read_messages latest");
    const readLatestData = parseFirst(readLatest);
    rec("chat_read_messages latest page", {
      project: readLatestData.project,
      providerId: readLatestData.providerId,
      start: readLatestData.start,
      total: readLatestData.total,
      olderMessages: readLatestData.olderMessages,
      messages: readLatestData.messages,
    });

    const readOlder = await turn(tool("chat_read_messages", { project: "alpha", sessionId: chatRev, limit: 2, before: readLatestData.start }));
    assertNoCard(readOlder, "chat_read_messages older");
    const readOlderData = parseFirst(readOlder);
    rec("chat_read_messages older page", {
      start: readOlderData.start,
      total: readOlderData.total,
      hasOlder: "olderMessages" in readOlderData,
      messages: readOlderData.messages,
    });

    // ---- 4. chat_organize ----
    await refusals("chat_organize refusals", "chat_organize", [
      ["unknown project", { project: "nope", changes: [{ sessionId: chatDraft, pinned: true }] }],
      ["empty changes", { project: "alpha", changes: [] }],
      ["unknown field", { project: "alpha", changes: [{ sessionId: chatDraft, pinned: true, extra: 1 }] }],
      ["duplicate sessionId", { project: "alpha", changes: [{ sessionId: chatDraft, pinned: true }, { sessionId: chatDraft, read: true }] }],
      ["multiline title", { project: "alpha", changes: [{ sessionId: chatDraft, title: "a\nb" }] }],
      ["empty tag", { project: "alpha", changes: [{ sessionId: chatDraft, tag: "" }] }],
      ["no fields", { project: "alpha", changes: [{ sessionId: chatDraft }] }],
      ["unknown tag", { project: "alpha", changes: [{ sessionId: chatDraft, tag: "NoSuchTag" }] }],
      ["assistant session", { project: "alpha", changes: [{ sessionId: assistantChat, pinned: true }] }],
    ]);

    // Clean user turn: runs at once with NO card
    const orgClean = await turn(
      tool("chat_organize", {
        project: "alpha",
        changes: [{ sessionId: chatDraft, title: "Renamed Draft", pinned: true, tag: "urgent", read: false }],
      }),
    );
    assertNoCard(orgClean, "chat_organize clean turn");
    rec("chat_organize clean turn", parseFirst(orgClean));

    // Unchanged fast path
    const orgSame = await turn(
      tool("chat_organize", {
        project: "alpha",
        changes: [{ sessionId: chatDraft, title: "Renamed Draft", pinned: true, tag: "Urgent" }],
      }),
    );
    assertNoCard(orgSame, "chat_organize unchanged");
    rec("chat_organize unchanged", parseFirst(orgSame));

    // Tainted turn (chat_list_sessions first, then chat_organize): MUST show card
    const orgTaintedDeny = await turn(
      "seq " +
        JSON.stringify([
          ["chat_list_sessions", { project: "alpha", limit: 1 }],
          ["chat_organize", { project: "alpha", changes: [{ sessionId: chatDraft, pinned: false, tag: null }, { sessionId: chatMgr, title: "Alpha Lead II" }] }],
        ]),
      () => false,
    );
    assert.equal(orgTaintedDeny.cards.length, 1);
    rec("chat_organize tainted deny", {
      card: orgTaintedDeny.cards[0],
      result: JSON.parse(orgTaintedDeny.results[1]),
    });

    const orgTaintedAllow = await turn(
      "seq " +
        JSON.stringify([
          ["chat_list_sessions", { project: "alpha", limit: 1 }],
          ["chat_organize", { project: "alpha", changes: [{ sessionId: chatDraft, pinned: false, tag: null, read: true }, { sessionId: chatMgr, title: "Alpha Lead II" }] }],
        ]),
      () => true,
    );
    assert.equal(orgTaintedAllow.cards.length, 1);
    rec("chat_organize tainted allow", {
      card: orgTaintedAllow.cards[0],
      result: JSON.parse(orgTaintedAllow.results[1]),
    });

    // ---- 5. chat_stop + chat_organize read refused while card waits ----
    await refusals("chat_stop refusals", "chat_stop", [
      ["unknown project", { project: "nope", sessionId: chatDraft }],
      ["idle chat", { project: "alpha", sessionId: chatDraft }],
    ]);

    const liveWait = await openWaitingChat(chatDraft, "RUN: touch chat-stop-probe");
    try {
      // read: true refused while waiting on a card
      const readWhileWaiting = await turn(
        tool("chat_organize", { project: "alpha", changes: [{ sessionId: chatDraft, read: true }] }),
      );
      assertNoCard(readWhileWaiting, "chat_organize read while waiting");
      rec("chat_organize read while card waits", readWhileWaiting.results[0]);

      // chat_stop deny leaves chat running
      const stopDeny = await turn(tool("chat_stop", { project: "alpha", sessionId: chatDraft }), () => false);
      assert.equal(stopDeny.cards.length, 1);
      rec("chat_stop deny", { card: stopDeny.cards[0], result: parseFirst(stopDeny) });

      // chat_stop allow stops the turn
      const stopAllow = await turn(tool("chat_stop", { project: "alpha", sessionId: chatDraft }), () => true);
      assert.equal(stopAllow.cards.length, 1);
      await liveWait.waitEnd();
      rec("chat_stop allow", { card: stopAllow.cards[0], result: parseFirst(stopAllow) });
    } finally {
      liveWait.close();
    }

    // chat_stop stale: turn finishes while approval card waits
    const liveStale = await openWaitingChat(chatDraft, "RUN: touch chat-stop-stale");
    try {
      const stopStale = await turn(
        tool("chat_stop", { project: "alpha", sessionId: chatDraft }),
        async () => {
          liveStale.answerDirectly(false);
          await liveStale.waitEnd();
          await new Promise((r) => setTimeout(r, 50));
          return true;
        },
      );
      assert.equal(stopStale.cards.length, 1);
      rec("chat_stop stale", { result: stopStale.results[0] });
    } finally {
      liveStale.close();
    }

    // ---- 6. chat_delete ----
    await refusals("chat_delete refusals", "chat_delete", [
      ["unknown project", { project: "nope", sessionId: chatDraft }],
      ["manager chat", { project: "alpha", sessionId: chatMgr }],
      ["branched chat", { project: "alpha", sessionId: chatParent }],
    ]);

    // chatDraft was unpinned by the Assistant earlier -> card shows "Until ISO (unpinned by the Assistant)"
    const delDeny = await turn(tool("chat_delete", { project: "alpha", sessionId: chatDraft }), () => false);
    assert.equal(delDeny.cards.length, 1);
    rec("chat_delete deny with recent-unpin warning", { card: delDeny.cards[0], result: parseFirst(delDeny) });

    // Stale: pin chatChild while card waits -> refused after allow
    const delStale = await turn(
      tool("chat_delete", { project: "alpha", sessionId: chatChild }),
      async () => {
        assert.equal((await call("PUT", `/api/project/alpha/chat/sessions/${chatChild}/pin`))[0], 200);
        return true;
      },
    );
    assert.equal(delStale.cards.length, 1);
    rec("chat_delete stale on pin change", { result: delStale.results[0] });

    // Allow delete chatDraft
    const delAllow = await turn(tool("chat_delete", { project: "alpha", sessionId: chatDraft }), () => true);
    assert.equal(delAllow.cards.length, 1);
    rec("chat_delete allow", { card: delAllow.cards[0], result: parseFirst(delAllow) });

    // ---- 7. chat_changes & chat_changes_answer ----
    await refusals("chat_changes refusals", "chat_changes", [
      ["unknown project", { project: "nope", sessionId: chatRev }],
      ["unlisted path", { project: "alpha", sessionId: chatRev, path: "does-not-exist.txt" }],
    ]);

    const chList = await turn(tool("chat_changes", { project: "alpha", sessionId: chatRev }));
    assertNoCard(chList, "chat_changes list");
    const chListData = parseFirst(chList);
    rec("chat_changes list", chListData);

    const chDiff = await turn(tool("chat_changes", { project: "alpha", sessionId: chatRev, path: "note.txt" }));
    assertNoCard(chDiff, "chat_changes diff");
    const chDiffData = parseFirst(chDiff);
    assert.equal(chDiffData.blocks.length, 1);
    const blockKey = chDiffData.blocks[0].key;
    rec("chat_changes file diff", chDiffData);

    await refusals("chat_changes_answer refusals", "chat_changes_answer", [
      ["bad action", { project: "alpha", sessionId: chatRev, action: "nope" }],
      ["revert missing files", { project: "alpha", sessionId: chatRev, action: "revert" }],
      ["unknown undoId", { project: "alpha", sessionId: chatRev, action: "undo", undoId: "00000000-0000-4000-8000-000000000000" }],
      ["unknown turn", { project: "alpha", sessionId: chatRev, action: "revert_turn", turn: 99 }],
      ["bad block key", { project: "alpha", sessionId: chatRev, action: "keep", files: [{ path: "note.txt", blocks: ["0.nope"] }] }],
    ]);

    // keep on a CLEAN user turn skips card
    const keepClean = await turn(tool("chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "keep" }));
    assertNoCard(keepClean, "chat_changes_answer keep clean");
    rec("chat_changes_answer keep clean", parseFirst(keepClean));

    // reopen needs no card
    const reopen = await turn(tool("chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "reopen" }));
    assertNoCard(reopen, "chat_changes_answer reopen");
    rec("chat_changes_answer reopen", parseFirst(reopen));

    // keep on a TAINTED turn shows card; allow -> undo (review marks only, no warning)
    const keepTainted = await turn(
      "seq " +
        JSON.stringify([
          ["chat_changes", { project: "alpha", sessionId: chatRev }],
          ["chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "keep" }],
        ]),
      () => true,
    );
    assert.equal(keepTainted.cards.length, 1);
    const keepTaintedData = JSON.parse(keepTainted.results[1]);
    rec("chat_changes_answer keep tainted", { card: keepTainted.cards[0], result: keepTaintedData });

    const undoKeep = await turn(
      tool("chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "undo", undoId: keepTaintedData.undoId }),
      () => true,
    );
    assert.equal(undoKeep.cards.length, 1);
    rec("chat_changes_answer undo keep", { card: undoKeep.cards[0], result: parseFirst(undoKeep) });

    // revert by block key -> restores beforeNote -> undo restores afterNote
    const revBlock = await turn(
      tool("chat_changes_answer", {
        project: "alpha",
        sessionId: chatRev,
        action: "revert",
        files: [{ path: "note.txt", blocks: [blockKey] }],
      }),
      () => true,
    );
    assert.equal(revBlock.cards.length, 1);
    const revBlockData = parseFirst(revBlock);
    assert.equal(readFileSync(notePath, "utf8"), beforeNote);
    rec("chat_changes_answer revert block", { card: revBlock.cards[0], result: revBlockData });

    const undoRev = await turn(
      tool("chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "undo", undoId: revBlockData.undoId }),
      () => true,
    );
    assert.equal(undoRev.cards.length, 1);
    assert.equal(readFileSync(notePath, "utf8"), afterNote);
    rec("chat_changes_answer undo revert", { card: undoRev.cards[0], result: parseFirst(undoRev) });

    // revert_turn -> restores beforeNote -> undo restores afterNote
    const revTurn = await turn(
      tool("chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "revert_turn", turn: 1 }),
      () => true,
    );
    assert.equal(revTurn.cards.length, 1);
    const revTurnData = parseFirst(revTurn);
    assert.equal(readFileSync(notePath, "utf8"), beforeNote);
    rec("chat_changes_answer revert_turn", { card: revTurn.cards[0], result: revTurnData });

    const undoTurn = await turn(
      tool("chat_changes_answer", { project: "alpha", sessionId: chatRev, action: "undo", undoId: revTurnData.undoId }),
      () => true,
    );
    assert.equal(undoTurn.cards.length, 1);
    assert.equal(readFileSync(notePath, "utf8"), afterNote);
    rec("chat_changes_answer undo revert_turn", { card: undoTurn.cards[0], result: parseFirst(undoTurn) });

    return kit.log;
  },
  {
    scrub: (s, label) =>
      s
        .replaceAll(`${P}/${label}-alpha`, "<ALPHA>")
        .replace(/"version":"[0-9]+:[0-9]+(\.[0-9]+)?"/g, '"version":"<VER>"')
        .replace(/Session [0-9a-f]{8}/g, "Session <SID8>"),
  },
);
