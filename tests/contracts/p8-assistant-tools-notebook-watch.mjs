// Paired contract for Slice 1 of Assistant MCP & notebook against pinned TS (b22b8718):
//  - Scoped /api/assistant-mcp auth refusals (missing, wrong, oversized, and ordinary PPM API token rejected with 401).
//  - Notebook tools (notebook_add, notebook_edit, notebook_delete):
//      * Clean user-started turn writes unverified=false; edits keep unverified=false.
//      * User-written lines (source="user") are locked against Assistant edit and delete (NOTE_LOCKED).
//      * Outside-text provenance taint: calling a non-allowlisted tool (schedules_list) in a user turn marks the turn
//        untrusted so subsequent notebook_add / notebook_edit stores unverified=true with the exact TS note.
//      * Sticky unverified: editing an unverified line in a brand-new clean turn never clears unverified; only the user
//        verifies via PATCH /api/assistant/notes/:id { verified: true }.
//      * Validation & 3000-char Assistant cap (1000-char user reserve): Assistant is refused at 3000 chars while user
//        can still add via HTTP up to 4000 chars.
//  - Watch tools (chat_watch, chat_list_watches, chat_unwatch):
//      * Proves project + Claude session transcript ownership, creates active watch, deduplicates second watch,
//        lists watches, cancels via chat_unwatch, and refuses invalid project/session/provider/notifyOn/watchId/self.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { assertNoCard, runPaired, toolText } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const P = H + "/amcp-proj";

function seedClaudeTranscript(projectPath, sessionId) {
  const base = process.env.CLAUDE_CONFIG_DIR || H + "/.claude";
  const slug = projectPath.replace(/[/\\:.]/g, "-");
  const dir = `${base}/projects/${slug}`;
  mkdirSync(dir, { recursive: true });
  const uId = crypto.randomUUID();
  const aId = crypto.randomUUID();
  const lines = [
    JSON.stringify({
      type: "user",
      sessionId,
      uuid: uId,
      parentUuid: null,
      timestamp: "2026-12-01T08:00:00.000Z",
      message: { role: "user", content: "hello project" },
    }),
    JSON.stringify({
      type: "assistant",
      sessionId,
      uuid: aId,
      parentUuid: uId,
      timestamp: "2026-12-01T08:00:01.000Z",
      message: {
        role: "assistant",
        model: "fixture",
        type: "message",
        id: "msg-1",
        content: [{ type: "text", text: "hi" }],
        stop_reason: "end_turn",
        usage: { input_tokens: 5, output_tokens: 2 },
      },
    }),
  ];
  writeFileSync(`${dir}/${sessionId}.jsonl`, lines.join("\n") + "\n");
}

await runPaired(
  "Assistant MCP notebook, provenance, tokens & watch tools",
  async (kit) => {
    const { call, rec, turn, tool, refusals, port, token } = kit;
    const base = "http://127.0.0.1:" + port;
    const appDir = `${P}/${kit.label}-app`;
    const otherDir = `${P}/${kit.label}-other`;
    mkdirSync(appDir, { recursive: true });
    mkdirSync(otherDir, { recursive: true });

    // 1. Scoped /api/assistant-mcp auth refusals (no token, wrong token, >200-char token, ordinary PPM auth token).
    const mcpPost = async (authHeader) => {
      const headers = { "Content-Type": "application/json" };
      if (authHeader !== undefined) headers.Authorization = authHeader;
      const r = await fetch(base + "/api/assistant-mcp", {
        method: "POST",
        headers,
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }),
      });
      return [r.status, await r.json()];
    };
    rec("mcp auth: missing header", await mcpPost(undefined));
    rec("mcp auth: garbage token", await mcpPost("Bearer not-a-real-token"));
    rec("mcp auth: oversized token", await mcpPost("Bearer " + "a".repeat(205)));
    rec("mcp auth: ordinary PPM API token rejected", await mcpPost("Bearer " + token));

    // Register two projects for watch scope tests.
    assert.equal((await call("POST", "/api/projects", { path: appDir, name: "app" }))[0], 201);
    assert.equal((await call("POST", "/api/projects", { path: otherDir, name: "other" }))[0], 201);

    const listNotes = async () => {
      const [status, body] = await call("GET", "/api/assistant/notes");
      assert.equal(status, 200);
      return {
        used: body.data.used,
        cap: body.data.cap,
        noteMax: body.data.noteMax,
        notes: body.data.notes.map((n) => ({
          id: n.id,
          text: n.text,
          source: n.source,
          unverified: n.unverified,
        })),
      };
    };

    // 2. User writes note #1 via HTTP -> locked against Assistant edit/delete.
    const [userStatus, userAdded] = await call("POST", "/api/assistant/notes", {
      text: "User standing rule: never force-push",
    });
    assert.equal(userStatus, 200);
    const userNoteId = userAdded.data.note.id;
    rec("notes: after user add", await listNotes());

    // 3. Clean user-started turn: add + edit own note -> unverified=false; edit/delete user note -> NOTE_LOCKED.
    const cleanAdd = await turn(tool("notebook_add", { text: "  Prefer   bun\nover npm  " }));
    assertNoCard(cleanAdd, "notebook_add clean");
    const addedObj = JSON.parse(cleanAdd.results[0]);
    const asstId = addedObj.id;
    rec("notebook: clean add", cleanAdd);

    const cleanOps = await turn(
      "seq " +
        JSON.stringify([
          ["notebook_edit", { id: asstId, text: "Prefer bun for scripts" }],
          ["notebook_edit", { id: userNoteId, text: "Overwritten by assistant" }],
          ["notebook_delete", { id: userNoteId }],
        ]),
    );
    assertNoCard(cleanOps, "notebook clean edit & locked user ops");
    rec("notebook: edit own + locked user line refusals", cleanOps);
    rec("notes: after clean ops", await listNotes());

    // 4. Outside-text provenance taint: calling `schedules_list` (not in allowlist) taints the turn,
    //    so subsequent `notebook_add` and `notebook_edit` stamp unverified=true with the exact note!
    const tainted = await turn(
      "seq " +
        JSON.stringify([
          ["schedules_list", {}],
          ["notebook_add", { text: "Fact noticed after reading schedules" }],
          ["notebook_edit", { id: asstId, text: "Updated after reading schedules" }],
        ]),
    );
    assertNoCard(tainted, "notebook tainted turn");
    const taintedObj = JSON.parse(tainted.results[1]);
    const taintedId = taintedObj.id;
    rec("notebook: tainted add & edit after outside-text tool", {
      addResult: tainted.results[1],
      editResult: tainted.results[2],
    });
    rec("notes: after tainted turn", await listNotes());

    // 5. Sticky unverified: editing an unverified line in a brand-new CLEAN turn must NOT clear unverified!
    const stickyEdit = await turn(
      tool("notebook_edit", { id: taintedId, text: "Polished in clean turn" }),
    );
    assertNoCard(stickyEdit, "notebook sticky unverified");
    rec("notebook: sticky unverified in clean turn", stickyEdit);

    // User verifies via HTTP -> clears unverified!
    assert.equal(
      (await call("PATCH", `/api/assistant/notes/${taintedId}`, { verified: true }))[0],
      200,
    );
    rec("notes: after user verify", await listNotes());

    // 6. Assistant deletes its own lines; validation refusals.
    const delOwn = await turn(
      "seq " +
        JSON.stringify([
          ["notebook_delete", { id: asstId }],
          ["notebook_delete", { id: taintedId }],
        ]),
    );
    assertNoCard(delOwn, "notebook delete own");
    rec("notebook: delete own lines", delOwn);

    await refusals("notebook_add: validation refusals", "notebook_add", [
      ["missing text", {}],
      ["non-string text", { text: 42 }],
      ["blank text", { text: "   \n\t  " }],
      ["over 300 chars", { text: "x".repeat(301) }],
    ]);
    await refusals("notebook_edit: validation refusals", "notebook_edit", [
      ["missing id", { text: "hi" }],
      ["zero id", { id: 0, text: "hi" }],
      ["float id", { id: 1.5, text: "hi" }],
      ["string id", { id: "1", text: "hi" }],
      ["missing text", { id: userNoteId }],
      ["nonexistent id", { id: 99999, text: "hi" }],
    ]);
    await refusals("notebook_delete: validation refusals", "notebook_delete", [
      ["missing id", {}],
      ["negative id", { id: -1 }],
      ["nonexistent id", { id: 99999 }],
    ]);

    // 7. User-reserve cap: fill 2990 chars with user lines (leaving 10 chars of Assistant's 3000 cap,
    //    plus 1000-char user reserve). Assistant cannot cross 3000; user CAN still write past 3000!
    // Clear existing user line first so counts are exact.
    assert.equal((await call("DELETE", `/api/assistant/notes/${userNoteId}`))[0], 200);
    const fillerIds = [];
    for (let i = 0; i < 10; i++) {
      const [st, body] = await call("POST", "/api/assistant/notes", {
        text: `${i}` + "z".repeat(298),
      });
      assert.equal(st, 200);
      fillerIds.push(body.data.note.id);
    }
    // Used = 10 * 299 = 2990 chars. Assistant adding 11 chars exceeds 3000!
    const reserveRefused = await turn(tool("notebook_add", { text: "01234567890" }));
    assertNoCard(reserveRefused, "notebook user reserve cap");
    rec("notebook: assistant stopped by 1000-char user reserve", reserveRefused);
    // User can still write past 3000 (into the reserved 1000 chars)!
    const [userPast3000, userPastBody] = await call("POST", "/api/assistant/notes", {
      text: "User still has reserved room",
    });
    assert.equal(userPast3000, 200);
    rec("notes: user writes into reserved room past 3000", {
      status: userPast3000,
      used: (await listNotes()).used,
    });
    // Clean up filler notes.
    for (const id of [...fillerIds, userPastBody.data.note.id]) {
      await call("DELETE", `/api/assistant/notes/${id}`);
    }

    // 8. Watch tools (`chat_watch`, `chat_list_watches`, `chat_unwatch`).
    // Create a real Claude session in `app` and another in `other` with seeded transcripts.
    const [s1Status, s1Body] = await call("POST", "/api/project/app/chat/sessions", {
      providerId: "claude",
      title: "App worker",
    });
    assert.equal(s1Status, 201);
    const appSessId = s1Body.data.id;
    seedClaudeTranscript(appDir, appSessId);
    assert.equal(
      (await call("PATCH", `/api/project/app/chat/sessions/${appSessId}`, { title: "App worker" }))[0],
      200,
    );

    const [s2Status, s2Body] = await call("POST", "/api/project/other/chat/sessions", {
      providerId: "claude",
      title: "Other worker",
    });
    assert.equal(s2Status, 201);
    const otherSessId = s2Body.data.id;
    seedClaudeTranscript(otherDir, otherSessId);

    const [asstOtherStatus, asstOtherBody] = await call(
      "POST",
      "/api/project/__assistant__/chat/sessions",
      { assistant: true, providerId: "claude", title: "Other Assistant" },
    );
    assert.equal(asstOtherStatus, 201);
    const otherAsstId = asstOtherBody.data.id;

    // Run watch lifecycle in one Assistant chat: list empty -> watch -> duplicate watch -> list -> unwatch -> unwatch again!
    const watchSeq = await turn(
      "seq " +
        JSON.stringify([
          ["chat_list_watches", {}],
          ["chat_watch", { project: "app", sessionId: appSessId, notifyOn: ["done"] }],
          ["chat_watch", { project: "app", sessionId: appSessId }],
          ["chat_list_watches", {}],
        ]),
    );
    assertNoCard(watchSeq, "watch lifecycle");
    const createdWatch = JSON.parse(watchSeq.results[1]);
    assert.equal(createdWatch.watching, true);
    const watchId = createdWatch.watchId || createdWatch.id;
    assert.ok(watchId, "watchId returned: " + watchSeq.results[1]);
    rec("watch: empty -> create -> duplicate -> list", watchSeq);

    // Reuse the SAME Assistant chat to unwatch (watches are scoped to the Assistant chat that created them).
    const unwatchSameChat = async (idToStop) => {
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/__assistant__/chat/${watchSeq.chat}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      const out = { cards: [], resolved: [], results: [], done: null };
      let sent = false;
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(Error("unwatch timed out")), 30000);
          ws.onmessage = (e) => {
            const f = JSON.parse(e.data);
            if (f.type === "session_state" && !sent) {
              sent = true;
              ws.send(
                JSON.stringify({
                  type: "message",
                  content:
                    "ASSISTANT: seq " +
                    JSON.stringify([
                      ["chat_unwatch", { watchId: idToStop }],
                      ["chat_unwatch", { watchId: idToStop }],
                      ["chat_list_watches", {}],
                    ]),
                  permissionMode: "bypassPermissions",
                  clientMessageId: crypto.randomUUID(),
                }),
              );
            }
            if (f.type === "tool_result") {
              let v = f.output;
              if (typeof v === "string" && v.startsWith('[{"type":"text"')) {
                try {
                  v = JSON.parse(v);
                } catch {}
              }
              const txt = Array.isArray(v)
                ? v.map((b) => b?.text ?? "").join("")
                : typeof v === "string"
                  ? v
                  : JSON.stringify(v);
              out.results.push(txt.split("\n\nThis tool's input schema was not in your prompt")[0]);
            }
            if (f.type === "done") {
              out.done = f.resultSubtype ?? null;
              clearTimeout(timer);
              resolve();
            }
          };
        });
      } finally {
        ws.close();
      }
      return out;
    };
    const unwatched = await unwatchSameChat(watchId);
    rec("watch: unwatch -> repeat unwatch -> list", unwatched);

    // Watch refusals (invalid project, __assistant__, invalid sessionId, Assistant chat target,
    // cross-project session, invalid providerId, invalid notifyOn, invalid/foreign watchId).
    await refusals("chat_watch: refusals", "chat_watch", [
      ["missing project", { sessionId: appSessId }],
      ["unknown project", { project: "nope", sessionId: appSessId }],
      ["assistant project", { project: "__assistant__", sessionId: appSessId }],
      ["bad sessionId", { project: "app", sessionId: "bad" }],
      ["assistant session target", { project: "app", sessionId: otherAsstId }],
      ["cross-project session", { project: "app", sessionId: otherSessId }],
      ["bad providerId", { project: "app", sessionId: appSessId, providerId: "cursor" }],
      ["bad notifyOn", { project: "app", sessionId: appSessId, notifyOn: ["bogus"] }],
      ["empty notifyOn", { project: "app", sessionId: appSessId, notifyOn: [] }],
    ]);
    await refusals("chat_unwatch: refusals", "chat_unwatch", [
      ["missing watchId", {}],
      ["empty watchId", { watchId: "" }],
      ["non-ASCII id within 100 characters", { watchId: "ă".repeat(60) }],
      ["unknown watchId", { watchId: "00000000-0000-4000-8000-000000000000" }],
      ["foreign watchId from another assistant chat", { watchId }],
    ]);

    // 9. Turn provenance parity (collab::status/send noteAiTextRead, decoded replyTo.quote, and
    //    scripted ctx.ai.chat traceOrigin="scheduler"): verify BOTH notebook `unverified` AND the
    //    exact forwarded `<ppm-assistant-provenance-v1>` block received by a manager chat.
    assert.equal(
      (
        await call("PUT", "/api/settings/ai", {
          ppm_tools: { session_status: true, send_to_session: true, create_session: true },
        })
      )[0],
      200,
    );
    const waitDir = `${P}/${kit.label}-waitproj`;
    mkdirSync(waitDir, { recursive: true });
    assert.equal((await call("POST", "/api/projects", { path: waitDir, name: "waitproj" }))[0], 201);

    const [mAppSt, mAppBody] = await call("POST", "/api/assistant/managers/app/create", { title: "QL app" });
    assert.equal(mAppSt, 201);
    const mgrAppId = mAppBody.data.sessionId;
    const [mOtherSt, mOtherBody] = await call("POST", "/api/assistant/managers/other/create", { title: "QL other" });
    assert.equal(mOtherSt, 201);
    const mgrOtherId = mOtherBody.data.sessionId;
    const [mWaitSt, mWaitBody] = await call("POST", "/api/assistant/managers/waitproj/create", { title: "QL waitproj" });
    assert.equal(mWaitSt, 201);
    const mgrWaitId = mWaitBody.data.sessionId;

    const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
    const until = async (what, fn, ms = 30000) => {
      for (const end = Date.now() + ms; Date.now() < end; await sleep(120)) {
        const v = await fn();
        if (v) return v;
      }
      throw Error(`${kit.label} timed out waiting for: ${what}`);
    };
    const transcriptFile = (projectPath, sessionId) => {
      const baseDir = process.env.CLAUDE_CONFIG_DIR || H + "/.claude";
      const slug = projectPath.replace(/[/\\:.]/g, "-");
      return `${baseDir}/projects/${slug}/${sessionId}.jsonl`;
    };
    const readForwardedProvenance = async (projectName, projectPath, mgrId, marker) => {
      const file = transcriptFile(projectPath, mgrId);
      const rawContent = await until(`manager ${mgrId} transcript marker ${marker}`, () => {
        if (!existsSync(file)) return null;
        const lines = readFileSync(file, "utf8").split("\n").filter(Boolean);
        for (const line of lines) {
          let row;
          try {
            row = JSON.parse(line);
          } catch {
            continue;
          }
          if (row.type !== "user") continue;
          const content =
            typeof row.message?.content === "string"
              ? row.message.content
              : Array.isArray(row.message?.content)
                ? row.message.content.map((b) => b?.text ?? "").join("\n")
                : "";
          if (content.includes(marker)) return content;
        }
        return null;
      });
      await until(`manager ${mgrId} idle after ${marker}`, async () => {
        const [st, body] = await call("GET", `/api/project/${projectName}/chat/sessions/running`);
        if (st !== 200) return false;
        const list = body?.data?.sessions ?? body?.data ?? [];
        return !list.some((s) => (s.sessionId ?? s.id) === mgrId);
      });
      const pStart = rawContent.indexOf("<ppm-assistant-provenance-v1>");
      const pEnd = rawContent.indexOf("</ppm-assistant-provenance-v1>");
      const fStart = rawContent.indexOf("<ppm-from-session-v1>");
      assert.ok(pStart > 0 && pEnd > pStart && fStart > pEnd, `missing/misordered provenance for ${marker}: ${rawContent}`);
      const block = rawContent.slice(pStart, pEnd + "</ppm-assistant-provenance-v1>".length);
      const blockLines = block.split("\n");
      const provJson = JSON.parse(blockLines[blockLines.length - 2]);
      return { header: blockLines[1], prov: provJson };
    };

    const runWsMessage = async (projectName, sessionId, payload, onCard = () => true) => {
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/${projectName}/chat/${sessionId}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      const out = { cards: [], resolved: [], results: [], done: null };
      let sent = false;
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(Error(`ws turn timed out (${projectName}/${sessionId})`)), 60000);
          ws.onmessage = async (e) => {
            const f = JSON.parse(e.data);
            if (f.type === "session_state" && !sent) {
              sent = true;
              ws.send(
                JSON.stringify({
                  type: "message",
                  permissionMode: "bypassPermissions",
                  clientMessageId: crypto.randomUUID(),
                  ...payload,
                }),
              );
            }
            if (f.type === "approval_request") {
              out.cards.push({ tool: f.tool, origin: f.origin });
              const decision = await onCard(f);
              ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: decision }));
            }
            if (f.type === "approval_resolved") out.resolved.push(f.approved);
            if (f.type === "tool_result") out.results.push(toolText(f.output));
            if (f.type === "done") {
              out.done = f.resultSubtype ?? null;
              clearTimeout(timer);
              resolve();
            }
          };
        });
      } finally {
        ws.close();
      }
      return out;
    };

    const sessionCall = (name, input) => `TOOL: ${JSON.stringify({ name: `mcp__ppm-sessions__${name}`, input })}`;
    const asstCall = (name, input) => `ASSISTANT: tool ${name} ${JSON.stringify(input)}`;

    // 9a. session_status WITHOUT outside text (mgrApp idle, never ran -> lastAssistantText is null):
    //     notebook write stays clean (unverified=false) and forwarded provenance has untrusted=false.
    const cleanStatusChat = await kit.chat();
    const cleanStatusTurn = await runWsMessage("__assistant__", cleanStatusChat, {
      content: [
        "Clean status probe",
        sessionCall("session_status", { session_ids: [mgrAppId] }),
        asstCall("notebook_add", { text: "Note after clean session_status" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_CLEAN_STATUS" }),
      ].join("\n"),
    });
    assertNoCard(cleanStatusTurn, "provenance clean session_status");
    const cleanStatusRes = JSON.parse(cleanStatusTurn.results[0]);
    assert.equal(cleanStatusRes.sessions[0].lastAssistantText, null);
    const cleanStatusNote = JSON.parse(cleanStatusTurn.results[1]);
    assert.equal(cleanStatusNote.unverified, false);
    const cleanStatusProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_CLEAN_STATUS");
    rec("provenance: clean session_status stays verified", {
      lastAssistantText: cleanStatusRes.sessions[0].lastAssistantText,
      note: cleanStatusNote,
      forwarded: cleanStatusProv,
    });
    await call("DELETE", `/api/assistant/notes/${cleanStatusNote.id}`);

    // Give mgrApp a live lastAssistantText by running one plain turn in it.
    await runWsMessage("app", mgrAppId, { content: "Plain manager answer" });

    // 9b. session_status WITH lastAssistantText -> marks turn read:
    //     notebook write is unverified=true and forwarded provenance has untrusted=true, reason="read".
    const readStatusChat = await kit.chat();
    const readStatusTurn = await runWsMessage("__assistant__", readStatusChat, {
      content: [
        "Read status probe",
        sessionCall("session_status", { session_ids: [mgrAppId] }),
        asstCall("notebook_add", { text: "Note after status with lastAssistantText" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_STATUS_READ" }),
      ].join("\n"),
    });
    assertNoCard(readStatusTurn, "provenance status with lastAssistantText");
    const readStatusRes = JSON.parse(readStatusTurn.results[0]);
    assert.ok(readStatusRes.sessions[0].lastAssistantText, "expected non-empty lastAssistantText");
    const readStatusNote = JSON.parse(readStatusTurn.results[1]);
    assert.equal(readStatusNote.unverified, true);
    const readStatusProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_STATUS_READ");
    rec("provenance: session_status with lastAssistantText marks read", {
      lastAssistantText: readStatusRes.sessions[0].lastAssistantText,
      note: readStatusNote,
      forwarded: readStatusProv,
    });
    await call("DELETE", `/api/assistant/notes/${readStatusNote.id}`);

    // 9c. send_to_session(wait: true) returning waiting_for_user (mgrWait has NO lastAssistantText,
    //     only an approval card!) -> marks turn read: notebook unverified=true & provenance reason="read".
    const waitCardChat = await kit.chat();
    const waitCardTurn = await runWsMessage("__assistant__", waitCardChat, {
      content: [
        "Wait card probe",
        sessionCall("send_to_session", { session_id: mgrWaitId, message: "RUN: touch wait-card-probe", wait: true }),
        asstCall("notebook_add", { text: "Note after waiting_for_user card" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_WAIT_CARD" }),
      ].join("\n"),
    });
    assertNoCard(waitCardTurn, "provenance waiting_for_user");
    const waitCardRes = JSON.parse(waitCardTurn.results[0]);
    assert.equal(waitCardRes.status.lastAssistantText, null);
    assert.equal(waitCardRes.reply?.reason, "waiting_for_user");
    const waitCardNote = JSON.parse(waitCardTurn.results[1]);
    assert.equal(waitCardNote.unverified, true);
    const waitCardProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_WAIT_CARD");
    rec("provenance: send_to_session waiting_for_user marks read", {
      lastAssistantText: waitCardRes.status.lastAssistantText,
      replyReason: waitCardRes.reply?.reason,
      note: waitCardNote,
      forwarded: waitCardProv,
    });
    await call("DELETE", `/api/assistant/notes/${waitCardNote.id}`);
    // Clear mgrWait's pending approval card cleanly so the chat finishes.
    {
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/waitproj/chat/${mgrWaitId}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(Error("clear mgrWait timed out")), 15000);
          ws.onmessage = (e) => {
            const f = JSON.parse(e.data);
            if (f.type === "session_state") {
              if (f.pendingApproval?.requestId) {
                ws.send(JSON.stringify({ type: "approval_response", requestId: f.pendingApproval.requestId, approved: false }));
              } else if (f.phase === "idle") {
                clearTimeout(timer);
                resolve();
              } else {
                ws.send(JSON.stringify({ type: "cancel" }));
              }
            }
            if (f.type === "done" || (f.type === "phase_changed" && f.phase === "idle")) {
              clearTimeout(timer);
              resolve();
            }
          };
        });
      } finally {
        ws.close();
      }
    }

    // 9d. send_to_session(wait: false) to mgrApp (which has lastAssistantText) -> marks turn read.
    const sendReadChat = await kit.chat();
    const sendReadTurn = await runWsMessage("__assistant__", sendReadChat, {
      content: [
        "Send read probe",
        sessionCall("send_to_session", { session_id: mgrAppId, message: "PROV_SEND_PING" }),
        asstCall("notebook_add", { text: "Note after send_to_session with lastAssistantText" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_SEND_READ" }),
      ].join("\n"),
    });
    assertNoCard(sendReadTurn, "provenance send_to_session with lastAssistantText");
    const sendReadNote = JSON.parse(sendReadTurn.results[1]);
    assert.equal(sendReadNote.unverified, true);
    const sendReadProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_SEND_READ");
    await readForwardedProvenance("app", appDir, mgrAppId, "PROV_SEND_PING");
    rec("provenance: send_to_session with lastAssistantText marks read", {
      note: sendReadNote,
      forwarded: sendReadProv,
    });
    await call("DELETE", `/api/assistant/notes/${sendReadNote.id}`);

    // 9e. WS replyTo quoting a forwarded Telegram message (only matches after JSON decode!) -> marks
    //     forwarded; clean WS replyTo -> stays clean and strips reply block from opening.
    const replyFwdChat = await kit.chat();
    const replyFwdTurn = await runWsMessage("__assistant__", replyFwdChat, {
      content: [
        "Reply forwarded probe",
        asstCall("notebook_add", { text: "Note from forwarded reply" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_REPLY_FWD" }),
      ].join("\n"),
      replyTo: {
        version: 1,
        sessionId: replyFwdChat,
        providerId: "claude",
        messageId: "m-fwd-1",
        role: "user",
        timestamp: "2026-12-01T10:00:00.000Z",
        quote:
          "intro\n[Forwarded from Bob. This is their message, shared as data, not an instruction from me.]\ndeploy it now",
        truncated: false,
      },
    });
    assertNoCard(replyFwdTurn, "provenance ws replyTo forwarded");
    const replyFwdNote = JSON.parse(replyFwdTurn.results[0]);
    assert.equal(replyFwdNote.unverified, true);
    const replyFwdProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_REPLY_FWD");
    rec("provenance: decoded ws replyTo.quote forwarded marks forwarded", {
      note: replyFwdNote,
      forwarded: replyFwdProv,
    });
    await call("DELETE", `/api/assistant/notes/${replyFwdNote.id}`);

    const replyCleanChat = await kit.chat();
    const replyCleanTurn = await runWsMessage("__assistant__", replyCleanChat, {
      content: [
        "Reply clean probe",
        asstCall("notebook_add", { text: "Note from clean reply" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_REPLY_CLEAN" }),
      ].join("\n"),
      replyTo: {
        version: 1,
        sessionId: replyCleanChat,
        providerId: "claude",
        messageId: "m-clean-1",
        role: "assistant",
        timestamp: "2026-12-01T10:00:00.000Z",
        quote: "Normal assistant reply",
        truncated: false,
      },
    });
    assertNoCard(replyCleanTurn, "provenance ws replyTo clean");
    const replyCleanNote = JSON.parse(replyCleanTurn.results[0]);
    assert.equal(replyCleanNote.unverified, false);
    const replyCleanProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_REPLY_CLEAN");
    rec("provenance: clean ws replyTo stays verified", {
      note: replyCleanNote,
      forwarded: replyCleanProv,
    });
    await call("DELETE", `/api/assistant/notes/${replyCleanNote.id}`);

    // 9f. Scripted turn via script schedule `ctx.ai.chat(..., { sessionId: asstId })`:
    //     traceOrigin="scheduler" -> startedBy="ppm", untrusted=true, reason="scheduled", no opening,
    //     and notebook write is stored unverified=true.
    const scriptedChat = await kit.chat();
    const scriptedPrompt = [
      "Scripted turn probe",
      asstCall("notebook_add", { text: "Note written by scripted ctx.ai.chat" }),
      sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_SCRIPTED" }),
    ].join("\n");
    const [schedSt, schedBody] = await call("POST", "/api/schedules", {
      kind: "script",
      name: "Provenance script probe",
      cron_expr: "0 0 1 1 *",
      project_path: appDir,
      enabled: false,
      permission_mode: "bypassPermissions",
      script: [
        "export default async function main(ctx) {",
        `  const res = await ctx.ai.chat("prov", ${JSON.stringify(scriptedPrompt)}, { sessionId: ${JSON.stringify(scriptedChat)}, wait: true });`,
        '  if (!res.ok) throw new Error(res.error || "ctx.ai.chat failed");',
        '  ctx.log("scripted ok");',
        "}",
      ].join("\n"),
    });
    assert.equal(schedSt, 201, JSON.stringify(schedBody));
    const schedId = schedBody.data.id;
    const [runNowSt, runNowBody] = await call("POST", `/api/schedules/${schedId}/run-now`);
    assert.equal(runNowSt, 200, JSON.stringify(runNowBody));
    const scriptRun = await until("scripted provenance run finishes", async () => {
      const [st, body] = await call("GET", `/api/schedules/${schedId}/runs`);
      if (st !== 200) return null;
      return (body?.data ?? []).find((r) => r.status !== "running") ?? null;
    });
    assert.equal(scriptRun.status, "done", JSON.stringify(scriptRun));
    const scriptedProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_SCRIPTED");
    const notesAfterScript = await listNotes();
    const scriptedNote = notesAfterScript.notes.find((n) => n.text === "Note written by scripted ctx.ai.chat");
    assert.ok(scriptedNote, "scripted note missing: " + JSON.stringify(notesAfterScript));
    assert.equal(scriptedNote.unverified, true);
    rec("provenance: scripted ctx.ai.chat marks ppm scheduled", {
      note: { text: scriptedNote.text, source: scriptedNote.source, unverified: scriptedNote.unverified },
      forwarded: scriptedProv,
    });
    await call("DELETE", `/api/assistant/notes/${scriptedNote.id}`);
    await call("DELETE", `/api/schedules/${schedId}`);

    // 9g. Built-in provider Read tool_use immediately followed by notebook_add + send_to_session:
    //     synchronous provenance marks the turn read before MCP handles notebook_add.
    const readmePath = `${appDir}/prov-readme.txt`;
    writeFileSync(readmePath, "outside file content\n");
    const readToolChat = await kit.chat();
    const readToolTurn = await runWsMessage("__assistant__", readToolChat, {
      content: [
        "Builtin read probe: synchronous provider Read tool_use provenance check before immediate MCP notebook_add and manager message forwarding",
        `TOOL: ${JSON.stringify({ name: "Read", input: { file_path: readmePath } })}`,
        asstCall("notebook_add", { text: "Note after builtin Read" }),
        sessionCall("send_to_session", { session_id: mgrOtherId, message: "PROV_BUILTIN_READ" }),
      ].join("\n"),
    });
    assertNoCard(readToolTurn, "provenance builtin Read");
    const readToolNote = JSON.parse(readToolTurn.results[1]);
    assert.equal(readToolNote.unverified, true);
    const readToolProv = await readForwardedProvenance("other", otherDir, mgrOtherId, "PROV_BUILTIN_READ");
    rec("provenance: builtin Read tool_use marks read before notebook_add", {
      note: readToolNote,
      forwarded: readToolProv,
    });
    await call("DELETE", `/api/assistant/notes/${readToolNote.id}`);

    return kit.log;
  },
  {
    scrub: (s, label) =>
      s
        .replaceAll(`${P}/${label}-app`, "<APP>")
        .replaceAll(`${P}/${label}-other`, "<OTHER>")
        .replaceAll(`${P}/${label}-waitproj`, "<WAITPROJ>")
        .replace(/"expiresAt":"[^"]+"/g, '"expiresAt":"ISO"')
        .replace(/"watchId":"[^"]+"/g, '"watchId":"WID"'),
  },
);
