// Paired contract for Slice 2 of Assistant MCP (Hub + Org + Managers, 7 tools) against pinned TS (b22b8718):
//  - ppm_cli_reference (default index, named group, unknown group, refusals, stays clean in provenance)
//  - manager_assign & manager_unassign (refusals, card summary parity, allow, deny, replace:true, stale re-check)
//  - org_overview (off refusal, full vs title telegramDetail, departments, members, archived count, project filter)
//  - chats_attention (refusals, assistantCards, live needsDecision card, project/since filters)
//  - chat_answer_approval (refusals, summary parity, deny leaves card waiting, allow answers target chat, stale re-check)
//  - card_withdraw (off refusal, validation refusals, 8-char prefix + supersededBy withdrawal, disappears from chats_attention)
import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { assertNoCard, runPaired, toolText } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const P = H + "/amcp-hub-proj";

const sessionCall = (name, input = {}) =>
  `TOOL: ${JSON.stringify({ name: `mcp__ppm-sessions__${name}`, input })}`;
const parseFirst = (t) => JSON.parse(t.results[0]);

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
  "Assistant MCP hub, org & manager tools",
  async (kit) => {
    const { call, rec, turn, tool, refusals, port, token } = kit;
    const alphaDir = `${P}/${kit.label}-alpha`;
    const betaDir = `${P}/${kit.label}-beta`;
    mkdirSync(alphaDir, { recursive: true });
    mkdirSync(betaDir, { recursive: true });
    assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
    assert.equal((await call("POST", "/api/projects", { path: betaDir, name: "beta" }))[0], 201);
    assert.equal(
      (
        await call("PUT", "/api/settings/ai", {
          ppm_tools: { session_status: true, send_to_session: true, create_session: true, report_withdraw: true },
        })
      )[0],
      200,
    );

    const runWsMessage = (project, sessionId, payload) =>
      new Promise((resolve, reject) => {
        const ws = new WebSocket(
          `ws://127.0.0.1:${port}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
        );
        const results = [];
        let sent = false;
        const timer = setTimeout(() => {
          ws.close();
          reject(Error(`ws turn timed out for ${project}/${sessionId}`));
        }, 30000);
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", clientMessageId: crypto.randomUUID(), ...payload }));
          }
          if (f.type === "tool_result") results.push(toolText(f.output));
          if (f.type === "done") {
            clearTimeout(timer);
            ws.close();
            resolve({ results, done: f.resultSubtype ?? "success" });
          }
        };
        ws.onerror = () => {
          clearTimeout(timer);
          reject(Error(`ws error for ${project}/${sessionId}`));
        };
      });

    // Opens a project chat in `default` permission mode and waits until Bash triggers a pendingApproval card,
    // keeping the WS open so Assistant's chats_attention / chat_answer_approval can inspect and answer it.
    const openWaitingChat = async (project, sessionId, content) => {
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      let doneResolve;
      const donePromise = new Promise((r) => {
        doneResolve = r;
      });
      const card = await new Promise((resolve, reject) => {
        let sent = false;
        const timer = setTimeout(() => {
          ws.close();
          reject(Error(`waiting card timed out for ${project}/${sessionId}`));
        }, 25000);
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(
              JSON.stringify({
                type: "message",
                content,
                permissionMode: "default",
                clientMessageId: crypto.randomUUID(),
              }),
            );
          }
          if (f.type === "approval_request") {
            clearTimeout(timer);
            resolve(f);
          }
          if (f.type === "done") doneResolve(f);
        };
        ws.onerror = () => {
          clearTimeout(timer);
          reject(Error(`ws error waiting for card in ${project}/${sessionId}`));
        };
      });
      return {
        card,
        waitDone: () =>
          Promise.race([
            donePromise,
            new Promise((_, rej) => setTimeout(() => rej(Error(`done timed out for ${sessionId}`)), 20000)),
          ]),
        answerDirectly: (approved) =>
          ws.send(JSON.stringify({ type: "approval_response", requestId: card.requestId, approved })),
        close: () => ws.close(),
      };
    };

    const createProjectChat = async (project, dir, title, { warm = true } = {}) => {
      const [st, body] = await call("POST", `/api/project/${project}/chat/sessions`, { providerId: "claude", title });
      assert.equal(st, 201, JSON.stringify(body));
      const sid = body.data.id;
      if (warm) {
        await runWsMessage(project, sid, { content: "Hello project chat", permissionMode: "bypassPermissions" });
      } else {
        seedClaudeTranscript(dir, sid);
      }
      return sid;
    };

    const otherAsstId = await kit.chat();

    // 1. ppm_cli_reference: index, named group, unknown group, refusals, and clean provenance.
    {
      const refTurn = await turn(
        "seq " +
          JSON.stringify([
            ["ppm_cli_reference", {}],
            ["notebook_add", { text: "Note after CLI reference stays clean" }],
          ]),
      );
      assertNoCard(refTurn, "ppm_cli_reference default");
      const refText = refTurn.results[0];
      const noteRes = JSON.parse(refTurn.results[1]);
      assert.equal(noteRes.unverified, false);
      const lines = refText.split("\n");
      const groupLines = lines.slice(lines.indexOf("## Command groups"));
      rec("ppm_cli_reference: index and clean provenance", {
        hasHeader: refText.includes("# Running `ppm` from this Assistant"),
        hasToolsSection: refText.includes("## Use the Assistant's tools instead"),
        hasServerSection: refText.includes("## Commands that go through the running server (prefer these)"),
        hasDirectSection: refText.includes("## Commands that need no server"),
        hasUserOnlySection: refText.includes("## Steps only the user takes (no command)"),
        groupCount: groupLines.filter((l) => l.startsWith("- ")).length,
        groups: groupLines,
        noteUnverified: noteRes.unverified,
      });
      await call("DELETE", `/api/assistant/notes/${noteRes.id}`);

      const cfgTurn = await turn(tool("ppm_cli_reference", { group: "config" }));
      assertNoCard(cfgTurn, "ppm_cli_reference config");
      const cfgIdx = cfgTurn.results[0].indexOf("## ppm config");
      rec("ppm_cli_reference: named group config", cfgTurn.results[0].slice(cfgIdx));

      const badGroupTurn = await turn(tool("ppm_cli_reference", { group: "nonexistent" }));
      assertNoCard(badGroupTurn, "ppm_cli_reference unknown group");
      const missIdx = badGroupTurn.results[0].indexOf('No command group "nonexistent".');
      rec("ppm_cli_reference: unknown group", badGroupTurn.results[0].slice(missIdx, missIdx + 140));

      await refusals("ppm_cli_reference: refusals", "ppm_cli_reference", [
        ["null group", { group: null }],
        ["numeric group", { group: 42 }],
        ["over 40 chars", { group: "a".repeat(41) }],
      ]);
    }

    // 2. manager_assign & manager_unassign.
    const alphaChat1 = await createProjectChat("alpha", alphaDir, "Alpha Dev 1", { warm: true });
    const alphaChat2 = await createProjectChat("alpha", alphaDir, "Alpha Dev 2", { warm: true });
    const betaChat1 = await createProjectChat("beta", betaDir, "Beta Dev 1", { warm: true });

    {
      await refusals("manager_assign: refusals", "manager_assign", [
        ["missing project", { sessionId: alphaChat1 }],
        ["unknown project", { project: "ghost", sessionId: alphaChat1 }],
        ["assistant project", { project: "__assistant__", sessionId: alphaChat1 }],
        ["codex providerId", { project: "alpha", sessionId: alphaChat1, providerId: "codex" }],
        ["non-bool replace", { project: "alpha", sessionId: alphaChat1, replace: "yes" }],
        ["bad sessionId", { project: "alpha", sessionId: "bad" }],
        ["assistant session", { project: "alpha", sessionId: otherAsstId }],
        ["cross-project session", { project: "alpha", sessionId: betaChat1 }],
      ]);
      await refusals("manager_unassign: no manager refusal", "manager_unassign", [
        ["no manager yet", { project: "alpha" }],
      ]);

      // Assign alphaChat1 (allow).
      const assign1 = await turn(
        tool("manager_assign", { project: "alpha", sessionId: alphaChat1 }),
        () => true,
      );
      rec("manager_assign: allow first manager", assign1);

      // Refusals when already assigned.
      await refusals("manager_assign: already assigned refusals", "manager_assign", [
        ["same chat already manager", { project: "alpha", sessionId: alphaChat1 }],
        ["other chat without replace", { project: "alpha", sessionId: alphaChat2 }],
      ]);

      // Replace with alphaChat2 -> deny first, then allow.
      const denyReplace = await turn(
        tool("manager_assign", { project: "alpha", sessionId: alphaChat2, replace: true }),
        () => false,
      );
      rec("manager_assign: deny replace", denyReplace);

      const allowReplace = await turn(
        tool("manager_assign", { project: "alpha", sessionId: alphaChat2, replace: true }),
        () => true,
      );
      rec("manager_assign: allow replace", allowReplace);

      // Stale check: unassign via HTTP while assign card waits -> approve -> stale refusal.
      const staleAssign = await turn(
        tool("manager_assign", { project: "alpha", sessionId: alphaChat1, replace: true }),
        async () => {
          assert.equal((await call("DELETE", "/api/assistant/managers/alpha"))[0], 200);
          return true;
        },
      );
      rec("manager_assign: stale after external unassign", staleAssign);

      // Stale replace check: another chat takes the manager role while assign(replace:true) card waits
      // -> approve -> stale refusal AND the newly assigned manager stays intact.
      const alphaChat3 = await createProjectChat("alpha", alphaDir, "Alpha Dev 3", { warm: true });
      assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: alphaChat2 }))[0], 200);
      const staleReplace = await turn(
        tool("manager_assign", { project: "alpha", sessionId: alphaChat1, replace: true }),
        async () => {
          assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: alphaChat3 }))[0], 200);
          return true;
        },
      );
      const [, mgrsAfterStaleReplace] = await call("GET", "/api/assistant/managers");
      const alphaMgrAfterReplace = mgrsAfterStaleReplace.data.managers.find((m) => m.projectName === "alpha");
      assert.equal(alphaMgrAfterReplace?.sessionId, alphaChat3);
      rec("manager_assign: stale after external replace keeps new manager", {
        turn: staleReplace,
        survivingManagerTitle: alphaMgrAfterReplace?.title ?? null,
      });

      // Stale unassign check: manager is replaced while unassign card waits -> approve -> stale refusal
      // AND the newly assigned manager (alphaChat1) stays intact.
      const staleUnassign = await turn(
        tool("manager_unassign", { project: "alpha" }),
        async () => {
          assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: alphaChat1 }))[0], 200);
          return true;
        },
      );
      const [, mgrsAfterStaleUnassign] = await call("GET", "/api/assistant/managers");
      const alphaMgrAfterUnassign = mgrsAfterStaleUnassign.data.managers.find((m) => m.projectName === "alpha");
      assert.equal(alphaMgrAfterUnassign?.sessionId, alphaChat1);
      rec("manager_unassign: stale after external replace keeps new manager", {
        turn: staleUnassign,
        survivingManagerTitle: alphaMgrAfterUnassign?.title ?? null,
      });

      // Assign betaChat1 on beta (alphaChat1 is already alpha's manager from above).
      assert.equal((await call("PUT", "/api/assistant/managers/beta", { sessionId: betaChat1 }))[0], 200);

      // Unassign beta: deny first, then allow, then re-assign for org_overview.
      const denyUnassign = await turn(tool("manager_unassign", { project: "beta" }), () => false);
      rec("manager_unassign: deny", denyUnassign);
      const allowUnassign = await turn(tool("manager_unassign", { project: "beta" }), () => true);
      rec("manager_unassign: allow", allowUnassign);
      assert.equal((await call("PUT", "/api/assistant/managers/beta", { sessionId: betaChat1 }))[0], 200);
    }

    // 3. org_overview: off refusal -> enable -> full vs title telegramDetail + departments + members + archived.
    {
      const offTurn = await turn(tool("org_overview", {}));
      assertNoCard(offTurn, "org_overview while off");
      rec("org_overview: refused while org chart off", offTurn.results[0]);

      assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
      assert.equal((await call("PATCH", "/api/assistant/managers/alpha", { telegramDetail: "full" }))[0], 200);
      assert.equal((await call("PATCH", "/api/assistant/managers/beta", { telegramDetail: "title" }))[0], 200);

      const [deptSt, deptBody] = await call("POST", "/api/org/departments", { project: "alpha", name: "Ops" });
      assert.equal(deptSt, 201, JSON.stringify(deptBody));
      const deptId = deptBody.data.department.id;

      const [m1St, m1Body] = await call("POST", "/api/org/members", {
        project: "alpha",
        sessionId: alphaChat2,
        title: "Deployer",
        departmentId: deptId,
        superiorSessionId: alphaChat1,
      });
      assert.equal(m1St, 201, JSON.stringify(m1Body));

      const alphaArchChat = await createProjectChat("alpha", alphaDir, "Archived Helper", { warm: false });
      const [m2St] = await call("POST", "/api/org/members", {
        project: "alpha",
        sessionId: alphaArchChat,
        title: "Old Role",
        superiorSessionId: alphaChat1,
      });
      assert.equal(m2St, 201);
      assert.equal((await call("POST", `/api/org/members/${alphaArchChat}/archive`, {}))[0], 200);

      await refusals("org_overview: refusals", "org_overview", [
        ["blank project", { project: "   " }],
        ["unknown project", { project: "ghost" }],
      ]);

      const allOrg = await turn(tool("org_overview", {}));
      assertNoCard(allOrg, "org_overview all");
      rec("org_overview: full and title projects", allOrg.results[0]);

      const alphaOrg = await turn(tool("org_overview", { project: "alpha" }));
      assertNoCard(alphaOrg, "org_overview alpha");
      rec("org_overview: filtered to alpha", alphaOrg.results[0]);

      assert.equal((await call("PUT", "/api/org/settings", { enabled: false }))[0], 200);
    }

    // 4. chats_attention, chat_answer_approval & card_withdraw.
    {
      // Create a fresh Claude chat and assign it as alpha's manager BEFORE its first live turn so
      // its Claude process starts with `report_to_assistant` loaded on both TS and Rust.
      const [mgrSt, mgrBody] = await call("POST", "/api/project/alpha/chat/sessions", {
        providerId: "claude",
        title: "Alpha Reporter",
      });
      assert.equal(mgrSt, 201, JSON.stringify(mgrBody));
      const alphaReporter = mgrBody.data.id;
      assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: alphaReporter }))[0], 200);

      const rpt1 = await runWsMessage("alpha", alphaReporter, {
        permissionMode: "bypassPermissions",
        content: sessionCall("report_to_assistant", {
          kind: "needs_decision",
          title: "Deploy release candidate?",
          body: "All checks passed on `main`.",
          options: [
            { id: "ship", label: "Ship now", description: "Merges and releases now" },
            { id: "wait", label: "Wait for QA", description: "Keeps it open until QA signs off" },
          ],
        }),
      });
      const card1Id = JSON.parse(rpt1.results[0]).cardId;
      assert.ok(card1Id, "card1Id missing: " + JSON.stringify(rpt1));

      const rpt2 = await runWsMessage("alpha", alphaReporter, {
        permissionMode: "bypassPermissions",
        content: sessionCall("report_to_assistant", {
          kind: "needs_decision",
          title: "Updated release plan",
          body: "Replaces the earlier prompt.",
          // Rust asks what OK does on a card with no choices and no draft; the TS reference refuses `does`.
          ...(kit.label === "rust" ? { does: "Releases on the updated plan" } : {}),
        }),
      });
      const card2Id = JSON.parse(rpt2.results[0]).cardId;
      assert.ok(card2Id, "card2Id missing: " + JSON.stringify(rpt2));

      // Before opening a live ordinary-chat approval card (whose mirror into assistant_cards belongs to
      // the separate ordinary-chat-cards/signals lane), verify chats_attention reports the open manager cards whole.
      const attReports = await turn(tool("chats_attention", { since: "6h" }));
      assertNoCard(attReports, "chats_attention open manager cards");
      const parsedReports = parseFirst(attReports);
      rec("chats_attention: open assistantCards (manager reports)", {
        assistantCards: parsedReports.assistantCards.map((c) => ({
          kind: c.kind,
          project: c.project,
          title: c.title,
          body: c.body,
          okOffered: c.okOffered,
          hasDraft: c.hasDraft,
          choices: c.choices,
        })),
        needsDecision: parsedReports.needsDecision,
        note: parsedReports.note,
      });

      // Open a fresh project chat in `default` permission mode so Bash triggers a waiting approval card on both servers.
      const [askSt, askBody] = await call("POST", "/api/project/beta/chat/sessions", {
        providerId: "claude",
        title: "Beta Ask 1",
      });
      assert.equal(askSt, 201, JSON.stringify(askBody));
      const betaAskChat = askBody.data.id;
      await runWsMessage("beta", betaAskChat, { content: "Hello ask chat", permissionMode: "default" });

      const waiting1 = await openWaitingChat("beta", betaAskChat, "RUN: touch hub-attention-probe");
      const reqId1 = waiting1.card.requestId;

      // The waiting card mirrored for the Assistant (`kind: "approval"` naming the chat), as its card list shows it;
      // `until` waits for the mirror listener to catch up with the chat.
      const betaCards = async (until = () => true) => {
        let list = [];
        for (let i = 0; i < 40; i++) {
          const data = (await call("GET", "/api/assistant/cards?project=beta"))[1]?.data;
          list = (Array.isArray(data) ? data : data?.cards ?? [])
            .filter((c) => c.kind === "approval")
            .sort((a, b) => a.createdAt - b.createdAt)
            .map((c) => ({
              kind: c.kind,
              title: c.title,
              status: c.status,
              chat: c.sessionId === betaAskChat ? "beta ask" : c.sessionId,
              requestId: c.payload?.requestId === reqId1 ? "first" : c.payload?.requestId ? "other" : null,
              answer: c.answer ? { by: c.answer.by, channel: c.answer.channel, note: c.answer.note, approved: c.answer.approved } : null,
            }));
          if (until(list)) break;
          await new Promise((r) => setTimeout(r, 150));
        }
        return list;
      };
      rec("mirror: the waiting Bash card", await betaCards((l) => l.some((c) => c.kind === "approval")));

      try {
        await refusals("chats_attention: refusals", "chats_attention", [
          ["unknown project", { project: "ghost" }],
          ["assistant project", { project: "__assistant__" }],
          ["zero hours", { since: "0h" }],
          ["too many hours", { since: "169h" }],
          ["bad since word", { since: "yesterday" }],
        ]);

        const attAll = await turn(tool("chats_attention", { since: "6h" }));
        assertNoCard(attAll, "chats_attention all");
        const parsedAll = parseFirst(attAll);
        rec("chats_attention: live needsDecision", {
          needsDecision: parsedAll.needsDecision.map((d) => ({
            project: d.project,
            providerId: d.providerId,
            title: d.title,
            queuedCards: d.queuedCards,
            card: {
              kind: d.card.kind,
              tool: d.card.tool,
              headline: d.card.headline,
              deciding: d.card.deciding,
            },
          })),
          note: parsedAll.note,
        });
        // chats_attention also lists the mirrored card among the Assistant's own cards.
        rec(
          "chats_attention: mirrored approval card",
          parsedAll.assistantCards
            .filter((c) => c.project === "beta")
            .map((c) => ({ kind: c.kind, project: c.project, title: c.title, body: c.body, okOffered: c.okOffered, hasDraft: c.hasDraft, choices: c.choices })),
        );

        const attAlpha = await turn(tool("chats_attention", { project: "alpha", since: "6h" }));
        assertNoCard(attAlpha, "chats_attention alpha filter");
        const parsedAlpha = parseFirst(attAlpha);
        rec("chats_attention: project filter isolates alpha", {
          assistantCardCount: parsedAlpha.assistantCards.length,
          needsDecisionCount: parsedAlpha.needsDecision.length,
        });

        // chat_answer_approval refusals.
        await refusals("chat_answer_approval: refusals", "chat_answer_approval", [
          ["missing requestId", { project: "beta", sessionId: betaAskChat, decision: "allow" }],
          ["bad decision", { project: "beta", sessionId: betaAskChat, requestId: reqId1, decision: "maybe" }],
          ["wrong requestId", { project: "beta", sessionId: betaAskChat, requestId: "wrong-req", decision: "allow" }],
          [
            "answersById on non-question",
            { project: "beta", sessionId: betaAskChat, requestId: reqId1, decision: "allow", answersById: { q1: ["x"] } },
          ],
          ["chat with no waiting card", { project: "alpha", sessionId: alphaChat2, requestId: reqId1, decision: "allow" }],
        ]);

        // Deny on Assistant's card -> target chat stays waiting.
        const denyAns = await turn(
          tool("chat_answer_approval", { project: "beta", sessionId: betaAskChat, requestId: reqId1, decision: "allow" }),
          () => false,
        );
        rec("chat_answer_approval: deny confirmation leaves target waiting", denyAns);
        rec("mirror: still open after the refused confirmation", await betaCards());

        // Allow on Assistant's card -> answers target chat's Bash card cleanly!
        const allowAns = await turn(
          tool("chat_answer_approval", { project: "beta", sessionId: betaAskChat, requestId: reqId1, decision: "allow" }),
          () => true,
        );
        await waiting1.waitDone();
        rec("chat_answer_approval: allow executes target chat card", allowAns);
        rec("mirror: after chat_answer_approval allowed it", await betaCards((l) => l.every((c) => c.status !== "open")));
      } finally {
        waiting1.close();
      }

      // Stale chat_answer_approval: target card answered directly on WS while Assistant's card waits.
      const waiting2 = await openWaitingChat("beta", betaAskChat, "RUN: touch hub-stale-probe");
      try {
        const staleAns = await turn(
          tool("chat_answer_approval", {
            project: "beta",
            sessionId: betaAskChat,
            requestId: waiting2.card.requestId,
            decision: "deny",
          }),
          async () => {
            waiting2.answerDirectly(false);
            await waiting2.waitDone();
            return true;
          },
        );
        rec("chat_answer_approval: stale when answered elsewhere", staleAns);
        rec("mirror: the second card, answered in the chat", await betaCards((l) => l.length >= 2 && l.every((c) => c.status !== "open")));
      } finally {
        waiting2.close();
      }

      // card_withdraw: off refusal -> turn on -> validation refusals -> 8-char prefix + supersededBy withdraw.
      assert.equal((await call("PUT", "/api/settings/ai", { ppm_tools: { report_withdraw: false } }))[0], 200);
      const wdOff = await turn(tool("card_withdraw", { cards: [card1Id], reason: "Superseded" }));
      assertNoCard(wdOff, "card_withdraw off");
      rec("card_withdraw: refused when setting off", wdOff.results[0]);

      assert.equal((await call("PUT", "/api/settings/ai", { ppm_tools: { report_withdraw: true } }))[0], 200);
      await refusals("card_withdraw: refusals", "card_withdraw", [
        ["empty cards", { cards: [], reason: "Done" }],
        ["missing reason", { cards: [card1Id] }],
        [
          "bad supersededBy",
          { cards: [card1Id], reason: "Replaced", supersededBy: "00000000-0000-4000-8000-000000000000" },
        ],
      ]);

      const wdOk = await turn(
        tool("card_withdraw", {
          cards: [card1Id.slice(0, 8), "00000000-0000-4000-8000-000000000000"],
          reason: "Replaced by updated plan",
          supersededBy: card2Id,
        }),
      );
      assertNoCard(wdOk, "card_withdraw prefix + supersededBy");
      rec("card_withdraw: withdraws by 8-char prefix with supersededBy", parseFirst(wdOk));

      // Confirm withdrawn card no longer appears in chats_attention.assistantCards.
      const attAfterWd = await turn(tool("chats_attention", { project: "alpha", since: "6h" }));
      assertNoCard(attAfterWd, "chats_attention after card_withdraw");
      rec(
        "chats_attention: withdrawn card removed from assistantCards",
        parseFirst(attAfterWd).assistantCards.map((c) => c.title),
      );
    }

    return kit.log;
  },
  {
    scrub: (s, label) =>
      s
        .replaceAll(`${P}/${label}-alpha`, "<ALPHA>")
        .replaceAll(`${P}/${label}-beta`, "<BETA>")
        .replace(/"value":"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z"/g, '"value":"ISO"')
        .replace(/"card":"[0-9a-f-]{8,36}"/gi, '"card":"<CID>"')
        .replace(/- [0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12} /gi, "- <CID> ")
        .replace(/- [0-9a-f]{8} /gi, "- <CID8> ")
        .replace(/"requestId":"[^"]+"/g, '"requestId":"<REQ>"')
        .replace(/card [0-9a-f-]+/gi, "card <REQ>"),
  },
);
