// Paired TS-vs-Rust contract for P8 "Digest and chat lifecycle":
//   Boot 0: seed opted-in (alpha idle, beta busy across restart, delta busy then released) and opted-out (gamma)
//           managers, tasks (waiting + snoozed), yesterday's journal Suggestions, voice learned words;
//           run paired chat lifecycle scenarios (priorities now/later, card & approval data, cancel, turn events
//           in connected WS and headless REST chats);
//           hold beta & delta turns and arm the real scheduled digest timer -> verify server itself marks
//           alpha taken (idle), leaves beta & delta un-taken (queued), then release delta -> server marks delta
//           taken via on_turn_bound while beta remains un-taken (ZERO manual edits to `taken`).
//   Boot 1 (SIGTERM restart mid-collection): un-taken beta is redelivered ONCE (redelivered[beta]=true) and
//           marked taken on start; already-taken alpha & delta are NOT redelivered. Seed alpha's answer and
//           move deadline into the past (without touching `taken`).
//   Boot 2 (SIGTERM restart past deadline): final digest card assembled identically on TS and Rust AND its
//           wake transitions to `delivered` within bounded polling on both sides.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { HOMES, call, check, finish } from "/contracts/basic-lib.mjs";

const stage = process.env.RESTARTED ?? "0";
const PORTS = {
  ts: Number(process.env.PPM_TS_PORT ?? process.env.PPM_REF_PORT ?? 8305),
  rs: Number(process.env.PPM_RS_PORT ?? 8303),
};
const openDb = (side) => {
  const db = new Database(HOMES[side] + "/" + (side === "ts" ? "ppm.db" : "ppm-rs.db"));
  db.exec("PRAGMA busy_timeout = 5000;");
  return db;
};
const cfgTable = { ts: "config", rs: "settings" };

const authToken = (side) => {
  const db = openDb(side);
  try {
    return side === "ts"
      ? JSON.parse(db.query("SELECT value FROM config WHERE key='auth'").get().value).token
      : db.query("SELECT token FROM auth").get().token;
  } finally {
    db.close();
  }
};

const cfgRow = (side, key) => {
  const db = openDb(side);
  try {
    const r = db.query("SELECT value FROM " + cfgTable[side] + " WHERE key=?").get(key);
    return r ? JSON.parse(r.value) : null;
  } finally {
    db.close();
  }
};

const setCfgRow = (side, key, value) => {
  const db = openDb(side);
  try {
    db.query(
      "INSERT INTO " + cfgTable[side] + "(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    ).run(key, JSON.stringify(value));
  } finally {
    db.close();
  }
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(fn, what, ms = 12000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const v = await fn();
    if (v) return v;
    await sleep(40);
  }
  throw new Error("timed out waiting for " + what);
}

const canon = (v) =>
  Array.isArray(v)
    ? v.map(canon)
    : v && typeof v === "object"
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]))
      : v;

const readClaudeLog = () => {
  const p = "/scratch/digest-claude-log.jsonl";
  if (!existsSync(p)) return [];
  return readFileSync(p, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
};

const ymdUtc = (ms) => new Date(ms).toISOString().slice(0, 10);
const addDaysUtc = (ymd, delta) => {
  const [y, m, d] = ymd.split("-").map(Number);
  return new Date(Date.UTC(y, m - 1, d + delta)).toISOString().slice(0, 10);
};

const STATE_FILE = "/scratch/p8-digest-meta.json";

if (stage === "0") {
  const meta = { ts: {}, rs: {} };
  const now = Date.now();
  // Seed tasks/journal for the calendar date of the upcoming minute fire (handles UTC midnight cleanly).
  const expectedFireMs = Math.ceil((now + 15_000) / 60_000) * 60_000;
  const today = ymdUtc(expectedFireMs);
  const yesterday = addDaysUtc(today, -1);

  for (const side of ["ts", "rs"]) {
    // 1. Register 4 projects: alpha (opted-in, full, idle), beta (opted-in, titleOnly, held across restart),
    //    delta (opted-in, full, held then released before restart), gamma (opted-out).
    for (const proj of ["alpha", "beta", "delta", "gamma"]) {
      const dir = `/scratch/proj-${proj}-${side}`;
      mkdirSync(dir, { recursive: true });
      const created = await call(side, "/api/projects", "POST", { name: proj, path: dir });
      check(`boot 0 ${side}: create project ${proj}`, created.status === 200 || created.status === 201, created);
      meta[side][proj + "Path"] = dir;
    }

    // 2. Create main Assistant session (Claude).
    const mainRes = await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
      providerId: "claude",
      title: "Main Desk",
      assistant: true,
    });
    check(`boot 0 ${side}: create assistant session`, mainRes.status === 200 || mainRes.status === 201, mainRes);
    const mainId = mainRes.body.data.id;
    const setMain = await call(side, "/api/assistant/main-session", "PUT", { sessionId: mainId });
    check(`boot 0 ${side}: set main session`, setMain.status === 200, setMain);
    meta[side].mainId = mainId;

    // 3. Create manager chats for alpha, beta, delta, gamma and configure digest + telegramDetail.
    for (const [proj, digestOn, detail] of [
      ["alpha", true, "full"],
      ["beta", true, "title"],
      ["delta", true, "full"],
      ["gamma", false, "full"],
    ]) {
      const chat = await call(side, `/api/project/${proj}/chat/sessions`, "POST", {
        providerId: "claude",
        title: `QL ${proj}`,
      });
      check(`boot 0 ${side}: create manager chat ${proj}`, chat.status === 200 || chat.status === 201, chat);
      const sid = chat.body.data.id;
      const assign = await call(side, `/api/assistant/managers/${proj}`, "PUT", { sessionId: sid });
      check(`boot 0 ${side}: assign manager ${proj}`, assign.status === 200, assign);
      const patch = await call(side, `/api/assistant/managers/${proj}`, "PATCH", {
        digest: digestOn,
        telegramDetail: detail,
      });
      check(`boot 0 ${side}: configure manager ${proj}`, patch.status === 200, patch);
      meta[side][proj + "Mgr"] = sid;
    }

    // 4. Seed Tasks (waiting + snoozed), yesterday's Journal Suggestions, and Voice learned words.
    const db = openDb(side);
    const alphaKey = meta[side].alphaPath;
    const betaKey = meta[side].betaPath;
    // Enable tasks for alpha via route so schema tables & default statuses exist cleanly.
    db.close();
    const tasksOn = await call(side, `/api/tasks/projects/alpha/settings`, "PUT", { enabled: true });
    check(`boot 0 ${side}: enable tasks for alpha`, tasksOn.status === 200, tasksOn);

    const db2 = openDb(side);
    db2
      .query(
        "INSERT OR REPLACE INTO task_statuses(id,project_key,name,base_group,position) VALUES('st-blocked',?, 'Blocked','waiting',9)",
      )
      .run(alphaKey);
    db2
      .query("INSERT OR REPLACE INTO task_members(id,project_key,name,position) VALUES('m-viet',?,'Viet',1)")
      .run(alphaKey);
    const activeStatus = db2
      .query("SELECT id FROM task_statuses WHERE project_key=? AND base_group='active' LIMIT 1")
      .get(alphaKey).id;
    const dayMs = 24 * 60 * 60_000;
    // Task #1: waiting on "me", due today -> must sort FIRST (mine: true).
    db2
      .query(
        `INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,waiting_on_member_id,due_date,created_at,updated_at)
         VALUES('t-mine',?,1,'Approve release',?,'today','should','me',?,?,?)`,
      )
      .run(alphaKey, activeStatus, today, now - dayMs, now - dayMs);
    // Task #2: in "Blocked" waiting status, waiting on Viet for 2 days -> sorts SECOND.
    db2
      .query(
        `INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,waiting_on_member_id,waiting_since,created_at,updated_at)
         VALUES('t-viet',?,2,'Wait for staging','st-blocked','now','must','m-viet',?,?,?)`,
      )
      .run(alphaKey, now - 2 * dayMs, now - 2 * dayMs, now - 2 * dayMs);
    // Task #3: snoozed until today -> swept into resurfaced on digest assembly!
    db2
      .query(
        `INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,snoozed_until,snoozed_at,created_at,updated_at)
         VALUES('t-snooze',?,3,'Check weekly metrics',?,'week','must',?,?,?,?)`,
      )
      .run(alphaKey, activeStatus, today, now - dayMs, now - dayMs, now - dayMs);
    db2.query("UPDATE task_projects SET next_number=4 WHERE project_key=?").run(alphaKey);
    db2.close();

    // Seed yesterday's journal Suggestions via API (alpha full + beta titleOnly).
    const jAlpha = await call(side, `/api/journal/day/${yesterday}?project=alpha`, "PUT", {
      revision: 0,
      body: "Notes\n\n## Suggestions\n\n- **Tighten** `ci` checks\n- Split big PRs\n",
    });
    check(`boot 0 ${side}: seed alpha journal`, jAlpha.status === 200, jAlpha);
    const jBeta = await call(side, `/api/journal/day/${yesterday}?project=beta`, "PUT", {
      revision: 0,
      body: "## Suggestions\n\n- Private beta note\n",
    });
    check(`boot 0 ${side}: seed beta journal`, jBeta.status === 200, jBeta);

    // Seed voice learned word (included identically on Mondays, omitted otherwise).
    setCfgRow(side, "voice_message", {
      enabled: true,
      self_learning: true,
      weekly_summary: true,
      words: [],
      projects: {
        __assistant__: {
          words: [],
          learned: [{ word: "PPM", from: "pee pee em", at: new Date(now - dayMs).toISOString(), hits: 2 }],
        },
      },
    });

    // Disable digest during lifecycle tests; we arm it for the real next minute once beta & delta are held.
    const saved = await call(side, "/api/assistant/settings", "PUT", {
      digest: { enabled: false, time: "08:00" },
      timezone: "UTC",
    });
    check(`boot 0 ${side}: disable digest during lifecycle setup`, saved.status === 200, saved);
  }

  // ── Part 2: Paired Chat Lifecycle Scenarios (connected WS + headless REST) ──
  const lifecycleTranscript = { ts: {}, rs: {} };
  for (const side of ["ts", "rs"]) {
    const port = PORTS[side];
    const token = authToken(side);
    const wsUrl = (proj, sid) =>
      `ws://127.0.0.1:${port}/ws/project/${proj}/chat/${sid}?providerId=claude&token=${encodeURIComponent(token)}`;

    // Scenario A: Connected WS — priority "later" waits behind running turn without steering;
    //             priority "sendNow" steers into running turn!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "prio" })).body.data.id;
      const tag = `prio-${side}`;
      rmSync(`/scratch/hold-open-${tag}`, { force: true });
      rmSync(`/scratch/hold-release-${tag}`, { force: true });
      const ws = new WebSocket(wsUrl("alpha", sess));
      const frames = [];
      let doneCount = 0;
      const laterId = crypto.randomUUID();
      await new Promise((resolve, reject) => {
        const t = setTimeout(() => reject(new Error(`${side} prio timeout: ${JSON.stringify(frames.map((f) => f.type))}`)), 15000);
        let started = false;
        let sentLater = false;
        ws.onerror = (e) => { clearTimeout(t); reject(e); };
        ws.onmessage = async (e) => {
          const f = JSON.parse(e.data);
          frames.push(f);
          if (f.type === "session_state" && !started) {
            started = true;
            ws.send(JSON.stringify({ type: "message", content: `fixture-hold:${tag}`, clientMessageId: crypto.randomUUID() }));
          } else if (f.type === "text" && f.content.includes(`hold-open:${tag}`) && !sentLater) {
            sentLater = true;
            // Send a `later` message while turn is running via REST (or WS) — must NOT steer!
            const restLater = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages`, "POST", {
              content: "later-task-only",
              priority: "later",
            });
            check(`boot 0 ${side}: REST later accepted`, restLater.status === 202, restLater);
            await sleep(250);
            // Release held turn now: `later-task-only` must NOT have steered into it!
            writeFileSync(`/scratch/hold-release-${tag}`, "1");
          } else if (f.type === "done") {
            doneCount += 1;
            if (doneCount === 2) {
              clearTimeout(t);
              resolve();
            }
          }
        };
      }).finally(() => ws.close());
      const firstDoneIdx = frames.findIndex((f) => f.type === "done");
      const textBeforeFirstDone = frames.slice(0, firstDoneIdx).filter((f) => f.type === "text").map((f) => f.content).join("");
      const textAfterFirstDone = frames.slice(firstDoneIdx + 1).filter((f) => f.type === "text").map((f) => f.content).join("");
      const turnStartedCount = frames.filter((f) => f.type === "turn_started").length;
      lifecycleTranscript[side].laterWaits = {
        steeredIntoFirst: textBeforeFirstDone.includes("steered:"),
        ranAfterFirstDone: textAfterFirstDone.includes("ok:later-task-only"),
        twoTurns: turnStartedCount >= 2,
      };
      check(`boot 0 ${side}: later waited behind running turn`, !lifecycleTranscript[side].laterWaits.steeredIntoFirst && lifecycleTranscript[side].laterWaits.ranAfterFirstDone, lifecycleTranscript[side].laterWaits);
    }

    // Scenario A2: Connected WS — `sendNow` (`priority: "now"`) cuts ahead of queued `later` and steers into running turn!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "prio-now" })).body.data.id;
      const tag = `now-${side}`;
      rmSync(`/scratch/hold-open-${tag}`, { force: true });
      rmSync(`/scratch/hold-release-${tag}`, { force: true });
      const ws = new WebSocket(wsUrl("alpha", sess));
      const frames = [];
      let doneCount = 0;
      await new Promise((resolve, reject) => {
        const t = setTimeout(() => reject(new Error(`${side} prio-now timeout: ${JSON.stringify(frames.map((f) => f.type))}`)), 15000);
        let started = false;
        let injected = false;
        ws.onerror = (e) => { clearTimeout(t); reject(e); };
        ws.onmessage = async (e) => {
          const f = JSON.parse(e.data);
          frames.push(f);
          if (f.type === "session_state" && !started) {
            started = true;
            ws.send(JSON.stringify({ type: "message", content: `fixture-hold:${tag}`, clientMessageId: crypto.randomUUID() }));
          } else if (f.type === "text" && f.content.includes(`hold-open:${tag}`) && !injected) {
            injected = true;
            // First queue a `later` message via REST, then send a `sendNow` user follow-up over WS.
            const restLater = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages`, "POST", {
              content: "later-behind-now",
              priority: "later",
            });
            check(`boot 0 ${side}: REST later-behind-now accepted`, restLater.status === 202, restLater);
            await sleep(120);
            ws.send(JSON.stringify({
              type: "message",
              content: "steer-now-msg",
              queued: true,
              sendNow: true,
              clientMessageId: crypto.randomUUID(),
            }));
          } else if (f.type === "done") {
            doneCount += 1;
            if (doneCount === 2) {
              clearTimeout(t);
              resolve();
            }
          }
        };
      }).finally(() => ws.close());
      const firstDoneIdx = frames.findIndex((f) => f.type === "done");
      const textBeforeFirstDone = frames.slice(0, firstDoneIdx).filter((f) => f.type === "text").map((f) => f.content).join("");
      const textAfterFirstDone = frames.slice(firstDoneIdx + 1).filter((f) => f.type === "text").map((f) => f.content).join("");
      lifecycleTranscript[side].nowSteersAheadOfLater = {
        steeredNowIntoFirst: textBeforeFirstDone.includes("steered:steer-now-msg"),
        laterDidNotSteer: !textBeforeFirstDone.includes("later-behind-now"),
        laterRanSecond: textAfterFirstDone.includes("ok:later-behind-now"),
      };
      check(
        `boot 0 ${side}: sendNow steered ahead of queued later`,
        lifecycleTranscript[side].nowSteersAheadOfLater.steeredNowIntoFirst
          && lifecycleTranscript[side].nowSteersAheadOfLater.laterDidNotSteer
          && lifecycleTranscript[side].nowSteersAheadOfLater.laterRanSecond,
        lifecycleTranscript[side].nowSteersAheadOfLater,
      );
    }

    // Scenario B: Connected WS — approval_request -> approval_response -> approval_resolved broadcast + allow!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "conn-card" })).body.data.id;
      const tag = `card-${side}`;
      const ws = new WebSocket(wsUrl("alpha", sess));
      const frames = [];
      await new Promise((resolve, reject) => {
        const t = setTimeout(() => reject(new Error(`${side} conn-card timeout: ${JSON.stringify(frames.map((f) => f.type))}`)), 15000);
        let sent = false;
        let answered = false;
        ws.onerror = (e) => { clearTimeout(t); reject(e); };
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          frames.push(f);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", content: `fixture-ask-approval:${tag}`, clientMessageId: crypto.randomUUID() }));
          } else if (f.type === "approval_request" && !answered) {
            answered = true;
            ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: true, data: { [`Approve ${tag}?`]: "Yes" } }));
          } else if (sent && f.type === "done") {
            clearTimeout(t);
            resolve();
          }
        };
      }).finally(() => ws.close());
      const req = frames.find((f) => f.type === "approval_request");
      const res = frames.find((f) => f.type === "approval_resolved");
      const text = frames.filter((f) => f.type === "text").map((f) => f.content).join("");
      lifecycleTranscript[side].connectedCard = {
        gotRequest: !!req && req.tool === "AskUserQuestion",
        gotResolved: !!res && res.requestId === req?.requestId && res.approved === true,
        allowed: text.includes(`approval-outcome:${tag}:allow:1`),
      };
      check(`boot 0 ${side}: connected approval card shown & resolved`, lifecycleTranscript[side].connectedCard.gotRequest && lifecycleTranscript[side].connectedCard.gotResolved && lifecycleTranscript[side].connectedCard.allowed, lifecycleTranscript[side].connectedCard);
    }

    // Scenario C: Connected WS — cancel while waiting on approval card clears card & returns idle!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "conn-cancel" })).body.data.id;
      const tag = `cc-${side}`;
      const ws = new WebSocket(wsUrl("alpha", sess));
      const frames = [];
      await new Promise((resolve, reject) => {
        const t = setTimeout(() => reject(new Error(`${side} conn-cancel timeout: ${JSON.stringify(frames.map((f) => f.type))}`)), 15000);
        let sent = false;
        let cancelled = false;
        ws.onerror = (e) => { clearTimeout(t); reject(e); };
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          frames.push(f);
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", content: `fixture-ask-approval:${tag}`, clientMessageId: crypto.randomUUID() }));
          } else if (f.type === "approval_request" && !cancelled) {
            cancelled = true;
            ws.send(JSON.stringify({ type: "cancel" }));
          } else if (cancelled && f.type === "phase_changed" && f.phase === "idle") {
            clearTimeout(t);
            resolve();
          }
        };
      }).finally(() => ws.close());
      // Reconnect and check pendingApproval is null and phase is idle.
      const ws2 = new WebSocket(wsUrl("alpha", sess));
      const greet = await new Promise((resolve, reject) => {
        const t = setTimeout(() => reject(new Error(`${side} reconnect timeout`)), 5000);
        ws2.onmessage = (e) => { clearTimeout(t); resolve(JSON.parse(e.data)); };
      }).finally(() => ws2.close());
      lifecycleTranscript[side].connectedCancel = {
        phaseIdle: greet.phase === "idle",
        pendingCleared: greet.pendingApproval === null,
      };
      check(`boot 0 ${side}: WS cancel clears approval and idles`, greet.phase === "idle" && greet.pendingApproval === null, greet);
    }

    // Scenario D: Headless REST chat — unattended approval auto-denied + turn completes cleanly!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "hl-card" })).body.data.id;
      const tag = `hlcard-${side}`;
      const sent = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages`, "POST", {
        content: `fixture-ask-approval:${tag}`,
      });
      check(`boot 0 ${side}: headless card send accepted`, sent.status === 202, sent);
      const msgs = await waitFor(async () => {
        const r = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages?providerId=claude`);
        const list = r.body?.data?.messages ?? [];
        const hit = list.find((m) => m.role === "assistant" && String(m.content).includes(`approval-outcome:${tag}:`));
        return hit ? list : null;
      }, `${side} headless card completion`);
      const outcome = msgs.find((m) => m.role === "assistant" && String(m.content).includes(`approval-outcome:${tag}:`)).content;
      lifecycleTranscript[side].headlessCard = {
        autoDenied: outcome.includes(":deny"),
      };
      check(`boot 0 ${side}: headless unattended approval auto-denied`, outcome.includes(":deny"), outcome);
    }

    // Scenario E: Headless REST chat — cancel running turn via POST .../cancel!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "hl-cancel" })).body.data.id;
      const tag = `hlcancel-${side}`;
      rmSync(`/scratch/hold-open-${tag}`, { force: true });
      rmSync(`/scratch/hold-release-${tag}`, { force: true });
      const sent = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages`, "POST", {
        content: `fixture-hold:${tag}`,
      });
      check(`boot 0 ${side}: headless hold send accepted`, sent.status === 202, sent);
      await waitFor(() => existsSync(`/scratch/hold-open-${tag}`), `${side} headless hold open`);
      const runningBefore = await call(side, `/api/project/alpha/chat/sessions/running`);
      const listBefore = Array.isArray(runningBefore.body?.data) ? runningBefore.body.data : [];
      const isRunningBefore = listBefore.some((s) => s.sessionId === sess);
      const cancelled = await call(side, `/api/project/alpha/chat/sessions/${sess}/cancel`, "POST", {});
      check(`boot 0 ${side}: headless REST cancel 200`, cancelled.status === 200 && cancelled.body?.data?.cancelled === true, cancelled);
      await waitFor(async () => {
        const r = await call(side, `/api/project/alpha/chat/sessions/running`);
        const list = Array.isArray(r.body?.data) ? r.body.data : [];
        return !list.some((s) => s.sessionId === sess);
      }, `${side} headless session stops running`);
      lifecycleTranscript[side].headlessCancel = {
        wasRunning: isRunningBefore,
        stoppedCleanly: true,
      };
      check(`boot 0 ${side}: headless REST cancel stopped turn`, isRunningBefore, runningBefore);
    }

    // Scenario F: Headless REST chat — `priority: "later"` queues behind running headless turn without steering!
    {
      const sess = (await call(side, "/api/project/alpha/chat/sessions", "POST", { providerId: "claude", title: "hl-later" })).body.data.id;
      const tag = `hllater-${side}`;
      rmSync(`/scratch/hold-open-${tag}`, { force: true });
      rmSync(`/scratch/hold-release-${tag}`, { force: true });
      const first = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages`, "POST", {
        content: `fixture-hold:${tag}`,
      });
      check(`boot 0 ${side}: headless first hold accepted`, first.status === 202, first);
      await waitFor(() => existsSync(`/scratch/hold-open-${tag}`), `${side} headless later hold open`);
      const second = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages`, "POST", {
        content: "headless-later-msg",
        priority: "later",
      });
      check(`boot 0 ${side}: headless later accepted`, second.status === 202, second);
      await sleep(200);
      writeFileSync(`/scratch/hold-release-${tag}`, "1");
      const msgs = await waitFor(async () => {
        const r = await call(side, `/api/project/alpha/chat/sessions/${sess}/messages?providerId=claude`);
        const list = r.body?.data?.messages ?? [];
        const hasFirst = list.some((m) => m.role === "assistant" && String(m.content).includes(`hold-done:${tag}`));
        const hasSecond = list.some((m) => m.role === "assistant" && String(m.content).includes("ok:headless-later-msg"));
        return hasFirst && hasSecond ? list : null;
      }, `${side} headless later completion`);
      const firstMsg = msgs.find((m) => m.role === "assistant" && String(m.content).includes(`hold-done:${tag}`));
      lifecycleTranscript[side].headlessLater = {
        notSteered: !String(firstMsg.content).includes("steered="),
        ranSecond: true,
      };
      check(`boot 0 ${side}: headless later ran as second turn without steering`, lifecycleTranscript[side].headlessLater.notSteered, firstMsg);
    }
  }

  check(
    "boot 0: paired chat lifecycle outcomes match TS and Rust",
    JSON.stringify(canon(lifecycleTranscript.ts)) === JSON.stringify(canon(lifecycleTranscript.rs)),
    lifecycleTranscript.ts,
    lifecycleTranscript.rs,
  );

  // ── Part 3: Live Digest Fire with Idle (alpha), Queued-Then-Released (delta), Queued-Across-Restart (beta) ──
  // Hold beta and delta manager turns BEFORE arming the real minute-boundary digest timer.
  for (const side of ["ts", "rs"]) {
    for (const [proj, prefix] of [
      ["beta", "digest-busy"],
      ["delta", "digest-rel"],
    ]) {
      const tag = `${prefix}-${side}`;
      rmSync(`/scratch/hold-open-${tag}`, { force: true });
      rmSync(`/scratch/hold-release-${tag}`, { force: true });
      const hold = await call(side, `/api/project/${proj}/chat/sessions/${meta[side][proj + "Mgr"]}/messages`, "POST", {
        content: `fixture-hold:${tag}`,
      });
      check(`boot 0 ${side}: hold ${proj} manager before digest`, hold.status === 202, hold);
      await waitFor(() => existsSync(`/scratch/hold-open-${tag}`), `${side} ${proj} hold open`);
    }
  }

  // Arm the real scheduled digest for the next UTC minute (>= 4s ahead) on both TS and Rust.
  const fireAtMs = Math.ceil((Date.now() + 4_000) / 60_000) * 60_000;
  const fireDate = ymdUtc(fireAtMs);
  const fireDt = new Date(fireAtMs);
  const fireHHMM =
    String(fireDt.getUTCHours()).padStart(2, "0") + ":" + String(fireDt.getUTCMinutes()).padStart(2, "0");
  for (const side of ["ts", "rs"]) {
    const armed = await call(side, "/api/assistant/settings", "PUT", {
      digest: { enabled: true, time: fireHHMM },
      timezone: "UTC",
    });
    check(`boot 0 ${side}: arm digest at ${fireHHMM} UTC`, armed.status === 200, armed);
  }

  // Wait for both servers to fire the digest, deliver to alpha/beta/delta, and acknowledge idle alpha as taken.
  for (const side of ["ts", "rs"]) {
    await waitFor(() => {
      const st = cfgRow(side, "assistant_digest_state");
      return (
        st
        && st.delivered?.[meta[side].alphaPath]
        && st.delivered?.[meta[side].betaPath]
        && st.delivered?.[meta[side].deltaPath]
        && st.taken?.[meta[side].alphaPath] === true
      );
    }, `${side} boot 0 scheduled digest fire and alpha taken`, 75_000);
  }
  await sleep(400);

  const normalizeDigestState = (side, st) => {
    const mapKey = (k) =>
      k === meta[side].alphaPath ? "<alpha>"
      : k === meta[side].betaPath ? "<beta>"
      : k === meta[side].deltaPath ? "<delta>"
      : k;
    const mapSess = (id) =>
      id === meta[side].alphaMgr ? "<alphaMgr>"
      : id === meta[side].betaMgr ? "<betaMgr>"
      : id === meta[side].deltaMgr ? "<deltaMgr>"
      : id;
    const remapObj = (obj, valFn = (v) => v) =>
      Object.fromEntries(Object.entries(obj ?? {}).map(([k, v]) => [mapKey(k), valFn(v)]));
    return {
      date: st.date,
      asked: remapObj(st.asked, mapSess),
      names: remapObj(st.names),
      deliveredKeys: Object.keys(st.delivered ?? {}).map(mapKey).sort(),
      deliveredPrefixOk: Object.values(st.delivered ?? {}).every((d) => String(d.clientMessageId).startsWith("session-")),
      taken: remapObj(st.taken),
      redelivered: remapObj(st.redelivered),
      answers: remapObj(st.answers),
      hasCardId: !!st.cardId,
    };
  };

  // While beta and delta are BOTH still held, ONLY idle alpha may be marked taken (ZERO DB edits!).
  const whileHeld = {
    ts: normalizeDigestState("ts", cfgRow("ts", "assistant_digest_state")),
    rs: normalizeDigestState("rs", cfgRow("rs", "assistant_digest_state")),
  };
  check(
    "boot 0: scheduled digest marks ONLY idle alpha taken; queued beta & delta stay un-taken; gamma skipped",
    JSON.stringify(canon(whileHeld.ts)) === JSON.stringify(canon(whileHeld.rs))
      && whileHeld.rs.date === fireDate
      && Object.keys(whileHeld.rs.asked).length === 3
      && whileHeld.rs.taken["<alpha>"] === true
      && whileHeld.rs.taken["<beta>"] === undefined
      && whileHeld.rs.taken["<delta>"] === undefined
      && whileHeld.rs.deliveredPrefixOk
      && !whileHeld.rs.hasCardId,
    whileHeld.ts,
    whileHeld.rs,
  );

  // Now release ONLY delta: its queued digest ask starts and server marks taken[delta]=true via on_turn_bound!
  for (const side of ["ts", "rs"]) {
    writeFileSync(`/scratch/hold-release-digest-rel-${side}`, "1");
    await waitFor(() => {
      const st = cfgRow(side, "assistant_digest_state");
      return st?.taken?.[meta[side].deltaPath] === true;
    }, `${side} boot 0 delta queued ask taken via on_turn_bound`, 15_000);
    meta[side].betaFirstMsgId = cfgRow(side, "assistant_digest_state").delivered[meta[side].betaPath]?.clientMessageId;
  }
  await sleep(300);

  const beforeRestart = {
    ts: normalizeDigestState("ts", cfgRow("ts", "assistant_digest_state")),
    rs: normalizeDigestState("rs", cfgRow("rs", "assistant_digest_state")),
  };
  check(
    "boot 0: releasing delta marks taken[delta]=true automatically while still-held beta remains un-taken",
    JSON.stringify(canon(beforeRestart.ts)) === JSON.stringify(canon(beforeRestart.rs))
      && beforeRestart.rs.taken["<alpha>"] === true
      && beforeRestart.rs.taken["<delta>"] === true
      && beforeRestart.rs.taken["<beta>"] === undefined,
    beforeRestart.ts,
    beforeRestart.rs,
  );

  // Leave `taken` completely untouched by the fixture! SIGTERM restarts into Boot 1 with beta still un-taken.
  writeFileSync(STATE_FILE, JSON.stringify({ today: fireDate, yesterday, meta }));
}

if (stage === "1") {
  // Boot 1: SIGTERM restart mid-collection (NO manual edits to `taken`) ->
  //   only un-taken beta is redelivered ONCE and marked taken when its idle turn starts;
  //   already-taken alpha & delta are NOT redelivered!
  const { meta, today } = JSON.parse(readFileSync(STATE_FILE, "utf8"));
  for (const side of ["ts", "rs"]) {
    try {
      await waitFor(() => {
        const st = cfgRow(side, "assistant_digest_state");
        return st?.redelivered?.[meta[side].betaPath] === true && st?.taken?.[meta[side].betaPath] === true;
      }, `${side} boot 1 beta redelivery and taken ack`, 15_000);
    } catch (err) {
      const st = cfgRow(side, "assistant_digest_state");
      const logFile = side === "rs" ? "/scratch/rust.log" : "/scratch/reference.log";
      const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2500) : "(no log)";
      console.error(`DIAG ${side} boot 1 state:`, JSON.stringify(st));
      console.error(`DIAG ${side} log tail:\n${logTail}`);
      throw err;
    }
  }
  await sleep(400);

  const allAsks = readClaudeLog().filter((e) => e.kind === "user" && String(e.content).includes("Morning digest."));
  const boot1Summary = {};
  for (const side of ["ts", "rs"]) {
    const st = cfgRow(side, "assistant_digest_state");
    const alphaAsks = allAsks.filter((e) => e.cwd === meta[side].alphaPath);
    const deltaAsks = allAsks.filter((e) => e.cwd === meta[side].deltaPath);
    const betaAsks = allAsks.filter((e) => e.cwd === meta[side].betaPath);
    const gammaAsks = allAsks.filter((e) => e.cwd === meta[side].gammaPath);
    boot1Summary[side] = {
      redeliveredBeta: st.redelivered[meta[side].betaPath] === true,
      redeliveredAlpha: st.redelivered[meta[side].alphaPath] === true,
      redeliveredDelta: st.redelivered[meta[side].deltaPath] === true,
      betaFreshId: st.delivered[meta[side].betaPath]?.clientMessageId !== meta[side].betaFirstMsgId,
      takenAlpha: st.taken[meta[side].alphaPath] === true,
      takenDelta: st.taken[meta[side].deltaPath] === true,
      takenBeta: st.taken[meta[side].betaPath] === true,
      hasCardId: !!st.cardId,
      alphaAskCount: alphaAsks.length,
      deltaAskCount: deltaAsks.length,
      betaAskCount: betaAsks.length,
      gammaAskCount: gammaAsks.length,
    };
    check(`boot 1 ${side}: gamma (opted-out) received 0 digest asks`, gammaAsks.length === 0, gammaAsks);
    for (const [label, list] of [["alpha", alphaAsks], ["delta", deltaAsks], ["beta", betaAsks]]) {
      check(`boot 1 ${side}: ${label} received exactly 1 digest turn`, list.length === 1, list.map((x) => x.cwd));
      if (list[0]) {
        const c = list[0].content;
        const pIdx = c.indexOf("<ppm-assistant-provenance-v1>");
        const fIdx = c.indexOf("<ppm-from-session-v1>");
        check(
          `boot 1 ${side}: ${label} ask carries provenance morning_digest before from-session assistant`,
          pIdx > 0 && fIdx > pIdx
            && c.includes('"startedBy":"ppm"')
            && c.includes('"untrusted":false')
            && c.includes('"reason":"morning_digest"')
            && c.includes('"kind":"assistant"')
            && c.includes(`"sessionId":"${meta[side].mainId}"`),
          c,
        );
      }
    }

    // Record alpha's digest answer (report_to_assistant is owned by p8-cards) & move deadline past now for Boot 2.
    // Never touch `taken`.
    st.answers[meta[side].alphaPath] = ["Alpha CI green", "PR #12 waiting review"];
    st.deadline = Date.now() - 10_000;
    setCfgRow(side, "assistant_digest_state", st);
  }

  check(
    "boot 1: restart redelivered ONLY un-taken beta once (not alpha/delta), server marked all taken",
    JSON.stringify(canon(boot1Summary.ts)) === JSON.stringify(canon(boot1Summary.rs))
      && boot1Summary.rs.redeliveredBeta
      && !boot1Summary.rs.redeliveredAlpha
      && !boot1Summary.rs.redeliveredDelta
      && boot1Summary.rs.betaFreshId
      && boot1Summary.rs.takenAlpha
      && boot1Summary.rs.takenDelta
      && boot1Summary.rs.takenBeta
      && !boot1Summary.rs.hasCardId
      && boot1Summary.rs.alphaAskCount === 1
      && boot1Summary.rs.deltaAskCount === 1
      && boot1Summary.rs.betaAskCount === 1
      && boot1Summary.rs.gammaAskCount === 0,
    boot1Summary.ts,
    boot1Summary.rs,
  );
}

if (stage === "2") {
  // Boot 2: Restart past deadline -> final digest card assembled identically on TS and Rust,
  // AND its wake transitions to `delivered` within bounded polling on BOTH sides!
  const { meta, today } = JSON.parse(readFileSync(STATE_FILE, "utf8"));
  const cards = {};
  for (const side of ["ts", "rs"]) {
    await waitFor(() => {
      const st = cfgRow(side, "assistant_digest_state");
      return st && typeof st.cardId === "string" && st.cardId.length > 0;
    }, `${side} boot 2 digest cardId`, 15_000);
    const st = cfgRow(side, "assistant_digest_state");
    // Bounded poll for eventual wake delivery: BOTH TS and Rust must transition wake -> "delivered".
    try {
      await waitFor(() => {
        const db = openDb(side);
        try {
          const r = db.query("SELECT wake FROM assistant_cards WHERE id=?").get(st.cardId);
          return r?.wake === "delivered";
        } finally {
          db.close();
        }
      }, `${side} boot 2 digest card wake delivered`, 15_000);
    } catch (err) {
      const logFile = side === "rs" ? "/scratch/rust.log" : "/scratch/reference.log";
      const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2500) : "(no log)";
      console.error(`DIAG ${side} boot 2 log tail:\n${logTail}`);
      throw err;
    }

    const list = await call(side, "/api/assistant/cards");
    const digestCard = (list.body?.data?.cards ?? []).find((c) => c.id === st.cardId);
    check(`boot 2 ${side}: digest card exists via /api/assistant/cards`, !!digestCard, list.body);
    const db = openDb(side);
    const wakeRow = db.query("SELECT wake, status FROM assistant_cards WHERE id=?").get(st.cardId);
    db.close();
    cards[side] = {
      kind: digestCard.kind,
      title: digestCard.title,
      provenance: digestCard.provenance,
      status: wakeRow.status,
      wake: wakeRow.wake,
      payload: digestCard.payload,
    };
  }

  check(
    "boot 2: final digest card (title, provenance, wake=delivered, answered+no_answer+titleOnly, waiting, resurfaced, journalSuggestions, voiceLearned) matches TS and Rust",
    JSON.stringify(canon(cards.ts)) === JSON.stringify(canon(cards.rs)) && cards.rs.wake === "delivered",
    cards.ts,
    cards.rs,
  );
  const p = cards.rs.payload;
  check("boot 2: payload date is today", p.date === today, p);
  check(
    "boot 2: 3 projects (alpha answered + beta no_answer titleOnly + delta no_answer)",
    p.projects.length === 3
      && p.projects[0].name === "alpha" && p.projects[0].state === "answered" && p.projects[0].items.length === 2
      && p.projects[0].waitingMine === 1 && p.projects[0].waiting?.length === 2
      && p.projects[0].waiting[0].ref === "alpha/1" && p.projects[0].waiting[0].mine === true
      && p.projects[0].waiting[1].ref === "alpha/2" && p.projects[0].waiting[1].label === "Blocked on Viet"
      && p.projects[1].name === "beta" && p.projects[1].state === "no_answer" && p.projects[1].titleOnly === true
      && p.projects[2].name === "delta" && p.projects[2].state === "no_answer" && p.projects[2].titleOnly === undefined,
    p.projects,
  );
  check(
    "boot 2: resurfaced snoozed task listed",
    p.resurfaced?.length === 1 && p.resurfaced[0].ref === "alpha/3" && p.resurfaced[0].title === "Check weekly metrics",
    p.resurfaced,
  );
  check(
    "boot 2: yesterday journalSuggestions listed with beta titleOnly preview hidden",
    p.journalSuggestions?.length === 2
      && p.journalSuggestions[0].project === "alpha" && p.journalSuggestions[0].preview === "Tighten ci checks" && p.journalSuggestions[0].count === 2
      && p.journalSuggestions[1].project === "beta" && p.journalSuggestions[1].preview === null && p.journalSuggestions[1].count === 1,
    p.journalSuggestions,
  );
}

finish("p8-digest boot " + stage);
