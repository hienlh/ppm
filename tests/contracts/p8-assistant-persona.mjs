// Paired TS-vs-Rust contract for P8 Assistant persona, provider defaults, and startup permission modes:
// 1. Assistant provider defaults (`providers.claude`, `providers.codex` model + effort) appear on Assistant WS
//    `session_state` and drive the live Claude CLI `model` and `output_config.effort`, without affecting ordinary chats.
// 2. Persona (`name`, `address_forms`, `soul`), user `instructions`, and section ordering
//    (`# PPM Assistant` < mode < `## Your persona` < `## The user's own instructions`) match TS identically,
//    and clearing persona/instructions omits those sections cleanly.
// 3. Switching `act_on_own` and `permission_mode` (`ask` -> `act_on_own` -> `full` -> `ask`) updates Edit/Write
//    tool availability and the mode section in fresh Assistant CLI launches identically on TS and Rust.
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

const PORTS = {
  rs: Number(process.env.PPM_RS_PORT || 8383),
  ts: Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8385),
};
const HOMES = {
  rs: process.env.PPM_RS_HOME,
  ts: process.env.PPM_HOME,
};
assert.ok(HOMES.rs?.startsWith("/scratch/") && HOMES.ts?.startsWith("/scratch/"));

function readToken(side) {
  const dbPath = side === "rs" ? `${HOMES.rs}/ppm-rs.db` : `${HOMES.ts}/ppm.db`;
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

const tokens = { rs: readToken("rs"), ts: readToken("ts") };

async function call(side, path, method = "GET", body) {
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${tokens[side]}`,
      ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  let json = null;
  try { json = await res.json(); } catch {}
  return { status: res.status, body: json };
}

async function resetRequests() {
  const r = await fetch("http://127.0.0.1:8295/reset");
  assert.equal(r.status, 200);
}

async function getRequests() {
  const r = await fetch("http://127.0.0.1:8295/requests");
  assert.equal(r.status, 200);
  return (await r.json()).requests;
}

function readSessionState(url) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    const timer = setTimeout(() => { ws.close(); reject(new Error(`session_state timeout: ${url}`)); }, 15000);
    ws.onmessage = (e) => {
      const f = JSON.parse(e.data);
      if (f.type === "session_state") {
        clearTimeout(timer);
        ws.close();
        resolve({ model: f.model ?? null, effort: f.effort ?? null });
      }
    };
    ws.onerror = () => { clearTimeout(timer); reject(new Error(`ws error: ${url}`)); };
  });
}

// First connect creates the live entry; a second concurrent connect hits TS's reconnect branch
// where TS sends both `model` and `effort` in `session_state` (initial connect only sends `model`).
async function readWarmSessionState(url) {
  const holder = new WebSocket(url);
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`holder timeout: ${url}`)), 15000);
    holder.onmessage = (e) => {
      if (JSON.parse(e.data).type === "session_state") { clearTimeout(timer); resolve(); }
    };
    holder.onerror = () => { clearTimeout(timer); reject(new Error(`holder ws error: ${url}`)); };
  });
  try {
    return await readSessionState(url);
  } finally {
    holder.close();
  }
}

function inspectTurnRequest(requests) {
  const req = [...requests].reverse().find((r) => typeof r.system === "string" && r.system.includes("# PPM Assistant"));
  assert.ok(req, `expected main Assistant /v1/messages request; got ${requests.length} requests`);
  const s = req.system;
  const idxBase = s.indexOf("# PPM Assistant");
  const idxPersona = s.indexOf("## Your persona");
  const idxUser = s.indexOf("## The user's own instructions");
  const idxAct = s.indexOf("## Acting on your own");
  const idxFull = s.indexOf("## Full mode");
  const modeIdx = idxFull >= 0 ? idxFull : idxAct;
  return {
    model: req.model,
    effort: req.effort ?? null,
    hasEdit: req.tools.includes("Edit"),
    hasWrite: req.tools.includes("Write"),
    hasBase: idxBase >= 0,
    hasActOnOwn: idxAct >= 0,
    hasFullMode: idxFull >= 0,
    hasPersona: idxPersona >= 0,
    hasPersonaName: s.includes('Your name is "Mi".'),
    hasPersonaForm: s.includes('- Call the user "sếp", and call yourself "em" — "urgent"'),
    hasPersonaSoul: s.includes("> Sharp and clear.\n>\n> Direct on risks."),
    hasUserInstructions: idxUser >= 0 && s.includes("Keep answers short."),
    sectionOrderValid:
      idxBase >= 0
      && (modeIdx < 0 || modeIdx > idxBase)
      && (idxPersona < 0 || (idxPersona > idxBase && (modeIdx < 0 || idxPersona > modeIdx)))
      && (idxUser < 0 || (idxUser > idxBase && (idxPersona < 0 || idxUser > idxPersona))),
  };
}

async function runFreshAssistantTurn(side, title, prompt = "ASSISTANT: projects") {
  const id = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "claude", title,
  })).body.data.id;
  const qTok = encodeURIComponent(tokens[side]);
  await resetRequests();
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/__assistant__/chat/${id}?providerId=claude&token=${qTok}`);
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${side}: turn timeout (${title})`)), 45000);
      let sent = false;
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_state" && !sent) {
          sent = true;
          // Omit `model` and `effort` so Assistant provider defaults must apply.
          ws.send(JSON.stringify({ type: "message", content: prompt, clientMessageId: crypto.randomUUID() }));
        }
        if (f.type === "done") { clearTimeout(timer); resolve(); }
      };
      ws.onerror = () => { clearTimeout(timer); reject(new Error(`${side}: ws error (${title})`)); };
    });
    return inspectTurnRequest(await getRequests());
  } finally {
    ws.close();
  }
}

async function runSide(side) {
  // 1. Configure Assistant persona, user instructions, and provider defaults (ask mode, act_on_own: false).
  const put1 = await call(side, "/api/assistant/settings", "PUT", {
    permission_mode: "ask",
    act_on_own: false,
    instructions: "Keep answers short.",
    persona: {
      name: "Mi",
      address_forms: [{ user: "sếp", self: "em", when: "urgent" }],
      soul: "Sharp and clear.\n\nDirect on risks.",
    },
    providers: {
      claude: { model: "claude-opus-4-6", effort: "low" },
      codex: { model: "o3", effort: "medium" },
    },
  });
  assert.equal(put1.status, 200, `${side}: PUT assistant settings failed: ${JSON.stringify(put1.body)}`);
  const baseSettings = put1.body.data.settings;

  // 2. Verify Assistant provider defaults apply to Assistant Claude & Codex sessions, not ordinary chats.
  const dir = `/scratch/persona-proj-${side}`;
  mkdirSync(dir, { recursive: true });
  assert.equal((await call(side, "/api/projects", "POST", { name: "personaproj", path: dir })).status, 201);
  const ordinary = (await call(side, "/api/project/personaproj/chat/sessions", "POST", {
    providerId: "claude", title: "Ordinary Chat",
  })).body.data.id;
  const asstClaude = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "claude", title: "Assistant State Claude",
  })).body.data.id;
  const asstCodex = (await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true, providerId: "codex", title: "Assistant State Codex",
  })).body.data.id;

  const qTok = encodeURIComponent(tokens[side]);
  const ordinaryState = await readWarmSessionState(`ws://127.0.0.1:${PORTS[side]}/ws/project/personaproj/chat/${ordinary}?providerId=claude&token=${qTok}`);
  const asstClaudeState = await readWarmSessionState(`ws://127.0.0.1:${PORTS[side]}/ws/project/__assistant__/chat/${asstClaude}?providerId=claude&token=${qTok}`);
  const asstCodexState = await readWarmSessionState(`ws://127.0.0.1:${PORTS[side]}/ws/project/__assistant__/chat/${asstCodex}?providerId=codex&token=${qTok}`);

  // 3. Startup permission modes across transitions: ask -> act_on_own -> full -> ask,
  //    plus empty persona/instructions omission check.
  const tAsk = await runFreshAssistantTurn(side, "Turn Ask");

  assert.equal((await call(side, "/api/assistant/settings", "PUT", { ...baseSettings, act_on_own: true })).status, 200);
  const tActOnOwn = await runFreshAssistantTurn(side, "Turn ActOnOwn");

  assert.equal((await call(side, "/api/assistant/settings", "PUT", { ...baseSettings, act_on_own: true, permission_mode: "full" })).status, 200);
  const tFull = await runFreshAssistantTurn(side, "Turn Full");

  assert.equal((await call(side, "/api/assistant/settings", "PUT", {
    ...baseSettings,
    permission_mode: "ask",
    act_on_own: false,
    instructions: "",
    persona: { name: "", address_forms: [], soul: "" },
  })).status, 200);
  const tCleared = await runFreshAssistantTurn(side, "Turn Cleared");

  return {
    ordinaryUsesAssistantModel: ordinaryState.model === "claude-opus-4-6",
    ordinaryUsesAssistantEffort: ordinaryState.effort === "low",
    asstClaudeState,
    asstCodexState,
    turns: { tAsk, tActOnOwn, tFull, tCleared },
  };
}

const [ts, rs] = [await runSide("ts"), await runSide("rs")];
assert.deepEqual(rs, ts);
assert.equal(rs.ordinaryUsesAssistantModel, false);
assert.equal(rs.ordinaryUsesAssistantEffort, false);
assert.deepEqual(rs.asstClaudeState, { model: "claude-opus-4-6", effort: "low" });
assert.deepEqual(rs.asstCodexState, { model: "o3", effort: "medium" });

assert.equal(rs.turns.tAsk.model, "claude-opus-4-6");
assert.equal(rs.turns.tAsk.effort, "low");
assert.equal(rs.turns.tAsk.hasEdit, false);
assert.equal(rs.turns.tAsk.hasWrite, false);
assert.equal(rs.turns.tAsk.hasActOnOwn, false);
assert.equal(rs.turns.tAsk.hasFullMode, false);
assert.equal(rs.turns.tAsk.hasPersona, true);
assert.equal(rs.turns.tAsk.hasPersonaName, true);
assert.equal(rs.turns.tAsk.hasPersonaForm, true);
assert.equal(rs.turns.tAsk.hasPersonaSoul, true);
assert.equal(rs.turns.tAsk.hasUserInstructions, true);
assert.equal(rs.turns.tAsk.sectionOrderValid, true);

assert.equal(rs.turns.tActOnOwn.hasEdit, true);
assert.equal(rs.turns.tActOnOwn.hasWrite, true);
assert.equal(rs.turns.tActOnOwn.hasActOnOwn, true);
assert.equal(rs.turns.tActOnOwn.hasFullMode, false);
assert.equal(rs.turns.tActOnOwn.sectionOrderValid, true);

assert.equal(rs.turns.tFull.hasEdit, true);
assert.equal(rs.turns.tFull.hasWrite, true);
assert.equal(rs.turns.tFull.hasActOnOwn, false);
assert.equal(rs.turns.tFull.hasFullMode, true);
assert.equal(rs.turns.tFull.sectionOrderValid, true);

assert.equal(rs.turns.tCleared.hasEdit, false);
assert.equal(rs.turns.tCleared.hasWrite, false);
assert.equal(rs.turns.tCleared.hasActOnOwn, false);
assert.equal(rs.turns.tCleared.hasFullMode, false);
assert.equal(rs.turns.tCleared.hasPersona, false);
assert.equal(rs.turns.tCleared.hasUserInstructions, false);
assert.equal(rs.turns.tCleared.sectionOrderValid, true);

console.log("PASS p8-assistant-persona (TS==Rust: persona & instructions, Claude/Codex provider defaults, ask->act_on_own->full->ask+cleared)");
