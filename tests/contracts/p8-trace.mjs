// Paired fixture: what each server writes into session-trace.db for chats run through fake providers. Nothing is seeded:
// every row compared was written by the server while the chat ran. Runs in the p5-accounts namespace (fake Claude CLI keyed
// on the account's API key, fake Codex app-server keyed on its CODEX_HOME).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

const listeners = [
  [Number(process.env.PPM_TS_PORT || 8305), process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [Number(process.env.PPM_RS_PORT || 8303), process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];
const clients = listeners.map(([port, home, file, query]) => {
  assert(home?.startsWith("/scratch/"), "run in the scratch namespace");
  const db = new Database(join(home, file), { readonly: true });
  const { token } = db.query(query).get();
  db.close();
  const request = async (path, method, body) => {
    const r = await fetch("http://127.0.0.1:" + port + path, { method, headers: { "Content-Type": "application/json", Authorization: "Bearer " + token }, body: body === undefined ? undefined : JSON.stringify(body) });
    return [r.status, await r.json()];
  };
  return Object.assign(request, { password: token, port, home });
});
for (const c of clients) {
  const root = mkdtempSync(join(tmpdir(), "trace-"));
  assert.equal((await c("/api/projects", "POST", { name: "trace-test", path: root }))[0], 201);
  // One account per provider, so both servers hand the CLIs the same fixture credentials.
  assert.equal((await c("/api/accounts", "POST", { apiKey: "fixture-alice", label: "alice" }))[0], 200);
  assert.equal((await c("/api/codex-accounts/api-key", "POST", { apiKey: "fixture-room", label: "room" }))[0], 201);
}
const route = "/api/project/trace-test/chat/sessions";
const PIXEL = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

/** One turn on one server, driven as the browser drives it; resolves once the turn is over. */
async function turn(c, session, content, provider, opts = {}) {
  const ws = new WebSocket("ws://127.0.0.1:" + c.port + "/ws/project/" + (opts.project ?? "trace-test") + "/chat/" + session + "?providerId=" + provider + "&token=" + encodeURIComponent(c.password));
  try {
    return await new Promise((resolve, reject) => {
      let sent = false, finish = null;
      const end = () => { clearTimeout(timer); resolve(session); };
      const timer = setTimeout(() => reject(Error("Timeout on " + c.port + " " + content)), 60000);
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        opts.frames?.push(f);
        if (f.type === "session_migrated") session = f.newSessionId;
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(),
            ...(opts.image ? { images: [{ mediaType: "image/png", data: PIXEL }] } : {}), ...(opts.mode ? { permissionMode: opts.mode } : {}) }));
          if (opts.cancelAfter) setTimeout(() => ws.send(JSON.stringify({ type: "cancel" })), opts.cancelAfter);
        }
        if (f.type === "approval_request" && f.tool === "ppm:vault") opts.onVault(f).catch(reject);
        else if (f.type === "approval_request") ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved: true }));
        if (f.type === "done" && !finish) finish = setTimeout(end, provider === "codex" ? 500 : 300);
        if (f.type === "phase_changed" && f.phase === "idle" && opts.cancelAfter && !finish) finish = setTimeout(end, 300);
      };
    });
  } finally { ws.close(); }
}

/**
 * The session's trace as the server wrote it, ready to compare: ids, times and anything random replaced by the order they
 * first appear in, so two servers' rows match when they say the same thing.
 */
async function traceOf(c, session) {
  await Bun.sleep(600); // past the reference's 250 ms batching
  const db = new Database(join(c.home, "session-trace.db"), { readonly: true });
  try {
    const root = db.query("SELECT trace_id FROM trace_aliases WHERE alias_id = ?").get(session)?.trace_id ?? session;
    const aliases = db.query("SELECT alias_id FROM trace_aliases WHERE trace_id = ? ORDER BY alias_id").all(root).map((r) => r.alias_id);
    const stored = db.query("SELECT seq, turn_id, source, origin, provider_id, ref_id, type, payload_json FROM session_events WHERE trace_id = ? ORDER BY seq").all(root);
    stored.forEach((r, i) => assert.equal(r.seq, i + 1, "seq runs 1..n"));
    // A turn's `turn_started` reaches the reference by another path than the stream (Claude's prompt hook, Codex's
    // turn/start answer) and races the rows around it: its position inside its turn is not compared, its presence and
    // contents are. It is moved to just after the turn's first row, on both servers.
    const rows = stored.filter((r) => r.type !== "turn_started" || r.turn_id === null);
    for (const r of stored.filter((r) => r.type === "turn_started" && r.turn_id !== null)) {
      const first = rows.findIndex((x) => x.turn_id === r.turn_id);
      rows.splice(first === -1 ? rows.length : first + 1, 0, r);
    }
    const names = new Map();
    const name = (v) => { if (!names.has(v)) names.set(v, "#" + names.size); return names.get(v); };
    name(root);
    const ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
    const scrub = (v) => {
      if (typeof v === "string") return ID.test(v) || v === root ? name(v) : v;
      if (Array.isArray(v)) return v.map(scrub);
      // Request and account ids are each server's own (a CLI's request id, a generated one): named by order too.
      if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k,
        k === "costUsd" || k === "durationMs" ? "<n>" : (k === "requestId" || k === "accountId") && typeof x === "string" ? name(x) : scrub(x)]));
      return v;
    };
    return {
      aliases: aliases.map(name),
      rows: rows.map((r) => [r.turn_id === null ? null : name(r.turn_id), r.source, r.origin, r.provider_id, r.ref_id, r.type, scrub(JSON.parse(r.payload_json))]),
    };
  } finally { db.close(); }
}

const failures = [];
async function scenario(name, provider, steps, project = "trace-test") {
  const settled = await Promise.allSettled(clients.map(async (c) => {
    const [, made] = await c("/api/project/" + project + "/chat/sessions", "POST", { providerId: provider });
    let session = made.data.id;
    for (const step of steps) session = typeof step === "function" ? await step(c, session) : await turn(c, session, step[0], provider, step[1]);
    return { session: session === made.data.id ? "same" : "renamed", ...(await traceOf(c, session)) };
  }));
  console.log("trace transcript", name, JSON.stringify(settled.map((r) => r.value ?? String(r.reason))).slice(0, 20000));
  try {
    const runs = settled.map((r) => { if (r.status === "rejected") throw r.reason; return r.value; });
    assert(runs[0].rows.length > 0, "the reference wrote rows");
    assert.deepEqual(runs[1], runs[0], name);
    console.log("PASS", name);
  } catch (e) {
    console.log("FAIL", name, String(e.message).split("\n")[0]);
    failures.push(name);
  }
}

await scenario("one Claude turn", "claude", [["trace-plain", {}]]);
await scenario("two Claude turns", "claude", [["trace-plain", {}], ["trace-again", {}]]);
await scenario("a Claude turn with an image", "claude", [["trace-image", { image: true }]]);
await scenario("a Claude turn ending in an error", "claude", [["fixture-trace-error", {}]]);
await scenario("a Claude turn with an approved tool", "claude", [["fixture-trace-approval", { mode: "default" }]]);
await scenario("a Claude turn stopped by the user", "claude", [["pause-account-turn trace", { cancelAfter: 700 }]]);
// The same answer read back through the timeline route, compared as the bytes each server sent: the oversized row is an
// object on the wire, its head ending in the escaped first half of the emoji the cut went through.
const wire = new Map();
await scenario("a Claude answer longer than a trace row", "claude", [["trace-long", {}], async (c, session) => {
  await Bun.sleep(600);
  const r = await fetch("http://127.0.0.1:" + c.port + "/api/trace/sessions/" + session, { headers: { Authorization: "Bearer " + c.password } });
  wire.set(c, await r.text());
  return session;
}]);
try {
  const cut = (c) => {
    const found = wire.get(c)?.match(/"payload":(\{"type":"text","truncated":true,"originalChars":\d+,"head":".*?aaaa\\ud83d"\})\}/s);
    assert(found, "the timeline on " + c.port + " sends the oversized row as an object ending in \\ud83d: " + wire.get(c)?.slice(0, 300));
    return found[1];
  };
  assert.equal(cut(clients[1]), cut(clients[0]), "the oversized row is sent byte for byte as the reference sends it");
  const row = (c) => JSON.parse(wire.get(c)).data.events.find((e) => e.type === "text").payload;
  assert.deepEqual(row(clients[1]), row(clients[0]));
  assert.equal(typeof row(clients[1]), "object");
  console.log("PASS the timeline route sends the oversized row as the reference does");
} catch (e) {
  console.log("FAIL the timeline route sends the oversized row as the reference does", String(e.message).split("\n")[0]);
  failures.push("timeline wire");
}
// An Assistant chat whose provider session a permissions change restarts while idle: one `turn_aborted`, and the next
// message opens a fresh run (no `priority`, the account rows again) instead of following up the torn-down one.
const assistant = { project: "__assistant__" };
await scenario("an Assistant chat restarted for new permissions", "claude", [["trace-plain", assistant], ["trace-again", assistant], async (c, session) => {
  const [, got] = await c("/api/assistant/settings");
  const settings = got.data.settings ?? got.data;
  const flipped = settings.permission_mode === "full" ? "ask" : "full";
  const [status] = await c("/api/assistant/settings", "PUT", { ...settings, permission_mode: flipped, act_on_own: flipped === "full" });
  assert.equal(status, 200, "the settings save");
  for (let i = 0; i < 60; i++) {
    const db = new Database(join(c.home, "session-trace.db"), { readonly: true });
    const aborted = db.query("SELECT COUNT(*) AS n FROM session_events WHERE type = 'turn_aborted' AND trace_id = coalesce((SELECT trace_id FROM trace_aliases WHERE alias_id = ?1), ?1)").get(session).n;
    db.close();
    if (aborted > 0) break;
    await Bun.sleep(100);
  }
  return session;
}, ["trace-plain", assistant], ["trace-again", assistant]], "__assistant__");
rmSync("/scratch/turn-started", { force: true });
await scenario("one Codex turn (renamed thread)", "codex", [["trace-codex", {}]]);
await scenario("two Codex turns", "codex", [["trace-codex", {}], ["trace-codex-again", {}]]);
await scenario("a Codex turn refused for its usage limit", "codex", [["fixture-codex-limit trace", {}]]);
// A turn codex fails for a model the account cannot use: an error that is no account refusal ends it with nothing answered.
// The browser is shown the error and the turn's stop, and the trace holds the error row before the `done`, which is what
// every reader of how the turn ended (session tools, restart news, work stats) goes by.
const modelRefused = (prompt) => async (c, session) => {
  const frames = [];
  session = await turn(c, session, prompt, "codex", { frames });
  const errors = frames.filter((f) => f.type === "error");
  assert.equal(errors.length, 1, c.port + " shows one error: " + JSON.stringify(frames.map((f) => f.type)));
  assert.match(errors[0].message, /model is not supported/, c.port + " shows the error");
  assert.match(frames.find((f) => f.type === "turn_stop")?.stop?.message ?? "", /model is not supported/, c.port + " sends the turn's stop");
  return session;
};
await scenario("a Codex turn failed for a model the account cannot use", "codex", [modelRefused("fixture-codex-model trace")]);
await scenario("a Codex turn failed for a model, no error on turn/completed", "codex", [modelRefused("fixture-codex-model-bare trace")]);
// A retry notice carrying a key, over 256 characters, the turn recovers from: the notice is redacted and cut to 256 as the
// reference's mapper does (the trace rows are compared too), and nothing reads as an error.
await scenario("a Codex retry notice with a key in it", "codex", [async (c, session) => {
  const frames = [];
  session = await turn(c, session, "fixture-codex-retry-key trace", "codex", { frames });
  const notice = frames.find((f) => f.type === "status_update")?.message ?? "";
  assert(notice.startsWith("Reconnecting... 1/5 key sk-*** xxx") && notice.endsWith("… [truncated 75 chars]"), c.port + " notice: " + notice);
  assert.equal(frames.filter((f) => f.type === "error" || f.type === "turn_stop").length, 0, c.port + " no error");
  return session;
}]);

/**
 * Where this server deliberately differs, each side's frames are checked on their own rather than compared: the reference
 * never reads `turn.error` on a failed `turn/completed`, so an error that only arrives there (or a second one after output)
 * is shown and fails the turn here only. Neither side may ever send a key.
 */
async function sides(name, prompt, check) {
  const settled = await Promise.allSettled(clients.map(async (c, i) => {
    const [, made] = await c("/api/project/trace-test/chat/sessions", "POST", { providerId: "codex" });
    const frames = [];
    await turn(c, made.data.id, prompt, "codex", { frames });
    assert(!JSON.stringify(frames).includes("sk-fixtureFAKE"), c.port + " sent the key");
    check(c, frames, i === 1);
  }));
  const failed = settled.find((r) => r.status === "rejected");
  if (failed) { console.log("FAIL", name, String(failed.reason?.message).split("\n")[0]); failures.push(name); }
  else console.log("PASS", name);
}
const typesOf = (frames) => JSON.stringify(frames.map((f) => f.type));
await sides("a failed Codex turn whose only error is on turn/completed (redacted, rust shows it)", "fixture-codex-completed-only trace", (c, frames, rust) => {
  const errors = frames.filter((f) => f.type === "error").map((f) => f.message);
  const stops = frames.filter((f) => f.type === "turn_stop").map((f) => f.stop.message);
  assert.deepEqual(errors, rust ? ["stream lost with key sk-***"] : [], c.port + " errors " + typesOf(frames));
  assert.deepEqual(stops, rust ? ["stream lost with key sk-***"] : [], c.port + " stops");
});
await sides("an error, then output, then a failed turn/completed naming another error", "fixture-codex-model-then-other trace", (c, frames, rust) => {
  const errors = frames.filter((f) => f.type === "error").map((f) => f.message.slice(0, 30));
  const stops = frames.filter((f) => f.type === "turn_stop").map((f) => f.stop.message);
  // Both show the first error once; only this server shows the second, which then stands as the turn's stop.
  assert.equal(errors.length, rust ? 2 : 1, c.port + " error frames " + typesOf(frames));
  assert.match(errors[0], /^400 invalid_request_error/);
  if (rust) assert.equal(errors[1], "stream disconnected before com");
  assert.deepEqual(stops, rust ? ["stream disconnected before completion"] : [], c.port + " stops");
});

// A vault value the model has been given and repeats in a later turn of a renamed Codex chat. The value is read through the
// chat's own session tools (as the model would call vault_read) and the card is approved; the next turn's answer repeats it
// beside a public tag. The stored rows must carry the item's name in its place, the public tag as it was.
const VAULT_PASSWORD = "TraceVaultPass!2026", HELD = "SYNTH-TRACE-5521", PUBLIC_TAG = "SYNTH-PUB-TRACE-0042";
const vaultItems = new Map();
for (const c of clients) {
  assert.equal((await c("/api/vault/tiers/secure/enable", "POST", { password: VAULT_PASSWORD }))[0], 200);
  const [status, made] = await c("/api/vault/items", "POST", { tier: "secure", name: "Trace key", kind: "other", value: HELD, password: VAULT_PASSWORD });
  assert.equal(status, 200);
  vaultItems.set(c, made.data.id);
  assert.equal((await c("/api/settings/ai", "PUT", { ppm_tools: { vault_read: true } }))[0], 200);
}
/** A turn whose model reads the vault item mid-turn; the card it raises is approved as the user would, with the password. */
const readVault = (c, session) => {
  writeFileSync("/scratch/vault-request-" + session + ".json", JSON.stringify({ item: vaultItems.get(c), tag: PUBLIC_TAG }));
  return turn(c, session, "trace-codex-vault", "codex", { onVault: async (card) => {
    const [status] = await c("/api/vault/cards/" + card.requestId, "POST", { approved: true, itemIds: [vaultItems.get(c)], mode: "once", password: VAULT_PASSWORD });
    assert.equal(status, 200, "card answer on " + c.port);
  } });
};
const heldRows = async (c, session) => {
  await Bun.sleep(600);
  const db = new Database(join(c.home, "session-trace.db"), { readonly: true });
  try {
    const root = db.query("SELECT trace_id FROM trace_aliases WHERE alias_id = ?").get(session)?.trace_id ?? session;
    return db.query("SELECT payload_json FROM session_events WHERE trace_id = ?").all(root).map((r) => r.payload_json).join("\n");
  } finally { db.close(); }
};
await scenario("a vault value repeated in a later turn of a renamed Codex chat", "codex", [["trace-codex", {}], readVault, async (c, session) => {
  session = await turn(c, session, "trace-codex-echo", "codex");
  const stored = await heldRows(c, session);
  assert(!stored.includes(HELD) && !/synth-trace-5521/i.test(stored), "the value is not stored on " + c.port);
  assert(stored.includes("the key is [vault:Trace key] and the tag is " + PUBLIC_TAG), "the name replaces it and the public tag stays on " + c.port);
  return session;
}]);

// This server only: a writer that cannot write. The reference writes synchronously, so a locked file stalls its event
// loop instead (docs/deviations.md, "Session trace, chat runs"); here the chat goes on, the server keeps answering, rows
// that cannot be stored are dropped, and once the file is free again the next turn is written.
{
  const rust = clients[1];
  try {
    const [, made] = await rust(route, "POST", { providerId: "claude" });
    const lock = new Database(join(rust.home, "session-trace.db"));
    lock.exec("BEGIN EXCLUSIVE");
    let held = 0;
    try {
      const started = Date.now();
      const answering = (async () => { const t = Date.now(); assert.equal((await rust("/api/projects", "GET"))[0], 200); return Date.now() - t; })();
      await turn(rust, made.data.id, "trace-locked", "claude");
      held = Date.now() - started;
      assert((await answering) < 1000, "the server answers while its trace file is locked");
      // A new chat's first message used to wait out the 2 s busy timeout looking up its trace id: never again.
      assert(held < 1500, "the turn ended while the trace file was locked: " + held + " ms");
    } finally { lock.exec("ROLLBACK"); lock.close(); }
    await turn(rust, made.data.id, "trace-after-lock", "claude");
    await Bun.sleep(600);
    const after = new Database(join(rust.home, "session-trace.db"), { readonly: true });
    const texts = after.query("SELECT json_extract(payload_json,'$.text') t FROM session_events WHERE trace_id = ? AND type = 'user_message'").all(made.data.id).map((r) => r.t);
    after.close();
    assert(texts.includes("trace-after-lock"), "the turn after the lock is written: " + JSON.stringify(texts));
    console.log("PASS a stalled trace writer (rust only)", held + " ms");
  } catch (e) {
    console.log("FAIL a stalled trace writer (rust only)", String(e.message).split("\n")[0]);
    failures.push("a stalled trace writer");
  }
}

if (failures.length) { console.log("FAILED", JSON.stringify(failures)); process.exit(1); }
console.log("ALL PASS");
