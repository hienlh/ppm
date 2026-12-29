// Paired contract suite for server-built <ppm-shared-context> across Claude, Codex, Cursor,
// and Antigravity: exact block parity (byte-for-byte, apart from the memory guide), per-part snapshot deduplication, live
// re-send on change without restarting the stream, invalidation on compaction/error/slash,
// PPM memory + journal guides, manager rules + task news, Assistant uiSummary/managers/notebook
// (including empty-notebook sentinel and exclusion of project sharing), org layered rules,
// and session-trace.db context_added parity.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8305);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);

const sides = [
  {
    name: "ts",
    port: TS_PORT,
    home: process.env.PPM_HOME,
    dbFile: "ppm.db",
    tokenSql: "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'",
  },
  {
    name: "rs",
    port: RS_PORT,
    home: process.env.PPM_RS_HOME,
    dbFile: "ppm-rs.db",
    tokenSql: "SELECT token FROM auth",
  },
].map((s) => {
  assert(s.home?.startsWith("/scratch/"), `run in scratch namespace: ${s.home}`);
  const db = new Database(join(s.home, s.dbFile), { readonly: true });
  const { token } = db.query(s.tokenSql).get();
  db.close();
  const api = async (path, method = "GET", body) => {
    const r = await fetch(`http://127.0.0.1:${s.port}${path}`, {
      method,
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${token}`,
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await r.text();
    let json = null;
    try { json = JSON.parse(text); } catch {}
    return [r.status, json, text];
  };
  return { ...s, token, api };
});

const [ts, rs] = sides;

/** Split a model prompt into { sharedContext: string | null, user: string }. */
function splitSharedContext(raw) {
  const START = "<ppm-shared-context>\n";
  const END = "\n</ppm-shared-context>\n\n";
  if (!raw.startsWith(START)) {
    return { sharedContext: null, user: raw };
  }
  const idx = raw.indexOf(END);
  assert.notEqual(idx, -1, `unterminated <ppm-shared-context> in: ${raw.slice(0, 200)}`);
  return {
    sharedContext: raw.slice(START.length, idx),
    user: raw.slice(idx + END.length),
  };
}

/** Read all captured frames written by our fake provider CLI for `sessionId`. */
function readCaptures(sessionId) {
  const path = `/scratch/sc-capture-${sessionId}.jsonl`;
  if (!existsSync(path)) return [];
  return readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}

/** Read context_added rows recorded in session-trace.db for `sessionId`. */
async function readTraceContextRows(side, sessionId) {
  await Bun.sleep(450); // past TS's 250ms trace writer batch interval
  const tracePath = join(side.home, "session-trace.db");
  if (!existsSync(tracePath)) return [];
  const db = new Database(tracePath, { readonly: true });
  try {
    const root =
      db.query("SELECT trace_id FROM trace_aliases WHERE alias_id = ?").get(sessionId)?.trace_id ??
      sessionId;
    return db
      .query(
        "SELECT seq, turn_id, source, origin, provider_id, type, payload_json FROM session_events WHERE trace_id = ? AND type = 'context_added' ORDER BY seq",
      )
      .all(root)
      .map((r) => ({
        source: r.source,
        origin: r.origin,
        provider_id: r.provider_id,
        payload: JSON.parse(r.payload_json),
      }));
  } finally {
    db.close();
  }
}

/** Open a persistent WebSocket for one chat session so warm streams stay alive across turns. */
async function openChat(side, project, initialSessionId, provider) {
  let sessionId = initialSessionId;
  const ws = new WebSocket(
    `ws://127.0.0.1:${side.port}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(initialSessionId)}?providerId=${encodeURIComponent(provider)}&token=${encodeURIComponent(side.token)}`,
  );

  let readyResolve, readyReject;
  const ready = new Promise((res, rej) => {
    readyResolve = res;
    readyReject = rej;
  });
  const readyTimer = setTimeout(
    () => readyReject(new Error(`${side.name} ${provider} session_state timeout`)),
    20000,
  );

  let turnWaiter = null;
  const events = [];

  ws.onmessage = (e) => {
    const f = JSON.parse(e.data);
    events.push(f);
    if (f.type === "session_migrated" && f.newSessionId) {
      sessionId = f.newSessionId;
    }
    if (f.type === "session_state") {
      clearTimeout(readyTimer);
      readyResolve(f);
    }
    if (turnWaiter && f.type === "done" && !turnWaiter.finishing) {
      turnWaiter.finishing = true;
      const w = turnWaiter;
      setTimeout(() => {
        if (turnWaiter === w) turnWaiter = null;
        clearTimeout(w.timer);
        w.resolve({ sessionId, events: events.splice(0) });
      }, provider === "codex" ? 250 : 120);
    }
  };
  ws.onerror = (err) => {
    clearTimeout(readyTimer);
    readyReject(new Error(`${side.name} ${provider} ws error: ${err?.message ?? err}`));
  };

  await ready;
  events.length = 0;

  return {
    getSessionId: () => sessionId,
    async send(content, extra = {}) {
      events.length = 0;
      const donePromise = new Promise((resolve, reject) => {
        const timer = setTimeout(
          () =>
            reject(
              new Error(
                `${side.name} ${provider} turn timeout for "${content}" (events=${JSON.stringify(events.slice(-6))})`,
              ),
            ),
          30000,
        );
        turnWaiter = { sawDone: false, resolve, reject, timer };
      });
      ws.send(
        JSON.stringify({
          type: "message",
          content,
          clientMessageId: crypto.randomUUID(),
          ...extra,
        }),
      );
      const res = await donePromise;
      // Small settle for async snapshot/trace flushes before next step.
      await Bun.sleep(80);
      return res;
    },
    close() {
      ws.close();
    },
  };
}

/** Normalize per-server temp project paths and session UUIDs when comparing across sides. */
function normText(text, replacements = []) {
  if (text == null) return text;
  let out = text;
  for (const [from, to] of replacements) {
    if (from) out = out.replaceAll(from, to);
  }
  return out;
}

/** ppm-rs adds lines to the memory guide (docs/deviations.md), so parity is on everything around that block. */
const sansMemoryGuide = (text) => text?.replace(/<ppm_memory_guide>[\s\S]*?<\/ppm_memory_guide>/, "<ppm_memory_guide/>");

async function both(fn) {
  const [a, b] = await Promise.all([fn(ts), fn(rs)]);
  return { ts: a, rs: b };
}

// ---------------------------------------------------------------------------
// Setup shared project directory (exact same files, sizes, mtimes -> identical Source revision!)
// ---------------------------------------------------------------------------
const sharedProj = "/scratch/sc-shared-proj";
mkdirSync(join(sharedProj, ".claude/rules"), { recursive: true });
mkdirSync(join(sharedProj, ".codex/rules"), { recursive: true });
mkdirSync(join(sharedProj, ".agents/rules"), { recursive: true });
writeFileSync(join(sharedProj, "CLAUDE.md"), "# Claude Project\nClaude-only instructions.\n");
writeFileSync(join(sharedProj, "AGENTS.md"), "# Agents Project\nCodex-and-shared instructions.\n");
writeFileSync(join(sharedProj, ".claude/rules/cr.md"), "Claude rule alpha.\n");
writeFileSync(join(sharedProj, ".codex/rules/r.md"), "Codex rule beta.\n");

// Per-side project directories for Manager / Org / Tasks scenarios.
const mgrProj = { ts: "/scratch/sc-mgr-ts", rs: "/scratch/sc-mgr-rs" };
mkdirSync(mgrProj.ts, { recursive: true });
mkdirSync(mgrProj.rs, { recursive: true });

for (const s of sides) {
  assert.equal((await s.api("/api/projects", "POST", { name: "sc-shared", path: sharedProj }))[0], 201);
  assert.equal((await s.api("/api/projects", "POST", { name: "sc-mgr", path: mgrProj[s.name] }))[0], 201);
}

// ===========================================================================
// 1. Ordinary Claude chat: sharing ON, dedup, live file edit, PPM memory,
//    sharing OFF->ON, slash command invalidation, and trace context_added parity
// ===========================================================================
{
  const created = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-shared/chat/sessions", "POST", {
      providerId: "claude",
      title: "Ordinary Claude",
    });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });

  const chats = await both((s) => openChat(s, "sc-shared", created[s.name], "claude"));
  try {
    // Turn 1: initial shared context (exact byte-for-byte match, ZERO normalization!)
    await both((s) => chats[s.name].send("turn-1-ordinary"));
    const t1 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    assert.equal(t1.ts.length, 1);
    assert.equal(t1.rs.length, 1);
    const p1Ts = splitSharedContext(t1.ts[0].content);
    const p1Rs = splitSharedContext(t1.rs[0].content);
    assert.equal(p1Ts.user, "turn-1-ordinary");
    assert.equal(p1Rs.user, "turn-1-ordinary");
    assert.ok(p1Ts.sharedContext, "TS must send <ppm-shared-context> on Turn 1");
    assert.equal(sansMemoryGuide(p1Rs.sharedContext), sansMemoryGuide(p1Ts.sharedContext), "Claude Turn 1 <ppm-shared-context> must match TS apart from the memory guide");
    assert.ok(p1Rs.sharedContext.includes("AGENTS.md"), "Claude receives AGENTS.md");
    assert.ok(p1Rs.sharedContext.includes(".codex/rules/r.md"), "Claude receives .codex/rules/r.md");
    assert.ok(!p1Rs.sharedContext.includes("CLAUDE.md"), "Claude excludes own CLAUDE.md");
    assert.ok(!p1Rs.sharedContext.includes(".claude/rules/cr.md"), "Claude excludes own .claude/rules");
    assert.ok(p1Rs.sharedContext.includes("<ppm_journal_guide>"), "includes journal guide");
    assert.ok(!p1Rs.sharedContext.includes("<ppm_memory_guide>"), "memory off -> no memory guide");

    // Verify session-trace.db context_added matches exact captured sharedContext on BOTH servers!
    const trace1 = await both((s) => readTraceContextRows(s, chats[s.name].getSessionId()));
    assert.equal(trace1.ts.length, 1, "TS recorded 1 context_added");
    assert.equal(trace1.rs.length, 1, "RS recorded 1 context_added");
    assert.deepEqual(trace1.rs[0], trace1.ts[0], "trace context_added row matches TS");
    assert.equal(trace1.rs[0].payload.text, p1Rs.sharedContext);
    assert.equal(trace1.rs[0].payload.via, "provider");
    assert.equal(trace1.rs[0].payload.chars, p1Rs.sharedContext.length);

    // Claude transcript history strips <ppm-shared-context> from user messages on both servers!
    const hist1 = await both(async (s) => {
      const [st, body] = await s.api(
        `/api/project/sc-shared/chat/sessions/${encodeURIComponent(chats[s.name].getSessionId())}/messages`,
      );
      assert.equal(st, 200, JSON.stringify(body));
      return body.data.messages.filter((m) => m.role === "user").map((m) => m.content);
    });
    assert.deepEqual(hist1.ts, ["turn-1-ordinary"], "TS history strips <ppm-shared-context>");
    assert.deepEqual(hist1.rs, ["turn-1-ordinary"], "RS history strips <ppm-shared-context>");
    console.log("PASS 1a Claude Turn 1 exact byte-for-byte <ppm-shared-context> + trace + history strip parity");

    // Turn 2: unchanged -> omitted on BOTH servers, same sessionId
    await both((s) => chats[s.name].send("turn-2-unchanged"));
    const t2 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    assert.equal(t2.ts.length, 2);
    assert.equal(t2.rs.length, 2);
    assert.equal(t2.ts[1].pid, t2.ts[0].pid, "TS warm stream reused");
    assert.equal(t2.rs[1].sessionId, t2.rs[0].sessionId, "RS session id preserved");
    assert.equal(splitSharedContext(t2.ts[1].content).sharedContext, null, "TS omits unchanged Turn 2");
    assert.equal(splitSharedContext(t2.rs[1].content).sharedContext, null, "RS omits unchanged Turn 2");
    assert.equal(t2.rs[1].content, "turn-2-unchanged");
    console.log("PASS 1b Claude Turn 2 unchanged dedup + session preserved");

    // Turn 3: modify AGENTS.md -> re-sent with updated content & new revision, same session id (and TS same PID!)
    writeFileSync(join(sharedProj, "AGENTS.md"), "# Agents Project\nCodex-and-shared instructions.\nUpdated line 2.\n");
    await both((s) => chats[s.name].send("turn-3-after-file-edit"));
    const t3 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    assert.equal(t3.ts.length, 3);
    assert.equal(t3.rs.length, 3);
    assert.equal(t3.ts[2].pid, t3.ts[0].pid, "TS stream NOT restarted on file change");
    assert.equal(t3.rs[2].sessionId, t3.rs[0].sessionId, "RS session id unchanged on file change");
    const p3Ts = splitSharedContext(t3.ts[2].content);
    const p3Rs = splitSharedContext(t3.rs[2].content);
    assert.ok(p3Rs.sharedContext?.includes("Updated line 2."), "updated AGENTS.md included");
    assert.notEqual(p3Rs.sharedContext, p1Rs.sharedContext, "revision changed");
    assert.equal(sansMemoryGuide(p3Rs.sharedContext), sansMemoryGuide(p3Ts.sharedContext), "Claude Turn 3 updated context matches TS apart from the memory guide");
    console.log("PASS 1c Claude Turn 3 file edit re-sent without restarting stream");

    // Turn 4: enable PPM memory + add a shared global memory -> sends PPM memory guide + <ppm_memory>
    for (const s of sides) {
      const [st] = await s.api("/api/memory/settings", "PUT", { enabled: true });
      assert.equal(st, 200);
      const memDir = join(s.home, "memory/global");
      mkdirSync(memDir, { recursive: true });
      writeFileSync(
        join(memDir, "m-sc-global.md"),
        "---\nid: m-sc-global\nname: Shared Preference\ndescription: Prefer concise diffs\ntype: feedback\nsource: ppm\ncreated: 2026-12-01T00:00:00Z\nupdated: 2026-12-01T00:00:00Z\n---\nKeep diffs surgical.\n",
      );
    }
    await both((s) => chats[s.name].send("turn-4-with-ppm-memory"));
    const t4 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    const p4Ts = splitSharedContext(t4.ts[3].content);
    const p4Rs = splitSharedContext(t4.rs[3].content);
    assert.ok(p4Rs.sharedContext?.includes("<ppm_memory_guide>"), "memory guide present");
    assert.ok(p4Rs.sharedContext?.includes("<ppm_memory>"), "memory list present");
    assert.ok(p4Rs.sharedContext?.includes("m-sc-global  Shared Preference — Prefer concise diffs"), "saved memory listed");
    assert.equal(sansMemoryGuide(p4Rs.sharedContext), sansMemoryGuide(p4Ts.sharedContext), "Claude Turn 4 PPM memory context matches TS apart from the memory guide");
    console.log("PASS 1d Claude Turn 4 PPM memory guide + <ppm_memory> parity apart from the memory guide");

    // Turn 5: toggle share_provider_context OFF -> omitted & snapshot forgotten; Turn 6 ON -> re-sent!
    for (const s of sides) {
      const [st] = await s.api("/api/settings/ai", "PUT", { share_provider_context: false });
      assert.equal(st, 200);
    }
    await both((s) => chats[s.name].send("turn-5-sharing-off"));
    const t5 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    assert.equal(splitSharedContext(t5.ts[4].content).sharedContext, null, "TS omits when sharing off");
    assert.equal(splitSharedContext(t5.rs[4].content).sharedContext, null, "RS omits when sharing off");

    for (const s of sides) {
      const [st] = await s.api("/api/settings/ai", "PUT", { share_provider_context: true });
      assert.equal(st, 200);
    }
    await both((s) => chats[s.name].send("turn-6-sharing-back-on"));
    const t6 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    const p6Ts = splitSharedContext(t6.ts[5].content);
    const p6Rs = splitSharedContext(t6.rs[5].content);
    assert.equal(p6Rs.sharedContext, p4Rs.sharedContext, "turning sharing back ON re-sends remembered block");
    assert.equal(sansMemoryGuide(p6Rs.sharedContext), sansMemoryGuide(p6Ts.sharedContext), "Turn 6 matches TS apart from the memory guide");
    console.log("PASS 1e Claude share_provider_context OFF forgets snapshot, ON re-sends");

    // Turn 7: slash command /compact skips prefix & invalidates snapshots; Turn 8 re-sends!
    await both((s) => chats[s.name].send("/compact"));
    const t7 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    assert.equal(t7.ts[6].content, "/compact", "TS passes /compact unprefixed");
    assert.equal(t7.rs[6].content, "/compact", "RS passes /compact unprefixed");

    await both((s) => chats[s.name].send("turn-8-after-slash"));
    const t8 = {
      ts: readCaptures(chats.ts.getSessionId()),
      rs: readCaptures(chats.rs.getSessionId()),
    };
    const p8Ts = splitSharedContext(t8.ts[7].content);
    const p8Rs = splitSharedContext(t8.rs[7].content);
    assert.ok(p8Rs.sharedContext, "after /compact slash invalidation, Turn 8 re-sends context");
    assert.equal(sansMemoryGuide(p8Rs.sharedContext), sansMemoryGuide(p8Ts.sharedContext), "Turn 8 matches TS apart from the memory guide");
    console.log("PASS 1f Claude /compact skips prefix and invalidates snapshot for next turn");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 2. Ordinary Codex chat: recipient exclusion (CLAUDE.md included, AGENTS.md excluded),
//    dedup, thread/compacted resend, error resend
// ===========================================================================
{
  const created = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-shared/chat/sessions", "POST", {
      providerId: "codex",
      title: "Ordinary Codex",
    });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  const chats = await both((s) => openChat(s, "sc-shared", created[s.name], "codex"));
  try {
    // Turn 1
    await both((s) => chats[s.name].send("codex-turn-1"));
    const c1 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(c1.ts.length, 1);
    assert.equal(c1.rs.length, 1);
    const p1Ts = splitSharedContext(c1.ts[0].content);
    const p1Rs = splitSharedContext(c1.rs[0].content);
    assert.ok(p1Rs.sharedContext?.includes("CLAUDE.md"), "Codex receives CLAUDE.md");
    assert.ok(p1Rs.sharedContext?.includes(".claude/rules/cr.md"), "Codex receives .claude/rules/cr.md");
    assert.ok(!p1Rs.sharedContext?.includes("AGENTS.md"), "Codex excludes AGENTS.md");
    assert.ok(!p1Rs.sharedContext?.includes(".codex/rules/r.md"), "Codex excludes .codex/rules");
    assert.equal(sansMemoryGuide(p1Rs.sharedContext), sansMemoryGuide(p1Ts.sharedContext), "Codex Turn 1 matches TS apart from the memory guide");

    // Turn 2 unchanged -> omitted
    await both((s) => chats[s.name].send("codex-turn-2-unchanged"));
    const c2 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(c2.ts[1].content).sharedContext, null);
    assert.equal(splitSharedContext(c2.rs[1].content).sharedContext, null);

    // Turn 3 triggers thread/compacted -> Turn 4 re-sends!
    await both((s) => chats[s.name].send("SC_COMPACT codex-turn-3"));
    await both((s) => chats[s.name].send("codex-turn-4-after-compact"));
    const c4 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p4Ts = splitSharedContext(c4.ts[3].content);
    const p4Rs = splitSharedContext(c4.rs[3].content);
    assert.ok(p4Rs.sharedContext, "Codex re-sends after thread/compacted");
    assert.equal(sansMemoryGuide(p4Rs.sharedContext), sansMemoryGuide(p4Ts.sharedContext), "Codex post-compaction matches TS apart from the memory guide");

    // Turn 5 triggers Codex error -> Turn 6 re-sends!
    await both((s) => chats[s.name].send("SC_ERROR codex-turn-5"));
    await both((s) => chats[s.name].send("codex-turn-6-after-error"));
    const c6 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p6Ts = splitSharedContext(c6.ts[5].content);
    const p6Rs = splitSharedContext(c6.rs[5].content);
    assert.ok(p6Rs.sharedContext, "Codex re-sends after error");
    assert.equal(sansMemoryGuide(p6Rs.sharedContext), sansMemoryGuide(p6Ts.sharedContext), "Codex post-error matches TS apart from the memory guide");
    console.log("PASS 2 Codex recipient exclusion, dedup, compaction resend, and error resend");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 3. Cursor chat: Turn 1 wrapped, Turn 2 unchanged omitted
// ===========================================================================
{
  const created = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-shared/chat/sessions", "POST", {
      providerId: "cursor",
      title: "Ordinary Cursor",
    });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  const chats = await both((s) => openChat(s, "sc-shared", created[s.name], "cursor"));
  try {
    await both((s) => chats[s.name].send("cursor-turn-1"));
    const cur1 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(cur1.ts.length, 1);
    assert.equal(cur1.rs.length, 1);
    const p1Ts = splitSharedContext(cur1.ts[0].content);
    const p1Rs = splitSharedContext(cur1.rs[0].content);
    assert.ok(p1Rs.sharedContext, "Cursor Turn 1 receives <ppm-shared-context>");
    assert.equal(sansMemoryGuide(p1Rs.sharedContext), sansMemoryGuide(p1Ts.sharedContext), "Cursor Turn 1 matches TS apart from the memory guide");

    await both((s) => chats[s.name].send("cursor-turn-2-unchanged"));
    const cur2 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(cur2.ts[1].content).sharedContext, null, "TS Cursor Turn 2 omits unchanged");
    assert.equal(splitSharedContext(cur2.rs[1].content).sharedContext, null, "RS Cursor Turn 2 omits unchanged");
    console.log("PASS 3 Cursor Turn 1 byte-for-byte + Turn 2 unchanged dedup");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 4. Antigravity chat: Turn 1 in session/new systemPrompt.append (NOT doubled in
//    session/prompt), Turn 2 unchanged omitted, Turn 3 file edit prefixed in
//    session/prompt without restarting ACP
// ===========================================================================
{
  const created = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-shared/chat/sessions", "POST", {
      providerId: "antigravity",
      title: "Ordinary Antigravity",
    });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  const chats = await both((s) => openChat(s, "sc-shared", created[s.name], "antigravity"));
  try {
    await both((s) => chats[s.name].send("agy-turn-1"));
    const a1 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(a1.ts.length, 2, "TS: session/new + session/prompt");
    assert.equal(a1.rs.length, 2, "RS: session/new + session/prompt");
    assert.equal(a1.ts[0].kind, "session/new");
    assert.equal(a1.rs[0].kind, "session/new");
    assert.ok(a1.rs[0].systemPromptAppend?.startsWith("<ppm-shared-context>\n"), "Antigravity puts Turn 1 context in systemPrompt.append");
    assert.equal(sansMemoryGuide(a1.rs[0].systemPromptAppend), sansMemoryGuide(a1.ts[0].systemPromptAppend), "Antigravity session/new systemPrompt.append matches TS apart from the memory guide");
    assert.equal(a1.ts[1].content, "agy-turn-1", "TS Turn 1 session/prompt is NOT double-wrapped");
    assert.equal(a1.rs[1].content, "agy-turn-1", "RS Turn 1 session/prompt is NOT double-wrapped");

    // Turn 2 unchanged -> plain prompt, same ACP PID
    await both((s) => chats[s.name].send("agy-turn-2-unchanged"));
    const a2 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(a2.rs[2].pid, a2.rs[0].pid, "RS ACP process reused");
    assert.equal(a2.ts[2].content, "agy-turn-2-unchanged");
    assert.equal(a2.rs[2].content, "agy-turn-2-unchanged");

    // Turn 3 file edit (CLAUDE.md, since Antigravity excludes its own AGENTS.md) -> prefixed into session/prompt WITHOUT restarting ACP!
    writeFileSync(join(sharedProj, "CLAUDE.md"), "# Claude Project\nClaude-only instructions.\nUpdated line 3 for agy.\n");
    await both((s) => chats[s.name].send("agy-turn-3-after-edit"));
    const a3 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(a3.rs[3].pid, a3.rs[0].pid, "RS ACP process NOT restarted on context change");
    const p3Ts = splitSharedContext(a3.ts[3].content);
    const p3Rs = splitSharedContext(a3.rs[3].content);
    assert.ok(p3Rs.sharedContext?.includes("Updated line 3 for agy."));
    assert.equal(sansMemoryGuide(p3Rs.sharedContext), sansMemoryGuide(p3Ts.sharedContext), "Antigravity Turn 3 prompt prefix matches TS apart from the memory guide");
    console.log("PASS 4 Antigravity session/new append + Turn 1 no-double + Turn 2 dedup + Turn 3 warm prompt prefix");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 5. Manager chat with rules: share_provider_context OFF still sends managerEntry,
//    rules edit re-sends WITHOUT restarting stream, compaction & error re-send,
//    and task news delivered ONCE then omitted
// ===========================================================================
let mgrSessionIds;
{
  for (const s of sides) {
    assert.equal((await s.api("/api/settings/ai", "PUT", { share_provider_context: false }))[0], 200);
  }
  mgrSessionIds = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-mgr/chat/sessions", "POST", {
      providerId: "claude",
      title: "Project Manager",
    });
    assert.equal(st, 201, JSON.stringify(body));
    const sid = body.data.id;
    assert.equal((await s.api("/api/assistant/managers/sc-mgr", "PUT", { sessionId: sid }))[0], 200);
    assert.equal(
      (await s.api("/api/assistant/managers/sc-mgr/rules", "PUT", { text: "Always verify tests before merging." }))[0],
      200,
    );
    return sid;
  });

  const chats = await both((s) => openChat(s, "sc-mgr", mgrSessionIds[s.name], "claude"));
  try {
    // Turn 1: managerEntry arrives even with share_provider_context=false!
    await both((s) => chats[s.name].send("mgr-turn-1"));
    const m1 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p1Ts = splitSharedContext(m1.ts[0].content);
    const p1Rs = splitSharedContext(m1.rs[0].content);
    assert.ok(p1Rs.sharedContext?.includes("Always verify tests before merging."), "manager rules delivered");
    assert.ok(!p1Rs.sharedContext?.includes("PPM provider sharing is enabled"), "sharing off -> no project sharing block");
    assert.equal(
      normText(p1Rs.sharedContext, [[mgrProj.rs, "<MGR>"]]),
      normText(p1Ts.sharedContext, [[mgrProj.ts, "<MGR>"]]),
      "Manager Turn 1 matches TS byte-for-byte",
    );

    // Turn 2 unchanged -> omitted, same session id
    await both((s) => chats[s.name].send("mgr-turn-2-unchanged"));
    const m2 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(m2.ts[1].content).sharedContext, null);
    assert.equal(splitSharedContext(m2.rs[1].content).sharedContext, null);
    assert.equal(m2.ts[1].pid, m2.ts[0].pid);
    assert.equal(m2.rs[1].sessionId, m2.rs[0].sessionId);

    // Turn 3: edit manager rules -> re-sent with same session id (and TS same PID!)
    for (const s of sides) {
      assert.equal(
        (await s.api("/api/assistant/managers/sc-mgr/rules", "PUT", {
          text: "Always verify tests before merging.\nCheck benchmarks too.",
        }))[0],
        200,
      );
    }
    await both((s) => chats[s.name].send("mgr-turn-3-rules-edited"));
    const m3 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(m3.ts[2].pid, m3.ts[0].pid, "TS stream kept alive across rules edit");
    assert.equal(m3.rs[2].sessionId, m3.rs[0].sessionId, "RS session id unchanged across rules edit");
    assert.equal(chats.rs.getSessionId(), mgrSessionIds.rs, "session id unchanged");
    const p3Ts = splitSharedContext(m3.ts[2].content);
    const p3Rs = splitSharedContext(m3.rs[2].content);
    assert.ok(p3Rs.sharedContext?.includes("Check benchmarks too."));
    assert.equal(
      normText(p3Rs.sharedContext, [[mgrProj.rs, "<MGR>"]]),
      normText(p3Ts.sharedContext, [[mgrProj.ts, "<MGR>"]]),
      "Manager Turn 3 edited rules match TS byte-for-byte",
    );

    // Turn 4 compaction -> Turn 5 re-sends managerEntry
    await both((s) => chats[s.name].send("SC_COMPACT mgr-turn-4"));
    await both((s) => chats[s.name].send("mgr-turn-5-after-compact"));
    const m5 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p5Ts = splitSharedContext(m5.ts[4].content);
    const p5Rs = splitSharedContext(m5.rs[4].content);
    assert.ok(p5Rs.sharedContext?.includes("Check benchmarks too."), "re-sent after compaction");
    assert.equal(
      normText(p5Rs.sharedContext, [[mgrProj.rs, "<MGR>"]]),
      normText(p5Ts.sharedContext, [[mgrProj.ts, "<MGR>"]]),
      "Manager post-compaction matches TS byte-for-byte",
    );

    // Turn 6 error -> Turn 7 re-sends managerEntry
    await both((s) => chats[s.name].send("SC_ERROR mgr-turn-6"));
    await both((s) => chats[s.name].send("mgr-turn-7-after-error"));
    const m7 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p7Ts = splitSharedContext(m7.ts[6].content);
    const p7Rs = splitSharedContext(m7.rs[6].content);
    assert.ok(p7Rs.sharedContext?.includes("Check benchmarks too."), "re-sent after error");
    assert.equal(
      normText(p7Rs.sharedContext, [[mgrProj.rs, "<MGR>"]]),
      normText(p7Ts.sharedContext, [[mgrProj.ts, "<MGR>"]]),
      "Manager post-error matches TS byte-for-byte",
    );

    // Turn 8: enable Tasks on sc-mgr and create a task -> task news delivered ONCE, Turn 9 omits it!
    for (const s of sides) {
      assert.equal((await s.api("/api/tasks/projects/sc-mgr/settings", "PUT", { enabled: true }))[0], 200);
      assert.equal((await s.api("/api/tasks", "POST", { project: "sc-mgr", title: "Ship shared context" }))[0], 200);
    }
    await both((s) => chats[s.name].send("mgr-turn-8-task-news"));
    const m8 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p8Ts = splitSharedContext(m8.ts[7].content);
    const p8Rs = splitSharedContext(m8.rs[7].content);
    assert.ok(p8Rs.sharedContext?.includes("Ship shared context"), "task news delivered to manager");
    assert.equal(
      normText(p8Rs.sharedContext, [[mgrProj.rs, "<MGR>"]]),
      normText(p8Ts.sharedContext, [[mgrProj.ts, "<MGR>"]]),
      "Manager Turn 8 task news matches TS byte-for-byte",
    );

    await both((s) => chats[s.name].send("mgr-turn-9-no-repeat-news"));
    const m9 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(m9.ts[8].content).sharedContext, null, "TS omits task news on next turn");
    assert.equal(splitSharedContext(m9.rs[8].content).sharedContext, null, "RS omits task news on next turn");
    console.log("PASS 5 Manager rules (sharing off, live edit no-restart, compaction, error, task news once)");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 6. Assistant chat: uiSummary + managersEntry + notebookEntry, NO project sharing
//    even when share_provider_context=true, notebook edit sends ONLY notebook,
//    emptying notebook sends NOTEBOOK_EMPTY_ENTRY once, uiSummary change sends ONLY ui
// ===========================================================================
{
  for (const s of sides) {
    assert.equal((await s.api("/api/settings/ai", "PUT", { share_provider_context: true }))[0], 200);
  }
  const noteIds = await both(async (s) => {
    const [st, body] = await s.api("/api/assistant/notes", "POST", { text: "User prefers concise replies." });
    assert.equal(st, 200, JSON.stringify(body));
    return body.data.note.id;
  });
  const asstIds = await both(async (s) => {
    const [st, body] = await s.api("/api/project/__assistant__/chat/sessions", "POST", {
      title: "Assistant SC",
      providerId: "claude",
    });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });

  const ui1 = {
    project: "sc-mgr",
    layout: "desktop",
    panels: [
      {
        area: "grid",
        focused: true,
        tabs: [
          { type: "editor", title: "main.rs", active: true },
          { type: "terminal", title: "bash", active: false },
        ],
        more: 0,
      },
    ],
    windows: [{ kind: "browser", title: "Docs", state: "normal" }],
  };
  const ui2 = {
    project: "sc-shared",
    layout: "phone",
    panels: [{ area: "dock", focused: true, tabs: [{ type: "chat", title: "Assistant", active: true }], more: 0 }],
    windows: [],
  };

  const chats = await both((s) => openChat(s, "__assistant__", asstIds[s.name], "claude"));
  try {
    // Turn 1: ui + managersEntry + notebookEntry, NO project sharing!
    await both((s) => chats[s.name].send("asst-turn-1", { uiSummary: ui1 }));
    const a1 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p1Ts = splitSharedContext(a1.ts[0].content);
    const p1Rs = splitSharedContext(a1.rs[0].content);
    assert.ok(p1Rs.sharedContext?.includes("Current project:"), "includes uiSummary");
    assert.ok(p1Rs.sharedContext?.includes("Manager chats (written by PPM):"), "includes managersEntry");
    assert.ok(p1Rs.sharedContext?.includes("User prefers concise replies."), "includes notebookEntry");
    assert.ok(!p1Rs.sharedContext?.includes("PPM provider sharing is enabled"), "Assistant NEVER gets project sharing");
    const normAsst = (txt, side) =>
      normText(txt, [
        [mgrSessionIds[side], "<MGR_SID>"],
        [mgrProj[side], "<MGR>"],
        [`#${noteIds[side]}`, "#<NOTE_ID>"],
      ]);
    assert.equal(normAsst(p1Rs.sharedContext, "rs"), normAsst(p1Ts.sharedContext, "ts"), "Assistant Turn 1 matches TS byte-for-byte");

    // Verify trace context_added matches exact captured sharedContext on Assistant too!
    const traceA = await both((s) => readTraceContextRows(s, chats[s.name].getSessionId()));
    assert.equal(traceA.ts.length, 1);
    assert.equal(traceA.rs.length, 1);
    assert.equal(traceA.rs[0].payload.text, p1Rs.sharedContext);
    assert.equal(traceA.ts[0].payload.text, p1Ts.sharedContext);

    // Turn 2: same uiSummary & unchanged state -> omitted!
    await both((s) => chats[s.name].send("asst-turn-2-unchanged", { uiSummary: ui1 }));
    const a2 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(a2.ts[1].content).sharedContext, null);
    assert.equal(splitSharedContext(a2.rs[1].content).sharedContext, null);

    // Turn 3: edit notebook note -> ONLY notebookEntry re-sent!
    for (const s of sides) {
      assert.equal(
        (await s.api(`/api/assistant/notes/${noteIds[s.name]}`, "PATCH", { text: "User prefers bullet points." }))[0],
        200,
      );
    }
    await both((s) => chats[s.name].send("asst-turn-3-note-edited", { uiSummary: ui1 }));
    const a3 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p3Ts = splitSharedContext(a3.ts[2].content);
    const p3Rs = splitSharedContext(a3.rs[2].content);
    assert.ok(p3Rs.sharedContext?.includes("User prefers bullet points."));
    assert.ok(!p3Rs.sharedContext?.includes("Current project:"), "unchanged ui NOT resent");
    assert.ok(!p3Rs.sharedContext?.includes("Manager chats (written by PPM):"), "unchanged managers NOT resent");
    assert.equal(normAsst(p3Rs.sharedContext, "rs"), normAsst(p3Ts.sharedContext, "ts"), "Assistant Turn 3 matches TS byte-for-byte");

    // Turn 4: delete all notes -> NOTEBOOK_EMPTY_ENTRY sent ONCE; Turn 5 omits it!
    for (const s of sides) {
      assert.equal((await s.api(`/api/assistant/notes/${noteIds[s.name]}`, "DELETE"))[0], 200);
    }
    await both((s) => chats[s.name].send("asst-turn-4-note-emptied", { uiSummary: ui1 }));
    const a4 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p4Ts = splitSharedContext(a4.ts[3].content);
    const p4Rs = splitSharedContext(a4.rs[3].content);
    assert.ok(p4Rs.sharedContext?.includes("empty"), "empty-notebook sentinel sent");
    assert.equal(sansMemoryGuide(p4Rs.sharedContext), sansMemoryGuide(p4Ts.sharedContext), "Assistant Turn 4 empty notebook matches TS apart from the memory guide");

    await both((s) => chats[s.name].send("asst-turn-5-still-empty", { uiSummary: ui1 }));
    const a5 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(a5.ts[4].content).sharedContext, null, "TS omits empty sentinel on repeat");
    assert.equal(splitSharedContext(a5.rs[4].content).sharedContext, null, "RS omits empty sentinel on repeat");

    // Turn 6: change uiSummary -> ONLY ui re-sent!
    await both((s) => chats[s.name].send("asst-turn-6-ui-changed", { uiSummary: ui2 }));
    const a6 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p6Ts = splitSharedContext(a6.ts[5].content);
    const p6Rs = splitSharedContext(a6.rs[5].content);
    assert.ok(p6Rs.sharedContext?.includes("phone layout"));
    assert.equal(sansMemoryGuide(p6Rs.sharedContext), sansMemoryGuide(p6Ts.sharedContext), "Assistant Turn 6 uiSummary change matches TS apart from the memory guide");
    console.log("PASS 6 Assistant uiSummary, managers, notebook edit/empty sentinel, no project sharing");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 7. Org chart enabled: layered global + project rules, managerEntry uses rules:false,
//    and clearing all org rules sends ORG_RULES_EMPTY_ENTRY once
// ===========================================================================
{
  for (const s of sides) {
    assert.equal((await s.api("/api/settings/ai", "PUT", { share_provider_context: false }))[0], 200);
    assert.equal((await s.api("/api/org/settings", "PUT", { enabled: true }))[0], 200);
    assert.equal(
      (await s.api("/api/org/rules/layer", "PUT", { kind: "global", id: "*", text: "Global org rule one." }))[0],
      200,
    );
  }
  const orgChatIds = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-mgr/chat/sessions", "POST", {
      providerId: "claude",
      title: "Org Manager",
    });
    assert.equal(st, 201, JSON.stringify(body));
    const sid = body.data.id;
    assert.equal((await s.api("/api/assistant/managers/sc-mgr", "PUT", { sessionId: sid }))[0], 200);
    return sid;
  });

  const chats = await both((s) => openChat(s, "sc-mgr", orgChatIds[s.name], "claude"));
  try {
    // Turn 1: managerEntry (rules:false) + orgEntry (global + project rules)
    await both((s) => chats[s.name].send("org-turn-1"));
    const o1 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p1Ts = splitSharedContext(o1.ts[0].content);
    const p1Rs = splitSharedContext(o1.rs[0].content);
    assert.ok(p1Rs.sharedContext?.includes("Global org rule one."), "global org layer delivered");
    assert.ok(p1Rs.sharedContext?.includes("Check benchmarks too."), "project org layer delivered");
    assert.equal(
      normText(p1Rs.sharedContext, [[mgrProj.rs, "<MGR>"]]),
      normText(p1Ts.sharedContext, [[mgrProj.ts, "<MGR>"]]),
      "Org Turn 1 matches TS byte-for-byte",
    );

    // Turn 2 unchanged -> omitted
    await both((s) => chats[s.name].send("org-turn-2-unchanged"));
    const o2 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(o2.ts[1].content).sharedContext, null);
    assert.equal(splitSharedContext(o2.rs[1].content).sharedContext, null);

    // Turn 3: clear both global & project rules -> ORG_RULES_EMPTY_ENTRY sent once!
    for (const s of sides) {
      assert.equal((await s.api("/api/org/rules/layer", "PUT", { kind: "global", id: "*", text: "" }))[0], 200);
      assert.equal((await s.api("/api/assistant/managers/sc-mgr/rules", "PUT", { text: "" }))[0], 200);
    }
    await both((s) => chats[s.name].send("org-turn-3-cleared"));
    const o3 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    const p3Ts = splitSharedContext(o3.ts[2].content);
    const p3Rs = splitSharedContext(o3.rs[2].content);
    assert.ok(p3Rs.sharedContext?.includes("no layer holds a rule for you now"), "empty org rules sentinel sent");
    assert.equal(sansMemoryGuide(p3Rs.sharedContext), sansMemoryGuide(p3Ts.sharedContext), "Org Turn 3 empty sentinel matches TS apart from the memory guide");

    // Turn 4 still empty -> omitted!
    await both((s) => chats[s.name].send("org-turn-4-still-empty"));
    const o4 = { ts: readCaptures(chats.ts.getSessionId()), rs: readCaptures(chats.rs.getSessionId()) };
    assert.equal(splitSharedContext(o4.ts[3].content).sharedContext, null);
    assert.equal(splitSharedContext(o4.rs[3].content).sharedContext, null);
    console.log("PASS 7 Org layered rules + empty-rules sentinel exact parity");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

// ===========================================================================
// 8. Symlink confinement deviation: project sources must never read outside
//    their allowed root via file or directory symlinks, while in-root symlinks
//    and explicitly configured user roots (e.g. CODEX_HOME) continue to work.
//    (Pinned TS uses realpathSync without root confinement and leaks them.)
// ===========================================================================
{
  const outsideRoot = "/scratch/sc-outside-secret";
  const outsideRules = join(outsideRoot, "rules");
  const confinedProj = "/scratch/sc-confined-proj";
  const userCodexAgents = "/scratch/codex/AGENTS.md";
  mkdirSync(outsideRules, { recursive: true });
  writeFileSync(join(outsideRoot, "leak.md"), "OUTSIDE_FILE_DO_NOT_LEAK\n");
  writeFileSync(join(outsideRules, "dir-leak.md"), "OUTSIDE_DIR_DO_NOT_LEAK\n");
  writeFileSync(userCodexAgents, "EXPLICIT_USER_CODEX_RULE\n");

  mkdirSync(join(confinedProj, ".codex"), { recursive: true });
  mkdirSync(join(confinedProj, ".cursor/rules"), { recursive: true });
  writeFileSync(join(confinedProj, "CLAUDE.md"), "IN_ROOT_SYMLINK_CLAUDE\n");
  writeFileSync(join(confinedProj, ".cursor/rules/ok.md"), "SAFE_IN_PROJECT_RULE\n");
  symlinkSync("CLAUDE.md", join(confinedProj, "GEMINI.md"));
  symlinkSync(join(outsideRoot, "leak.md"), join(confinedProj, "AGENTS.md"));
  symlinkSync(outsideRules, join(confinedProj, ".codex/rules"));

  try {
    for (const s of sides) {
      assert.equal((await s.api("/api/settings/ai", "PUT", { share_provider_context: true }))[0], 200);
      assert.equal((await s.api("/api/projects", "POST", { name: "sc-confined", path: confinedProj }))[0], 201);
    }
    const created = await both(async (s) => {
      const [st, body] = await s.api("/api/project/sc-confined/chat/sessions", "POST", {
        providerId: "claude",
        title: "Confined Claude",
      });
      assert.equal(st, 201, JSON.stringify(body));
      return body.data.id;
    });
    const chats = await both((s) => openChat(s, "sc-confined", created[s.name], "claude"));
    try {
      await both((s) => chats[s.name].send("confined-turn-1"));
      const cap = {
        ts: readCaptures(chats.ts.getSessionId()),
        rs: readCaptures(chats.rs.getSessionId()),
      };
      const tsCtx = splitSharedContext(cap.ts[0].content).sharedContext ?? "";
      const rsCtx = splitSharedContext(cap.rs[0].content).sharedContext ?? "";

      // Rust refuses both escaping file & directory symlinks while preserving in-root + explicit user roots.
      assert.ok(!rsCtx.includes("OUTSIDE_FILE_DO_NOT_LEAK"), `Rust leaked outside file symlink:\n${rsCtx}`);
      assert.ok(!rsCtx.includes("OUTSIDE_DIR_DO_NOT_LEAK"), `Rust leaked outside dir symlink:\n${rsCtx}`);
      assert.ok(!rsCtx.includes(outsideRoot), `Rust leaked outside path:\n${rsCtx}`);
      assert.ok(rsCtx.includes("SAFE_IN_PROJECT_RULE"), "Rust keeps regular project rules");
      assert.ok(rsCtx.includes("IN_ROOT_SYMLINK_CLAUDE"), "Rust keeps in-root symlink GEMINI.md -> CLAUDE.md");
      assert.ok(rsCtx.includes("EXPLICIT_USER_CODEX_RULE"), "Rust keeps explicitly configured CODEX_HOME/AGENTS.md");

      // Document the pinned TS deviation live: TS realpathSync follows escaping symlinks outside project root.
      assert.ok(tsCtx.includes("OUTSIDE_FILE_DO_NOT_LEAK"), "pinned TS follows escaping file symlink");
      assert.ok(tsCtx.includes("OUTSIDE_DIR_DO_NOT_LEAK"), "pinned TS follows escaping dir symlink");
      console.log("PASS 8 Symlink confinement: Rust blocks outside file/dir symlinks while keeping in-root + explicit user roots (deviation vs pinned TS)");
    } finally {
      chats.ts.close();
      chats.rs.close();
    }
  } finally {
    rmSync(userCodexAgents, { force: true });
  }
}

// ===========================================================================
// 9. Size budget deviation (ppm/253): rule files the reference cuts or drops
//    reach Codex, and what does not fit is named
// ===========================================================================
{
  const proj = "/scratch/sc-budget-proj";
  mkdirSync(join(proj, ".agents/rules"), { recursive: true });
  const sized = (tail, bytes) => "x".repeat(bytes - tail.length) + tail;
  writeFileSync(join(proj, "CLAUDE.md"), "PROJECT_DOC_START\n" + "p".repeat(5000));
  writeFileSync(join(proj, ".agents/rules/a.md"), sized("END_OF_A", 5000));
  writeFileSync(join(proj, ".agents/rules/b.md"), sized("END_OF_B", 7000));
  writeFileSync(join(proj, ".agents/rules/c.md"), sized("END_OF_C", 9000));
  writeFileSync(join(proj, ".agents/rules/d.md"), sized("END_OF_D", 8000));
  for (const s of sides) {
    assert.equal((await s.api("/api/projects", "POST", { name: "sc-budget", path: proj }))[0], 201);
  }
  const created = await both(async (s) => {
    const [st, body] = await s.api("/api/project/sc-budget/chat/sessions", "POST", {
      providerId: "codex",
      title: "Budget Codex",
    });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  const chats = await both((s) => openChat(s, "sc-budget", created[s.name], "codex"));
  try {
    await both((s) => chats[s.name].send("budget-turn-1"));
    const tsCtx = splitSharedContext(readCaptures(chats.ts.getSessionId())[0].content).sharedContext ?? "";
    const rsCtx = splitSharedContext(readCaptures(chats.rs.getSessionId())[0].content).sharedContext ?? "";
    assert.ok(rsCtx.includes("END_OF_A") && rsCtx.includes("END_OF_B"), "Rust carries the rule files whole");
    assert.ok(rsCtx.includes("PROJECT_DOC_START"), "Rust keeps an excerpt of the project's document");
    assert.ok(rsCtx.includes("Not included whole; read the file before relying on it:"), "Rust names what is missing");
    assert.match(rsCtx, /c\.md": first \d+ of 9000 bytes/);
    assert.match(rsCtx, /d\.md": left out \(8000 bytes\)/);
    assert.ok(!tsCtx.includes("END_OF_A"), "pinned TS cuts a rule file at 4,000 bytes");
    assert.ok(!tsCtx.includes("Not included whole"), "pinned TS names nothing");
    console.log("PASS 9 Size budget: rule files reach Codex whole, the rest is named (deviation vs pinned TS)");
  } finally {
    chats.ts.close();
    chats.rs.close();
  }
}

console.log("ALL p8-shared-context checks PASSED");
