// Paired TS==Rust contract for the 5 `manager_spec_*` tools on `ppm-sessions` MCP
// (`manager_spec_status`, `manager_spec_review`, `manager_spec_task`, `manager_spec_run`, `manager_spec_setup`),
// the one-time `spec_manager` grant card, SpecHold submission wake & settlement, drawing review,
// manager approval undo/revoke, journal logging, `/ws/global` event, and vault secret scrubbing.
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { assertNoCard, runPaired, toolText } from "./p8-assistant-tools-lib.mjs";

const H = process.env.HOME;
const FIXTURE_CTL = "http://127.0.0.1:8295";

const sessionLine = (name, input = {}) =>
  `VAULTTOOL: ${JSON.stringify({ name, input })}`;

async function resetFixtureApi() {
  await fetch(`${FIXTURE_CTL}/reset`);
}

async function waitForPrompt(match, label, timeoutMs = 20_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const r = await fetch(`${FIXTURE_CTL}/prompts`);
    const { prompts } = await r.json();
    const hit = prompts.find((p) => p.includes(match));
    if (hit) return hit;
    await Bun.sleep(100);
  }
  throw new Error(`${label}: timed out waiting for fixture prompt matching ${JSON.stringify(match)}`);
}

await runPaired(
  "Manager spec MCP tools + SpecHold",
  async (kit) => {
    const { call, rec, label, port, token } = kit;
    const root = `${H}/mgr-specs-${label}`;
    const demoDir = `${root}/demo`;
    const otherDir = `${root}/other`;
    mkdirSync(demoDir, { recursive: true });
    mkdirSync(otherDir, { recursive: true });

    assert.equal((await call("POST", "/api/projects", { name: "demo", path: demoDir }))[0], 201);
    assert.equal((await call("POST", "/api/projects", { name: "other", path: otherDir }))[0], 201);
    // Enable session_status + vault so ordinary chats attach `ppm-sessions` and vault scrubber can be tested.
    assert.equal(
      (await call("PUT", "/api/settings/ai", {
        ppm_tools: { session_status: true, vault_list: true, vault_read: true },
      }))[0],
      200,
    );
    assert.equal((await call("PUT", "/api/notifications/settings", { delay_seconds: 0 }))[0], 200);

    // Watch `/ws/global` for `assistant:manager_spec_actions_changed`.
    const globalEvents = [];
    const globalWs = new WebSocket(
      `ws://127.0.0.1:${port}/ws/global?token=${encodeURIComponent(token)}`,
    );
    await new Promise((resolve, reject) => {
      globalWs.onopen = resolve;
      globalWs.onerror = reject;
    });
    globalWs.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "assistant:manager_spec_actions_changed") globalEvents.push(f);
    };

    // Helper: run one user turn on a project or assistant chat, capturing cards & tool results.
    async function runChat(project, id, content, onCard = () => true) {
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/${project}/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      const out = { cards: [], resolved: [], results: [], done: null };
      let sent = false;
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(
            () => reject(new Error(`${label}: chat turn timed out (${project}/${id})`)),
            60_000,
          );
          ws.onmessage = async (e) => {
            const f = JSON.parse(e.data);
            if (!sent && ((f.type === "session_state" && f.phase === "idle") || (f.type === "phase_changed" && f.phase === "idle"))) {
              sent = true;
              ws.send(
                JSON.stringify({
                  type: "message",
                  content,
                  permissionMode: "bypassPermissions",
                  clientMessageId: crypto.randomUUID(),
                }),
              );
              return;
            }
            if (!sent) return;
            if (f.type === "approval_request") {
              out.cards.push({ tool: f.tool, input: f.input, remember: f.remember ?? null });
              const decision = await onCard(f);
              if (f.tool === "ppm:session_collab") {
                const [st, body] = await call(
                  "POST",
                  `/api/sessions-collab/approvals/${encodeURIComponent(f.requestId)}`,
                  { answer: decision ? "allow_once" : "deny" },
                );
                assert.equal(st, 200, `${label}: collab approval answer failed: ${JSON.stringify(body)}`);
              } else {
                ws.send(
                  JSON.stringify({
                    type: "approval_response",
                    requestId: f.requestId,
                    approved: Boolean(decision),
                  }),
                );
              }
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
    }

    async function waitManagerIdle(timeoutMs = 20_000) {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        const [, res] = await call("GET", "/api/assistant/managers");
        const m = (res?.data?.managers ?? []).find((x) => x.projectName === "demo");
        if (m && m.phase === "idle") return;
        await Bun.sleep(100);
      }
      throw new Error(`${label}: manager stayed busy`);
    }

    async function specActions() {
      const [status, body] = await call("GET", "/api/assistant/managers/demo/spec-actions");
      assert.equal(status, 200);
      return {
        approves: body.data.approves,
        actions: body.data.actions.map((a) => ({
          specSlug: a.specSlug,
          action: a.action,
          phase: a.phase,
          taskId: a.taskId,
          detail: a.detail,
          summary: a.summary,
          reason: a.reason,
          undone: a.undoneAt !== null,
        })),
      };
    }

    async function todayJournal() {
      const [, today] = await call("GET", "/api/journal/today");
      const day = today.data.day;
      const [, page] = await call("GET", `/api/journal/day/${day}?project=demo`);
      return page?.data?.page?.body ?? "";
    }

    try {
      // Create chats: manager, ordinary project chats, cross-project chat, design chat, assistant chat.
      const mgr = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Demo Manager" }))[1].data.id;
      const specChat = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Spec Driver 1" }))[1].data.id;
      const specChat2 = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Spec Driver 2" }))[1].data.id;
      const specChat3 = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Spec Driver 3" }))[1].data.id;
      const otherChat = (await call("POST", "/api/project/other/chat/sessions", { providerId: "claude", title: "Other Project Chat" }))[1].data.id;
      const heroDesign = (await call("POST", "/api/project/demo/designs", { title: "Hero", kind: "page" }))[1].data.slug;
      const designChat = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Design Chat", designSlug: heroDesign }))[1].data.id;
      const asstChat = (await call("POST", "/api/project/__assistant__/chat/sessions", { assistant: true, providerId: "claude", title: "Assistant Check" }))[1].data.id;

      // Assign `mgr` BEFORE its first turn so both TS and Rust start its CLI with manager tools.
      assert.equal((await call("PUT", "/api/assistant/managers/demo", { sessionId: mgr }))[0], 200);

      // 1. Tool visibility: ordinary chat and Assistant do NOT see manager_spec_*; manager DOES.
      const ordTry = await runChat("demo", specChat, sessionLine("manager_spec_status", {}));
      assertNoCard(ordTry, "ordinary chat manager_spec_status");
      rec("ordinary chat cannot see manager_spec_status", ordTry.results.every((r) => r.includes("No such tool available")));

      const asstTry = await runChat("__assistant__", asstChat, sessionLine("manager_spec_status", {}));
      assertNoCard(asstTry, "assistant chat manager_spec_status");
      rec("assistant chat cannot see manager_spec_status", asstTry.results.every((r) => r.includes("No such tool available")));

      // Manager sees all 5 tools and can call read-only manager_spec_status BEFORE grant with no card.
      const status0 = await runChat("demo", mgr, sessionLine("manager_spec_status", {}));
      assertNoCard(status0, "pre-grant manager_spec_status");
      rec("pre-grant status empty", status0.results);

      // 2. Pre-grant validation errors must NOT trigger a grant card.
      const badArgs = [
        ["review bad phase", "manager_spec_review", { slug: "x", phase: "bogus", decision: "approve", reason: "r" }],
        ["review bad decision", "manager_spec_review", { slug: "x", phase: "requirements", decision: "nope", reason: "r" }],
        ["review empty reason", "manager_spec_review", { slug: "x", phase: "requirements", decision: "approve", reason: "   " }],
        ["review long reason", "manager_spec_review", { slug: "x", phase: "requirements", decision: "approve", reason: "a".repeat(501) }],
        ["review missing note", "manager_spec_review", { slug: "x", phase: "requirements", decision: "request_changes", reason: "r" }],
        ["task bad action", "manager_spec_task", { slug: "x", task: "1", action: "skip", reason: "r" }],
        ["task bad id", "manager_spec_task", { slug: "x", task: "abc", action: "run", reason: "r" }],
        ["run bad action", "manager_spec_run", { slug: "x", action: "pause", reason: "r" }],
        ["run bad mode", "manager_spec_run", { slug: "x", action: "run_all", mode: "bogus", reason: "r" }],
        ["setup bad action", "manager_spec_setup", { action: "delete", reason: "r" }],
        ["setup bad checks", "manager_spec_setup", { action: "checks", slug: "x", checks: "strict", reason: "r" }],
      ];
      const badTurn = await runChat(
        "demo",
        mgr,
        badArgs.map(([, name, input]) => sessionLine(name, input)).join("\n"),
      );
      assertNoCard(badTurn, "pre-grant validation refusals");
      rec("pre-grant validation errors", badArgs.map(([lbl], i) => [lbl, badTurn.results[i]]));

      // 3. Grant card denied: shows `spec_manager` card, does nothing, keeps approves=false.
      const denied = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_setup", { action: "create", title: "Widget", reason: "Kick off widget" }),
        () => false,
      );
      rec("grant denied", { cards: denied.cards, resolved: denied.resolved, results: denied.results, actions: await specActions() });

      // 4. Grant card allowed: approves=true, records grant + create, writes journal (only create), emits WS event.
      globalEvents.length = 0;
      const granted = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_setup", { action: "create", title: "Widget", session_id: specChat, reason: "Kick off widget" }),
        () => true,
      );
      for (let i = 0; i < 40 && globalEvents.length === 0; i++) await Bun.sleep(25);
      rec("grant allowed + create", {
        cards: granted.cards,
        resolved: granted.resolved,
        results: granted.results,
        actions: await specActions(),
        wsChanged: globalEvents.some((e) => e.projectName === "demo"),
        journal: await todayJournal(),
      });

      // 5. Post-grant status (no card) & manager_spec_setup edge cases (refusals, create unbound, attach, checks).
      const setupTurn = await runChat(
        "demo",
        mgr,
        [
          sessionLine("manager_spec_status", { slug: "widget" }),
          sessionLine("manager_spec_status", { slug: "missing-spec" }),
          sessionLine("manager_spec_setup", { action: "create", title: "Self", session_id: mgr, reason: "Try self" }),
          sessionLine("manager_spec_setup", { action: "create", title: "Asst", session_id: asstChat, reason: "Try assistant" }),
          sessionLine("manager_spec_setup", { action: "create", title: "Des", session_id: designChat, reason: "Try design" }),
          sessionLine("manager_spec_setup", { action: "create", title: "Oth", session_id: otherChat, reason: "Try other" }),
          sessionLine("manager_spec_setup", { action: "create", title: "Dup", session_id: specChat, reason: "Try already bound" }),
          sessionLine("manager_spec_setup", { action: "create", title: "Widget", reason: "Unbound second spec" }),
          sessionLine("manager_spec_setup", { action: "attach", slug: "widget-2", session_id: specChat2, reason: "Bind driver 2" }),
          sessionLine("manager_spec_setup", { action: "attach", slug: "widget-2", session_id: specChat3, reason: "Move to driver 3" }),
          sessionLine("manager_spec_setup", { action: "checks", slug: "widget", checks: "thorough", reason: "Enable TDD" }),
          sessionLine("manager_spec_setup", { action: "checks", slug: "widget", checks: "thorough", reason: "Already TDD" }),
          sessionLine("manager_spec_setup", { action: "checks", slug: "widget", checks: "standard", reason: "Back to standard" }),
        ].join("\n"),
      );
      assertNoCard(setupTurn, "post-grant setup calls");
      rec("post-grant status + setup edge cases", setupTurn.results);

      // 6. SpecHold submission wake + manager_spec_review (request_changes, approve, undo, drawing, leave_to_user, own-spec).
      const reqPath = `${demoDir}/specs/widget/requirements.md`;
      writeFileSync(
        reqPath,
        `${readFileSync(reqPath, "utf8").replace("UI: no", "UI: yes")}\n`,
      );
      await resetFixtureApi();
      assert.equal((await call("POST", "/api/project/demo/specs/widget/submit/requirements", {}))[0], 200);
      const wakePrompt = await waitForPrompt("PPM: spec documents of this project were submitted", label);
      await waitManagerIdle();
      const wakeIdx = wakePrompt.indexOf("PPM: spec documents of this project were submitted");
      rec("SpecHold wake prompt", wakePrompt.slice(wakeIdx));

      // Check status while waitingForReview, then request_changes, then approve.
      await resetFixtureApi();
      const rev1 = await runChat(
        "demo",
        mgr,
        [
          sessionLine("manager_spec_status", { slug: "widget" }),
          sessionLine("manager_spec_review", {
            slug: "widget",
            phase: "requirements",
            decision: "request_changes",
            note: "Clarify AC 1",
            reason: "Needs clearer criteria",
          }),
        ].join("\n"),
      );
      assertNoCard(rev1, "request_changes");
      const changePrompt = await waitForPrompt("Please change requirements.md: Clarify AC 1", label);
      rec("status waiting + request_changes", {
        results: rev1.results,
        specChatPrompt: changePrompt.slice(changePrompt.indexOf("Please change requirements.md:")),
      });

      await resetFixtureApi();
      const revApprove = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "widget",
          phase: "requirements",
          decision: "approve",
          reason: "Requirements look solid",
        }),
      );
      assertNoCard(revApprove, "approve requirements");
      const approvePrompt = await waitForPrompt("I approved requirements.md.", label);
      const [, widgetAfterApprove] = await call("GET", "/api/project/demo/specs/widget");
      rec("approve requirements", {
        results: revApprove.results,
        approvedBy: widgetAfterApprove.data.approvals.requirements.by,
        specChatPrompt: approvePrompt.slice(approvePrompt.indexOf("I approved requirements.md.")),
      });

      // Undo the manager's approval via the manager spec-actions undo endpoint!
      const [, rawActions] = await call("GET", "/api/assistant/managers/demo/spec-actions");
      const approveRow = rawActions.data.actions.find((a) => a.action === "approve" && a.specSlug === "widget" && a.phase === "requirements" && a.undoneAt === null);
      assert.ok(approveRow, "approve history row exists");
      await resetFixtureApi();
      const [undoStatus, undoBody] = await call("POST", `/api/assistant/managers/demo/spec-actions/${approveRow.id}/undo`, {});
      const undoPrompt = await waitForPrompt("The user took back the manager's approval of specs/widget/requirements.md", label);
      const statusAfterUndo = await runChat("demo", mgr, sessionLine("manager_spec_status", { slug: "widget" }));
      rec("undo manager approval", {
        status: undoStatus,
        body: undoBody,
        specChatPrompt: undoPrompt.slice(undoPrompt.indexOf("The user took back the manager's approval")),
        statusAfterUndo: statusAfterUndo.results,
      });

      // Re-approve requirements, open a drawing via spec_open_design, and approve drawing + design + tasks.
      const reApprove = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "widget",
          phase: "requirements",
          decision: "approve",
          reason: "Re-approved after review",
        }),
      );
      assertNoCard(reApprove, "re-approve requirements");

      // Have specChat open the drawing (`spec_open_design`).
      const openDraw = await runChat("demo", specChat, `SPEC: drawing {}`);
      assert.ok(openDraw.results.some((r) => r.includes("designs/widget-screens/")), JSON.stringify(openDraw.results));

      // Approve drawing via manager_spec_review, then patch design.md suite command and approve design & tasks.
      const drawStatusBefore = await runChat("demo", mgr, sessionLine("manager_spec_status", { slug: "widget" }));
      const drawApprove = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "widget",
          phase: "drawing",
          decision: "approve",
          reason: "Drawing matches requirements",
        }),
      );
      const designPath = `${demoDir}/specs/widget/design.md`;
      writeFileSync(designPath, readFileSync(designPath, "utf8").replace("suite: bun test", "suite: printf widget-suite"));
      const approveDesign = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "widget",
          phase: "design",
          decision: "approve",
          reason: "Design looks good",
        }),
      );
      const tasksPath = `${demoDir}/specs/widget/tasks.md`;
      writeFileSync(
        tasksPath,
        "# Tasks\n\n- [ ] 1. First step\n  - _Requirements: 1.1_\n  - _Files: a.txt_\n  - _Test: none_\n- [ ] 2. Second step\n  - _Requirements: 1.1_\n  - _Deps: 1_\n  - _Files: b.txt_\n  - _Test: none_\n",
      );
      const approveTasks = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "widget",
          phase: "tasks",
          decision: "approve",
          reason: "Task breakdown is clean",
        }),
      );
      // ppm/39 (docs/deviations.md, improve): Rust reports the drawing as waiting for review; TS reports nothing waiting.
      const drawStatusAsTs = drawStatusBefore.results.map((r) => {
        if (label !== "rust" || !r.includes('"waitingForReview"')) return r;
        assert.ok(r.includes('"waitingForReview": "drawing"'), r);
        return r.replace(/"waitingForReview": "drawing",\n\s*"file": "designs\/[^"]+\/",/, '"waitingForReview": null,');
      });
      rec("drawing + design + tasks approvals", {
        drawStatusBefore: drawStatusAsTs,
        drawApprove: drawApprove.results,
        approveDesign: approveDesign.results,
        approveTasks: approveTasks.results,
      });

      // 6b. Drawing hash parity: >50 MiB asset approves cleanly; failed walk (>32 nested dirs) returns 403 error, NOT 409 "The drawing has no files yet.".
      const bigChat = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Big Draw Driver" }))[1].data.id;
      const deepChat = (await call("POST", "/api/project/demo/chat/sessions", { providerId: "claude", title: "Deep Draw Driver" }))[1].data.id;
      assert.equal((await call("POST", "/api/project/demo/specs", { title: "Big Drawing", sessionId: bigChat }))[0], 201);
      assert.equal((await call("POST", "/api/project/demo/specs", { title: "Deep Drawing", sessionId: deepChat }))[0], 201);
      for (const slug of ["big-drawing", "deep-drawing"]) {
        const p = `${demoDir}/specs/${slug}/requirements.md`;
        writeFileSync(p, `${readFileSync(p, "utf8").replace("UI: no", "UI: yes")}\n`);
      }
      const openBig = await runChat("demo", bigChat, "SPEC: drawing {}");
      assert.ok(openBig.results.some((r) => r.includes("designs/big-drawing-screens/")), JSON.stringify(openBig.results));
      const openDeep = await runChat("demo", deepChat, "SPEC: drawing {}");
      assert.ok(openDeep.results.some((r) => r.includes("designs/deep-drawing-screens/")), JSON.stringify(openDeep.results));
      // Replace index.html with a single 51 MiB binary asset in big-drawing-screens.
      const bigAssetPath = `${demoDir}/designs/big-drawing-screens/big.bin`;
      rmSync(`${demoDir}/designs/big-drawing-screens/index.html`, { force: true });
      writeFileSync(bigAssetPath, Buffer.alloc(51 * 1024 * 1024, 0x5a));
      const bigApprove = await runChat(
        "demo",
        mgr,
        [
          sessionLine("manager_spec_review", {
            slug: "big-drawing",
            phase: "drawing",
            decision: "approve",
            reason: "Approve 51 MiB drawing asset",
          }),
          sessionLine("manager_spec_status", { slug: "big-drawing" }),
        ].join("\n"),
      );
      rmSync(bigAssetPath, { force: true });
      // Nest >32 directories inside deep-drawing-screens to trigger a walk failure.
      let deepDir = `${demoDir}/designs/deep-drawing-screens`;
      for (let i = 0; i < 34; i++) deepDir += `/d${i}`;
      mkdirSync(deepDir, { recursive: true });
      writeFileSync(`${deepDir}/leaf.html`, "<p>deep</p>");
      const [deepRestStatus, deepRestBody] = await call(
        "POST",
        "/api/project/demo/specs/deep-drawing/approve/drawing",
        {},
      );
      const deepMcp = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "deep-drawing",
          phase: "drawing",
          decision: "approve",
          reason: "Try approving failed-walk drawing",
        }),
      );
      rmSync(`${demoDir}/designs/deep-drawing-screens/d0`, { recursive: true, force: true });
      rec("drawing hash >50MiB asset and failed-walk parity", {
        bigApprove: bigApprove.results,
        deepRest: [deepRestStatus, deepRestBody],
        deepMcp: deepMcp.results,
      });

      // Own spec: status + leave_to_user. TS refuses approve/request_changes on a spec the manager drives;
      // ppm-rs allows them (ppm/39, docs/deviations.md, improve; unit tests in specs/manager_review_tests.rs),
      // so only the steps both agree on are paired here.
      assert.equal((await call("POST", "/api/project/demo/specs", { title: "Own Spec", sessionId: mgr }))[0], 201);
      const ownTurn = await runChat(
        "demo",
        mgr,
        [
          sessionLine("manager_spec_status", { slug: "own-spec" }),
          sessionLine("manager_spec_review", { slug: "own-spec", phase: "requirements", decision: "leave_to_user", reason: "Product choice" }),
        ].join("\n"),
      );
      assertNoCard(ownTurn, "own spec review checks");
      const ownAsTs = ownTurn.results.map((r) =>
        label === "rust"
          ? r.replace(
              "You drive this spec yourself. You may still review its documents and drawing; the user can take an approval back.",
              "You drive this spec yourself: its documents are the user's to review.",
            )
          : r,
      );
      rec("own-spec status + leave_to_user", ownAsTs);

      // Held non-own spec (`widget-2` driven by `specChat3`) left to user -> triggers `spec_review` feed item!
      await resetFixtureApi();
      assert.equal((await call("POST", "/api/project/demo/specs/widget-2/submit/requirements", {}))[0], 200);
      await waitForPrompt("specs/widget-2", label);
      await waitManagerIdle();
      const leftTurn = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_review", {
          slug: "widget-2",
          phase: "requirements",
          decision: "leave_to_user",
          reason: "Needs user product call",
        }),
      );
      assertNoCard(leftTurn, "leave_to_user on held spec");
      let leftNotice = null;
      for (let i = 0; i < 40; i++) {
        const [, feed] = await call("GET", "/api/notifications/feed?limit=10");
        const rows = feed?.data?.rows ?? [];
        const found = rows.find((x) => x.title === "Spec waiting for your approval" && x.sessionId === specChat3);
        if (found) {
          leftNotice = { kind: found.kind, title: found.title, body: found.body };
          break;
        }
        await Bun.sleep(50);
      }
      rec("leave_to_user settles hold into spec_review feed", { results: leftTurn.results, notice: leftNotice });

      // 7. manager_spec_task (reset not-started refusal, run, start + reset running warning) &
      //    manager_spec_run (check_suite preview + confirm, run_all preview + confirm, stop empty refusal).
      const taskResetEarly = await runChat(
        "demo",
        mgr,
        [
          sessionLine("manager_spec_task", { slug: "widget", task: "99", action: "run", reason: "Unknown task" }),
          sessionLine("manager_spec_task", { slug: "widget", task: "1", action: "reset", reason: "Not started yet" }),
          sessionLine("manager_spec_task", { slug: "widget", task: "1", action: "run", reason: "Start first task" }),
        ].join("\n"),
      );
      assertNoCard(taskResetEarly, "task run/refusals");
      // Start task 1 in spec state so reset warns accurately about running task & chat.
      assert.equal((await call("POST", "/api/project/demo/specs/widget/tasks/1/start", { sessionId: specChat }))[0], 200);
      const taskAndRun = await runChat(
        "demo",
        mgr,
        [
          sessionLine("manager_spec_task", { slug: "widget", task: "1", action: "reset", reason: "Reset running task" }),
          sessionLine("manager_spec_run", { slug: "widget", action: "stop", reason: "No run active" }),
          sessionLine("manager_spec_run", { slug: "widget", action: "check_suite", reason: "Preview suite" }),
          sessionLine("manager_spec_run", { slug: "widget", action: "check_suite", confirm: true, reason: "Run suite" }),
          sessionLine("manager_spec_run", { slug: "widget", action: "run_all", reason: "Preview run all" }),
          sessionLine("manager_spec_run", { slug: "widget", action: "run_all", confirm: true, reason: "Start run all" }),
        ].join("\n"),
      );
      assertNoCard(taskAndRun, "task reset + run preview/confirm");
      rec("task + run tools", { early: taskResetEarly.results, taskAndRun: taskAndRun.results });

      // 8. Revoke right via PATCH approves=false -> status reflects revoked, next action asks card again.
      assert.equal((await call("PATCH", "/api/assistant/managers/demo", { approves: false }))[0], 200);
      const afterRevokeStatus = await runChat("demo", mgr, sessionLine("manager_spec_status", { slug: "widget" }));
      assertNoCard(afterRevokeStatus, "status after revoke");
      const afterRevokeDenied = await runChat(
        "demo",
        mgr,
        sessionLine("manager_spec_setup", { action: "checks", slug: "widget", checks: "thorough", reason: "Ask again" }),
        () => false,
      );
      rec("revoke re-arms grant card", {
        status: afterRevokeStatus.results,
        cards: afterRevokeDenied.cards,
        results: afterRevokeDenied.results,
        actions: await specActions(),
      });

      // 9. Vault secret scrubber refuses manager_spec_* calls carrying a read vault secret.
      const PW_SECURE = "MgrSpecVaultPass!2026";
      const SECRET = "MGRSPEC-TOP-SECRET-7788";
      assert.equal((await call("POST", "/api/vault/tiers/secure/enable", { password: PW_SECURE }))[0], 200);
      const [secStatus, sec] = await call("POST", "/api/vault/items", {
        name: "LockedSpecSecret",
        tier: "secure",
        kind: "other",
        value: SECRET,
        password: PW_SECURE,
      });
      assert.equal(secStatus, 200, JSON.stringify(sec));
      const ws = new WebSocket(
        `ws://127.0.0.1:${port}/ws/project/demo/chat/${mgr}?providerId=claude&token=${encodeURIComponent(token)}`,
      );
      const scrubResults = [];
      let sent = false;
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error(`${label}: vault scrub turn timed out`)), 40_000);
          ws.onmessage = async (e) => {
            const f = JSON.parse(e.data);
            if (f.type === "session_state" && !sent) {
              sent = true;
              ws.send(JSON.stringify({
                type: "message",
                content: [
                  sessionLine("vault_read", { items: [sec.data.id], purpose: "Check manager_spec scrub" }),
                  sessionLine("manager_spec_status", { slug: SECRET }),
                ].join("\n"),
                permissionMode: "bypassPermissions",
                clientMessageId: crypto.randomUUID(),
              }));
            }
            if (f.type === "approval_request" && f.tool === "ppm:vault") {
              const [ansStatus] = await call("POST", `/api/vault/cards/${f.requestId}`, {
                approved: true,
                itemIds: [sec.data.id],
                mode: "once",
                password: PW_SECURE,
              });
              assert.equal(ansStatus, 200);
            }
            if (f.type === "tool_result") scrubResults.push(toolText(f.output));
            if (f.type === "done") {
              clearTimeout(timer);
              resolve();
            }
          };
        });
      } finally {
        ws.close();
      }
      rec("vault secret scrubbed on manager_spec_*", {
        readOk: scrubResults[0]?.includes(SECRET) ?? false,
        leakedRefused: scrubResults[1] ?? "",
      });
    } finally {
      globalWs.close();
    }
    return kit.log;
  },
  {
    scrub: (text, label) =>
      text
        .replaceAll(`mgr-specs-${label}`, "mgr-specs-SIDE")
        .replace(/- \d\d:\d\d · /g, "- HH:MM · "),
  },
);
