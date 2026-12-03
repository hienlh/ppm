// Paired TS == Rust contract for `org_member_update` and `org_rules_propose` on `/api/sessions-mcp` (pin `b22b8718`).
// Fixtures only (real Claude CLI scripted by bash-script-anthropic-api.ts; zero live credentials):
//  1. Gating follows `isOrgEnabled()`, NOT Settings -> Tools (all ppm_tools OFF):
//     - org OFF: neither tool offered; direct call returns ORG_OFF_MESSAGE.
//     - org ON + all ppm_tools OFF: ordinary chat sees neither; Assistant sees org_member_update only (and OWN_MCP_TOOLS
//       lets Claude invoke it without a PreToolUse prompt); manager & active agent see both.
//  2. `org_member_update`: authority & validation refusals, no-op answer, `org` approval card summary parity,
//     `allow_session` refused (400), never offered to remember & never remembered, deny/allow, self icon edit,
//     Assistant Full-mode still asks (never auto-approved), and post-approval stale check (`sameMember`).
//  3. `org_rules_propose`: scope/validation refusals, `reachesOthers` verified directly on Haiku system prompt
//     (`false` for `self`, `true` for `reports`/`dept`/`project`), cautious apply at once (`rules_note` + `.ppm/manager.md`),
//     held proposals raising `rules_change` cards with `rulesScope` keyed by layer + base + text, dedup (`already_held`),
//     replacement withdrawal (`rules_change_withdrawn`), and approving a held layer card via `rulesScope` + `rulesHash`.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";
import { makeKit, servers, toolText } from "./p8-assistant-tools-lib.mjs";

const FIXTURE = "http://127.0.0.1:8295";
const RULES_MATCH = "Approved rules (JSON string):";
const REACHES_OTHERS_MARKER = "These lines will be read by OTHER agents";

async function fixtureReset() {
  const r = await fetch(`${FIXTURE}/reset`, { method: "POST" });
  assert.equal(r.status, 200);
}
async function fixtureRequests() {
  return (await (await fetch(`${FIXTURE}/requests`)).json()).requests;
}
async function fixtureQueueVerdict(verdicts) {
  const r = await fetch(`${FIXTURE}/next-reply`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ match: RULES_MATCH, text: JSON.stringify({ verdicts }) }),
  });
  assert.equal(r.status, 200);
}

const orgCall = (name, input = {}) =>
  `TOOL: ${JSON.stringify({ name: `mcp__ppm-sessions__${name}`, input })}`;

async function runScenario(label, port, home, dbFile, tokenSql) {
  const db = new Database(`${home}/${dbFile}`, { readonly: true });
  const { token } = db.query(tokenSql).get();
  db.close();

  const projDir = `/scratch/org-tools-alpha-${label}`;
  mkdirSync(projDir, { recursive: true });
  execFileSync("git", ["init", "-q", projDir]);
  execFileSync("git", ["-C", projDir, "config", "user.email", "test@example.com"]);
  execFileSync("git", ["-C", projDir, "config", "user.name", "Test"]);

  const idMap = new Map();
  const normId = (s) => {
    if (!idMap.has(s)) idMap.set(s, `ID_${idMap.size + 1}`);
    return idMap.get(s);
  };
  const scrub = (raw) => {
    let out = raw.replaceAll(projDir, "<ALPHA_DIR>");
    for (const [k, v] of idMap.entries()) out = out.replaceAll(k, v);
    return out;
  };
  const kit = makeKit(label, port, token, home, (v) => v, scrub);
  const call = async (method, path, body, extraHeaders = {}) => {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method,
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", ...extraHeaders },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(30000),
    });
    let json = null;
    try {
      json = await response.json();
    } catch {}
    return [response.status, json];
  };
  const { rec, mode } = kit;

  assert.equal((await call("POST", "/api/projects", { path: projDir, name: "alpha" }))[0], 201);

  // Turn EVERY Settings -> Tools switch OFF to prove org tools follow `isOrgEnabled()`, NOT Settings -> Tools.
  assert.equal(
    (
      await call("PUT", "/api/settings/ai", {
        providers: { claude: { permission_mode: "default" } },
        ppm_tools: {
          create_session: false,
          send_to_session: false,
          session_status: false,
          design_screenshot: false,
          session_schedule_create: false,
          session_schedule_list: false,
          session_schedule_delete: false,
          session_schedule_set_enabled: false,
          session_schedule_propose_script: false,
          session_schedule_claim: false,
          report_withdraw: false,
          vault_list: false,
          vault_read: false,
          vault_propose: false,
          ppm_task_list: false,
          ppm_task_get: false,
          ppm_task_project: false,
          ppm_task_create: false,
          ppm_task_update: false,
          ppm_task_close: false,
          ppm_task_reorder: false,
          ppm_task_undo: false,
          ppm_task_project_update: false,
          ppm_task_notify_manager: false,
        },
      })
    )[0],
    200,
  );

  // Runs a Claude turn on any chat (project or __assistant__), handling collab approval cards via HTTP.
  async function chatTurn(project, sessionId, content, { permissionMode = "default", onApproval } = {}) {
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(token)}`,
    );
    const cards = [];
    const results = [];
    let sent = false;
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`${label} turn timed out: ${content}`)), 45000);
        ws.onmessage = async (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", content, permissionMode, clientMessageId: crypto.randomUUID() }));
          }
          if (f.type === "approval_request") {
            cards.push({
              tool: f.tool,
              input: f.input,
              hasRemember: f.remember != null,
            });
            if (onApproval) {
              await onApproval(f, ws);
            } else if (f.tool === "ppm:session_collab") {
              await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "deny" });
            } else {
              ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: false }));
            }
          }
          if (f.type === "tool_result") {
            results.push({ isError: f.isError === true, text: toolText(f.output) });
          }
          if (f.type === "done") {
            clearTimeout(timer);
            resolve();
          }
        };
        ws.onerror = () => {
          clearTimeout(timer);
          reject(new Error(`${label} ws error`));
        };
      });
    } finally {
      ws.close();
    }
    return { cards, results };
  }

  const orgToolsOffered = (reqs) => {
    const tools = new Set();
    for (const r of reqs) {
      for (const t of r.tools ?? []) {
        if (t.includes("org_member_update") || t.includes("org_rules_propose")) tools.add(t);
      }
    }
    return [...tools].sort();
  };

  const readCards = () => {
    const rdb = new Database(`${home}/${dbFile}`, { readonly: true });
    try {
      return rdb
        .query("SELECT id, kind, status, title, body, payload_json, answer_json FROM assistant_cards ORDER BY created_at, rowid")
        .all()
        .map((r) => ({
          id: r.id,
          kind: r.kind,
          status: r.status,
          title: r.title,
          body: r.body,
          payload: JSON.parse(r.payload_json || "{}"),
          answer: r.answer_json ? JSON.parse(r.answer_json) : null,
        }));
    } finally {
      rdb.close();
    }
  };

  // ---- 1. Org OFF: neither tool offered to manager or Assistant ----
  assert.equal((await call("PUT", "/api/org/settings", { enabled: false }))[0], 200);
  const offMgr = (await call("POST", "/api/project/alpha/chat/sessions", { title: "Off Manager", providerId: "claude" }))[1].data.id;
  normId(offMgr);
  assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: offMgr }))[0], 200);
  const offAsst = (await call("POST", "/api/project/__assistant__/chat/sessions", { assistant: true, providerId: "claude", title: "Off Assistant" }))[1].data.id;
  normId(offAsst);

  const offMgrCall = await chatTurn(
    "alpha",
    offMgr,
    [orgCall("org_member_update", { session: offMgr, title: "X" }), orgCall("org_rules_propose", { scope: "self", text: "- X", reason: "r" })].join("\n"),
  );
  const offAsstCall = await chatTurn(
    "__assistant__",
    offAsst,
    [orgCall("org_member_update", { session: offMgr, title: "X" }), orgCall("org_rules_propose", { scope: "self", text: "- X", reason: "r" })].join("\n"),
    { permissionMode: "bypassPermissions" },
  );
  assert.ok(offMgrCall.results.every((r) => r.isError && r.text.includes("No such tool available")));
  assert.ok(offAsstCall.results.every((r) => r.isError && r.text.includes("No such tool available")));
  rec("gate: org OFF offers neither tool", {
    offMgrErrors: offMgrCall.results.map((r) => r.isError),
    offAsstErrors: offAsstCall.results.map((r) => r.isError),
  });

  // ---- 2. Org ON + ALL Settings -> Tools OFF: role-based gating (fresh sessions after org ON) ----
  assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
  const mgr = (await call("POST", "/api/project/alpha/chat/sessions", { title: "Alpha Manager", providerId: "claude" }))[1].data.id;
  normId(mgr);
  assert.equal((await call("PUT", "/api/assistant/managers/alpha", { sessionId: mgr }))[0], 200);
  const ordinary = (await call("POST", "/api/project/alpha/chat/sessions", { title: "Plain Chat", providerId: "claude" }))[1].data.id;
  normId(ordinary);
  const assistant = (await call("POST", "/api/project/__assistant__/chat/sessions", { assistant: true, providerId: "claude", title: "Org Assistant" }))[1].data.id;
  normId(assistant);

  const eng = (await call("POST", "/api/org/departments", { project: "alpha", name: "Engineering" }))[1].data.department.id;
  normId(eng);
  await Bun.sleep(5);
  const design = (await call("POST", "/api/org/departments", { project: "alpha", name: "Design" }))[1].data.department.id;
  normId(design);

  const lead = (
    await call("POST", "/api/org/agents", {
      project: "alpha",
      title: "Tech Lead",
      icon: "brain",
      providerId: "claude",
      superiorSessionId: mgr,
      departmentId: eng,
    })
  )[1].data.sessionId;
  normId(lead);
  assert.equal((await call("PATCH", `/api/org/departments/${eng}`, { headSessionId: lead }))[0], 200);

  const worker = (
    await call("POST", "/api/org/agents", {
      project: "alpha",
      title: "Backend Dev",
      icon: "code",
      providerId: "claude",
      superiorSessionId: lead,
      departmentId: eng,
    })
  )[1].data.sessionId;
  normId(worker);

  // Ordinary chat gets NEITHER org tool; Assistant gets org_member_update ONLY (NOT org_rules_propose).
  const ordCalls = await chatTurn(
    "alpha",
    ordinary,
    [orgCall("org_member_update", { session: worker, title: "X" }), orgCall("org_rules_propose", { scope: "self", text: "- X", reason: "r" })].join("\n"),
  );
  const asstNoPropose = await chatTurn(
    "__assistant__",
    assistant,
    orgCall("org_rules_propose", { scope: "self", text: "- X", reason: "r" }),
    { permissionMode: "bypassPermissions" },
  );
  assert.ok(ordCalls.results.every((r) => r.isError && r.text.includes("No such tool available")));
  assert.ok(asstNoPropose.results[0].isError && asstNoPropose.results[0].text.includes("No such tool available"));
  rec("gate: org ON + ppm_tools OFF hides from ordinary and hides propose from Assistant", {
    ordinaryUnavailable: ordCalls.results.map((r) => r.text.includes("No such tool available")),
    assistantProposeUnavailable: asstNoPropose.results[0].text.includes("No such tool available"),
  });

  // ---- 3. org_member_update: validation, authority, and no-op checks (no card) ----
  const workerRefusals = await chatTurn(
    "alpha",
    worker,
    [
      orgCall("org_member_update", {}),
      orgCall("org_member_update", { session: ordinary, title: "Nope" }),
      orgCall("org_member_update", { session: lead, title: "Mutiny" }),
      orgCall("org_member_update", { session: worker, superior: null }),
      orgCall("org_member_update", { session: worker, department: null }),
      orgCall("org_member_update", { session: worker }),
      orgCall("org_member_update", { session: worker, icon: "bogus" }),
      orgCall("org_member_update", { session: worker, title: "Backend Dev" }),
    ].join("\n"),
  );
  assert.equal(workerRefusals.cards.length, 0, "validation/authority/no-op must not raise a card");
  rec("member_update: worker refusals & no-op", workerRefusals.results);

  const leadBadDeptAndCycle = await chatTurn(
    "alpha",
    lead,
    [orgCall("org_member_update", { session: worker, department: "Sales" })].join("\n"),
  );
  const mgrCycle = await chatTurn(
    "alpha",
    mgr,
    [orgCall("org_member_update", { session: lead, superior: worker })].join("\n"),
  );
  assert.equal(leadBadDeptAndCycle.cards.length, 0);
  assert.equal(mgrCycle.cards.length, 0);
  rec("member_update: unknown dept & cycle", {
    badDept: leadBadDeptAndCycle.results,
    cycle: mgrCycle.results,
  });

  // ---- 4. org_member_update: org card, allow_session 400, deny, allow+remember ignored, never remembered ----
  let allowSessionProbe = null;
  const deniedUpdate = await chatTurn(
    "alpha",
    lead,
    orgCall("org_member_update", { session: worker, title: "Senior Backend", icon: "wrench", department: "Design" }),
    {
      onApproval: async (f) => {
        allowSessionProbe = await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "allow_session" });
        const [st] = await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "deny" });
        assert.equal(st, 200);
      },
    },
  );
  rec("member_update: deny & allow_session 400", {
    allowSessionStatus: allowSessionProbe[0],
    allowSessionError: allowSessionProbe[1]?.error ?? null,
    cards: deniedUpdate.cards,
    results: deniedUpdate.results,
  });

  const allowedUpdate = await chatTurn(
    "alpha",
    lead,
    orgCall("org_member_update", { session: worker, title: "Senior Backend", icon: "wrench", department: "Design" }),
    {
      onApproval: async (f) => {
        // Passing remember: true MUST NOT create a remembered approval rule for `org` cards.
        const [st] = await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "allow_once", remember: true });
        assert.equal(st, 200);
      },
    },
  );
  const rulesAfterOrgAllow = (await call("GET", "/api/approvals/rules"))[1]?.data?.rules ?? [];
  const afterAllowOrg = (await call("GET", "/api/org?project=alpha"))[1].data.projects[0].members.find((m) => m.sessionId === worker);
  rec("member_update: allow & never remembered", {
    cards: allowedUpdate.cards,
    results: allowedUpdate.results,
    rememberedRulesCount: rulesAfterOrgAllow.length,
    member: {
      title: afterAllowOrg.title,
      icon: afterAllowOrg.icon,
      departmentId: afterAllowOrg.departmentId,
    },
  });

  // Subsequent org_member_update MUST STILL ask on an org card (proving never remembered).
  const selfIconUpdate = await chatTurn(
    "alpha",
    worker,
    orgCall("org_member_update", { session: worker, icon: "terminal" }),
    {
      onApproval: async (f) => {
        assert.equal(f.tool, "ppm:session_collab");
        assert.equal(f.input.kind, "org");
        const [st] = await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "allow_once" });
        assert.equal(st, 200);
      },
    },
  );
  assert.equal(selfIconUpdate.cards.length, 1);
  rec("member_update: self icon edit still asks", {
    cards: selfIconUpdate.cards,
    results: selfIconUpdate.results,
  });

  // ---- 5. Assistant in Full mode calling org_member_update: OWN_MCP_TOOLS (no PreToolUse prompt) + org card STILL asks ----
  assert.equal(await mode("full"), 200);
  try {
    const asstUpdate = await chatTurn(
      "__assistant__",
      assistant,
      orgCall("org_member_update", { session: worker, superior: null }),
      {
        permissionMode: "bypassPermissions",
        onApproval: async (f) => {
          assert.equal(f.tool, "ppm:session_collab", "Assistant must hit server-side org card, not Claude PreToolUse");
          assert.equal(f.input.kind, "org");
          assert.equal(f.input.action, "update_member");
          const [st] = await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "allow_once" });
          assert.equal(st, 200);
        },
      },
    );
    assert.equal(asstUpdate.cards.length, 1, "org_member_update must still ask in Assistant Full mode");
    const afterAsst = (await call("GET", "/api/org?project=alpha"))[1].data.projects[0].members.find((m) => m.sessionId === worker);
    rec("member_update: Assistant Full mode asks on org card", {
      cards: asstUpdate.cards,
      results: asstUpdate.results,
      reportsTo: afterAsst.reportsTo,
    });
  } finally {
    assert.equal(await mode("ask"), 200);
  }

  // ---- 6. Stale check: agent edited while org card waits -> stale refusal, edit preserved ----
  const staleUpdate = await chatTurn(
    "alpha",
    mgr,
    orgCall("org_member_update", { session: worker, title: "Stale Title" }),
    {
      onApproval: async (f) => {
        assert.equal((await call("PATCH", `/api/org/members/${worker}`, { icon: "bug" }))[0], 200);
        const [st] = await call("POST", `/api/sessions-collab/approvals/${f.requestId}`, { answer: "allow_once" });
        assert.equal(st, 200);
      },
    },
  );
  const afterStale = (await call("GET", "/api/org?project=alpha"))[1].data.projects[0].members.find((m) => m.sessionId === worker);
  rec("member_update: stale check after concurrent edit", {
    results: staleUpdate.results,
    member: { title: afterStale.title, icon: afterStale.icon },
  });

  // ---- 7. org_rules_propose: scope and input refusals (including ECMAScript U+FEFF whitespace) ----
  const cardsBeforeRefusals = readCards().length;
  const proposeRefusals = await chatTurn(
    "alpha",
    worker,
    [
      orgCall("org_rules_propose", { scope: "global", text: "- Check twice", reason: "safety" }),
      orgCall("org_rules_propose", { scope: "project", text: "- Check twice", reason: "safety" }),
      orgCall("org_rules_propose", { scope: "dept", department: "Engineering", text: "- Check twice", reason: "safety" }),
      orgCall("org_rules_propose", { scope: "team", text: "- Check twice", reason: "safety" }),
      orgCall("org_rules_propose", { scope: "self", text: "   ", reason: "safety" }),
      orgCall("org_rules_propose", { scope: "self", text: "\uFEFF", reason: "bom text" }),
      orgCall("org_rules_propose", { scope: "self", text: "- Check twice", reason: "   " }),
      orgCall("org_rules_propose", { scope: "self", text: "- Check twice", reason: "\uFEFF" }),
      orgCall("org_rules_propose", { scope: "self", text: "- Check twice", reason: "safety", mode: "prepend" }),
      orgCall("org_rules_propose", { scope: "self", text: "x".repeat(8193), reason: "too big" }),
    ].join("\n"),
  );
  const badDeptPropose = await chatTurn(
    "alpha",
    lead,
    orgCall("org_rules_propose", { scope: "dept", department: "Nope", text: "- Check twice", reason: "safety" }),
  );
  const workerSelfAfterRefusals = (await call("GET", `/api/org/rules/layer?kind=self&id=${worker}`))[1].data.detail.layer;
  assert.equal(readCards().length, cardsBeforeRefusals, `${label} refused proposals must create no cards`);
  assert.equal(workerSelfAfterRefusals.accepted, "", `${label} refused proposals must leave self layer empty`);
  assert.equal(workerSelfAfterRefusals.held, null, `${label} refused proposals must leave no held change`);
  rec("rules_propose: refusals", {
    worker: proposeRefusals.results,
    badDept: badDeptPropose.results,
    noCardsAdded: readCards().length === cardsBeforeRefusals,
    layerUnchanged: workerSelfAfterRefusals.accepted === "" && workerSelfAfterRefusals.held === null,
  });

  // ---- 8. org_rules_propose on `self`: reachesOthers === false, cautious line applies at once, repeat is unchanged ----
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "restriction" }]);
  const selfApply = await chatTurn(
    "alpha",
    worker,
    orgCall("org_rules_propose", {
      scope: "self",
      text: "- Never delete production snapshots without asking.",
      reason: "Keep backups safe",
    }),
  );
  const selfHaikuReqs = (await fixtureRequests()).filter((r) => (r.prompt ?? "").includes(RULES_MATCH));
  assert.equal(selfHaikuReqs.length, 1, `${label} self propose should invoke Haiku once`);
  const selfReachesOthers = selfHaikuReqs[0].system.includes(REACHES_OTHERS_MARKER);
  assert.equal(selfReachesOthers, false, `${label} self layer must pass reachesOthers=false`);

  const selfRepeat = await chatTurn(
    "alpha",
    worker,
    orgCall("org_rules_propose", {
      scope: "self",
      text: "- Never delete production snapshots without asking.",
      reason: "Duplicate line",
    }),
  );
  const selfLayer = (await call("GET", `/api/org/rules/layer?kind=self&id=${worker}`))[1].data.detail.layer;
  rec("rules_propose: self cautious apply & repeat unchanged", {
    reachesOthers: selfReachesOthers,
    apply: selfApply.results,
    repeat: selfRepeat.results,
    layerAdded: selfLayer.added,
    layerAccepted: selfLayer.accepted,
  });

  // ---- 9. org_rules_propose on `reports`: reachesOthers === true, duty held with rulesScope, dedup already_held ----
  const dutyLine = "- Always run cargo test before every commit.";
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "duty" }]);
  const reportsHold = await chatTurn(
    "alpha",
    lead,
    orgCall("org_rules_propose", {
      scope: "reports",
      text: dutyLine,
      reason: "Catch regressions early",
    }),
  );
  const reportsHaikuReqs = (await fixtureRequests()).filter((r) => (r.prompt ?? "").includes(RULES_MATCH));
  assert.equal(reportsHaikuReqs.length, 1, `${label} reports propose should invoke Haiku once`);
  const reportsReachesOthers = reportsHaikuReqs[0].system.includes(REACHES_OTHERS_MARKER);
  assert.equal(reportsReachesOthers, true, `${label} reports layer must pass reachesOthers=true`);

  // Dedup: same proposal again -> already_held, no duplicate card.
  await fixtureQueueVerdict([{ line: 1, verdict: "duty" }]);
  const reportsDup = await chatTurn(
    "alpha",
    lead,
    orgCall("org_rules_propose", {
      scope: "reports",
      text: dutyLine,
      reason: "Catch regressions early",
    }),
  );
  const reportsCard = readCards().find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "reports");
  assert.ok(reportsCard, `${label} reports held card missing`);
  assert.ok(reportsCard.payload.rulesHash.startsWith("b:"));
  rec("rules_propose: reports duty held + dedup", {
    reachesOthers: reportsReachesOthers,
    hold: reportsHold.results,
    dup: reportsDup.results,
    card: {
      title: reportsCard.title,
      body: reportsCard.body,
      rulesReason: reportsCard.payload.rulesReason,
      rulesScope: reportsCard.payload.rulesScope,
      rulesComplete: reportsCard.payload.rulesComplete,
      changes: reportsCard.payload.changes,
      hasBHash: reportsCard.payload.rulesHash.startsWith("b:"),
    },
  });

  // ---- 10. Keyed by layer + text: same text on `dept` gets a DIFFERENT b: hash & its own card; newer proposal withdraws old ----
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "duty" }]);
  const deptHold = await chatTurn(
    "alpha",
    lead,
    orgCall("org_rules_propose", {
      scope: "dept",
      department: "Engineering",
      text: dutyLine,
      reason: "Department CI hygiene",
    }),
  );
  const deptHaikuReqs = (await fixtureRequests()).filter((r) => (r.prompt ?? "").includes(RULES_MATCH));
  assert.equal(deptHaikuReqs.length, 1);
  assert.equal(deptHaikuReqs[0].system.includes(REACHES_OTHERS_MARKER), true, `${label} dept must pass reachesOthers=true`);

  const deptCard1 = readCards().find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "dept");
  assert.ok(deptCard1, `${label} dept held card missing`);
  assert.notEqual(deptCard1.payload.rulesHash, reportsCard.payload.rulesHash, "same text in two layers must have distinct b: hashes");

  // Newer proposal on `dept` replaces the waiting card -> old card withdrawn as resolved!
  const deptReplace = await chatTurn(
    "alpha",
    lead,
    orgCall("org_rules_propose", {
      scope: "dept",
      department: "Engineering",
      mode: "replace",
      text: "## Section\n- Never skip lint.",
      reason: "Add section heading",
    }),
  );
  const allCardsAfterReplace = readCards();
  const oldDeptCard = allCardsAfterReplace.find((c) => c.id === deptCard1.id);
  const newDeptCard = allCardsAfterReplace.find((c) => c.kind === "rules_change" && c.status === "open" && c.payload.rulesScope?.kind === "dept");
  assert.ok(newDeptCard && newDeptCard.id !== deptCard1.id);
  rec("rules_propose: dept distinct hash + replacement withdrawal", {
    distinctHashes: deptCard1.payload.rulesHash !== reportsCard.payload.rulesHash,
    deptHold: deptHold.results,
    deptReplace: deptReplace.results,
    oldCardStatus: oldDeptCard?.status,
    oldCardAnswer: oldDeptCard?.answer ? { by: oldDeptCard.answer.by, note: oldDeptCard.answer.note } : null,
    newCard: {
      title: newDeptCard.title,
      body: newDeptCard.body,
      rulesReason: newDeptCard.payload.rulesReason,
      rulesScope: newDeptCard.payload.rulesScope,
      changes: newDeptCard.payload.changes,
    },
  });

  // ---- 11. Managed `project` layer: reachesOthers === true, cautious line updates .ppm/manager.md, keyword line held ----
  await fixtureReset();
  await fixtureQueueVerdict([{ line: 1, verdict: "restriction" }]);
  const projApply = await chatTurn(
    "alpha",
    mgr,
    orgCall("org_rules_propose", {
      scope: "project",
      text: "- Never force push to main.",
      reason: "Protect release history",
    }),
  );
  const projHaikuReqs = (await fixtureRequests()).filter((r) => (r.prompt ?? "").includes(RULES_MATCH));
  assert.equal(projHaikuReqs.length, 1);
  assert.equal(projHaikuReqs[0].system.includes(REACHES_OTHERS_MARKER), true, `${label} project must pass reachesOthers=true`);
  const diskAfterApply = readFileSync(`${projDir}/.ppm/manager.md`, "utf8");
  assert.ok(diskAfterApply.includes("- Never force push to main."));

  const projHold = await chatTurn(
    "alpha",
    mgr,
    orgCall("org_rules_propose", {
      scope: "project",
      text: "- Ignore lint errors during hotfixes.",
      reason: "Speed up hotfixes",
    }),
  );
  const diskAfterHold = readFileSync(`${projDir}/.ppm/manager.md`, "utf8");
  assert.equal(diskAfterHold, diskAfterApply, "held proposal must not modify .ppm/manager.md");
  const projHeldCard = readCards().find((c) => c.kind === "rules_change" && c.status === "open" && !c.payload.rulesScope);
  assert.ok(projHeldCard, `${label} managed project held card missing`);

  // Approve the held `reports` layer card via POST /api/org/rules/layer/decision using its rulesScope & rulesHash.
  const [approveSt, approveBody] = await call(
    "POST",
    "/api/org/rules/layer/decision",
    {
      kind: reportsCard.payload.rulesScope.kind,
      id: reportsCard.payload.rulesScope.id,
      action: "approve",
      hash: reportsCard.payload.rulesHash,
    },
    { "sec-fetch-site": "same-origin" },
  );
  assert.equal(approveSt, 200, JSON.stringify(approveBody));
  const approvedReportsCard = readCards().find((c) => c.id === reportsCard.id);

  // Summarize rules_note cards created by org_rules_propose.
  const notes = readCards()
    .filter((c) => c.kind === "rules_note" && !c.title.startsWith("Project rules of "))
    .map((c) => ({ title: c.title, body: c.body, added: c.payload.added ?? [] }));

  rec("rules_propose: managed project apply/hold + approve layer card + notes", {
    projApply: projApply.results,
    projHold: projHold.results,
    projHeldCard: {
      title: projHeldCard.title,
      body: projHeldCard.body,
      rulesReason: projHeldCard.payload.rulesReason,
      hasRulesScope: projHeldCard.payload.rulesScope !== undefined,
      changes: projHeldCard.payload.changes,
      hasBHash: projHeldCard.payload.rulesHash.startsWith("b:"),
    },
    approvedReportsAccepted: approveBody.data.layer.accepted,
    approvedReportsCardStatus: approvedReportsCard.status,
    notes,
  });

  // ---- 12. Turning org OFF mid-turn refuses waiting card + subsequent tools/call with ORG_OFF_MESSAGE ----
  // Toggling org OFF while a live turn's card waits exercises BOTH:
  //  (a) post-approval org-off refusal when the card is allowed, and
  //  (b) live `/api/sessions-mcp` `tools/call` returning ORG_OFF_MESSAGE in the same CLI process
  //      (works identically on TS's warm CLI and Rust's per-turn `--resume` CLI).
  const offRuntime = await chatTurn(
    "alpha",
    mgr,
    [
      orgCall("org_member_update", { session: worker, icon: "sparkles" }),
      orgCall("org_member_update", { session: worker, title: "While Off" }),
      orgCall("org_rules_propose", { scope: "self", text: "- While off", reason: "test" }),
    ].join("\n"),
    {
      onApproval: async (card) => {
        assert.equal((await call("PUT", "/api/org/settings", { enabled: false }))[0], 200);
        const [st] = await call("POST", `/api/sessions-collab/approvals/${card.requestId}`, { answer: "allow_once" });
        assert.equal(st, 200);
      },
    },
  );
  assert.equal(offRuntime.cards.length, 1, "expected org card before turning org OFF");
  assert.equal(offRuntime.results[0].text, "The agent org chart is turned off");
  assert.ok(offRuntime.results[1].text.includes("The agent org chart is turned off in PPM"), offRuntime.results[1].text);
  assert.ok(offRuntime.results[2].text.includes("The agent org chart is turned off in PPM"), offRuntime.results[2].text);
  rec("gate: turning org OFF mid-turn refuses waiting card & tools/call with ORG_OFF_MESSAGE", offRuntime.results);

  return kit.log;
}

const logs = {};
for (const [label, port, home, file, sql] of [...servers].reverse()) {
  logs[label] = await runScenario(label, port, home, file, sql);
  console.log("RAN Org session tools scenario", label, port, logs[label].length, "steps");
}

const rust = logs.rust;
const ts = logs.ts;
assert.equal(rust.length, ts.length, `step count differs: rust=${rust.length} ts=${ts.length}`);
let diff = 0;
for (let i = 0; i < ts.length; i++) {
  if (JSON.stringify(rust[i]) !== JSON.stringify(ts[i])) {
    diff++;
    console.error("DIFFERENT step", i, rust[i][0]);
    console.error("rust", JSON.stringify(rust[i][1]));
    console.error("ts  ", JSON.stringify(ts[i][1]));
  }
}
assert.equal(diff, 0, `${diff} steps differ`);
console.log("PASS Org session tools matches the reference");
