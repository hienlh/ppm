// A provider rejects a turn: the turn moves to another account and is sent again, within the same turn.
// Runs in the p5-accounts namespace (fake CLI keyed on the account's credential, fake OAuth peer).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtempSync } from "node:fs";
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
  return Object.assign(request, { password: token, port });
});
for (const c of clients) {
  const root = mkdtempSync(join(tmpdir(), "account-switch-"));
  assert.equal((await c("/api/projects", "POST", { name: "switch-test", path: root }))[0], 201);
}
const route = "/api/project/switch-test/chat/sessions";

/** One turn on one server: the frames a browser sees that say which account served it and how it ended. */
async function turn(c, session, content, provider = "claude") {
  const ws = new WebSocket("ws://127.0.0.1:" + c.port + "/ws/project/switch-test/chat/" + session + "?providerId=" + provider + "&token=" + encodeURIComponent(c.password));
  try {
    return await new Promise((resolve, reject) => {
      const events = []; let sent = false, answer = "", finish = null;
      const end = () => { clearTimeout(timer); resolve({ events, answer, session }); };
      const timer = setTimeout(() => reject(Error("Timeout on " + c.port + " " + content + " " + JSON.stringify(events))), 60000);
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_migrated") session = f.newSessionId;
        // The fake Claude CLI runs no UserPromptSubmit hook, so only Codex names its turns here.
        if (f.type === "turn_started" && provider === "codex") events.push([f.type]);
        if (f.type === "session_state" && !sent) { sent = true; ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() })); }
        if (f.type === "account_retry") events.push([f.type, f.reason, f.accountLabel]);
        if (f.type === "status_update" && f.phase === "retrying") events.push([f.type, f.message]);
        if (f.type === "text") { answer += f.content; if (events.at(-1)?.[0] !== "text") events.push(["text"]); }
        if (f.type === "error") events.push([f.type, f.message]);
        if (f.type === "turn_stop") events.push([f.type, f.stop.subtype, f.stop.message]);
        if (f.type === "done") events.push([f.type, f.resultSubtype]);
        // Codex may not say idle after done: give stragglers a moment, then stop listening.
        if (f.type === "done" && provider === "codex" && !finish) finish = setTimeout(end, 500);
        if (f.type === "phase_changed" && f.phase === "idle" && events.some((e) => e[0] === "done") && provider === "claude") end();
      };
    });
  } finally { ws.close(); }
}

/** Fresh accounts on one server: the first is enrolled through OAuth or as alice's key, then bob's key. Codex: room, then next. */
async function accounts(c, first) {
  if (first === "codex") {
    const base = "/api/codex-accounts";
    const [, rows] = await c(base, "GET");
    for (const a of rows.data.accounts) await c(base + "/" + a.id, "DELETE");
    const ids = [];
    for (const label of ["room", "next"]) {
      const [status, made] = await c(base + "/api-key", "POST", { apiKey: "fixture-" + label, label });
      assert.equal(status, 201);
      ids.push(made.data.id);
    }
    return ids;
  }
  const [, rows] = await c("/api/accounts", "GET");
  for (const a of rows.data) await c("/api/accounts/" + a.id, "DELETE");
  await c("/api/accounts/settings", "PUT", { cooldownEnabled: true, strategy: "round-robin" });
  const ids = [];
  if (first === "oauth") {
    const [, url] = await c("/api/accounts/oauth/url", "GET");
    const [status, made] = await c("/api/accounts/oauth/exchange", "POST", { code: "fixture-code", state: url.data.state });
    assert.equal(status, 200);
    ids.push(made.data.id);
  } else {
    const [status, made] = await c("/api/accounts", "POST", { apiKey: "fixture-alice", label: "alice" });
    assert.equal(status, 200);
    ids.push(made.data.id);
  }
  const [status, bob] = await c("/api/accounts", "POST", { apiKey: "fixture-bob", label: "bob" });
  assert.equal(status, 200);
  ids.push(bob.data.id);
  return ids;
}

/**
 * What the servers stored: each account's status by label, in enrolment order. Read 1.5 s after
 * the turn, so a rate limit's 1 s cooldown has lapsed on both servers whatever their speed; a
 * lapsed cooldown reads as active, as both pick it again (TS also rewrites it on its next pick).
 */
async function stored(c, provider) {
  await Bun.sleep(1500);
  if (provider === "codex") {
    const [, rows] = await c("/api/codex-accounts", "GET");
    return rows.data.accounts.map((a) => [a.label, a.status, a.signedOut === true]);
  }
  const [, rows] = await c("/api/accounts", "GET");
  const lapsed = (a) => a.status === "cooldown" && !(a.cooldownUntil > Date.now() / 1000);
  return rows.data.map((a) => [a.label ?? a.email, lapsed(a) ? "active" : a.status]);
}

async function scenario(name, first, content, check) {
  const provider = first === "codex" ? "codex" : "claude";
  const settled = await Promise.allSettled(clients.map(async (c) => {
    const ids = await accounts(c, first);
    const [, made] = await c(route, "POST", { providerId: provider, accountId: ids[0] });
    const rejected = await turn(c, made.data.id, content, provider);
    const after = await stored(c, provider);
    const next = check.next ? await turn(c, rejected.session, "ordinary next turn", provider) : null;
    // TS names a Codex turn from the `turn/start` reply only when that reply beats the turn's
    // error notification, so a turn refused at once may or may not be named there.
    const events = check.unnamedTurns ? rejected.events.filter((e) => e[0] !== "turn_started") : rejected.events;
    return { rejected: { events, answer: rejected.answer }, after, next: next && { answer: next.answer, events: next.events } };
  }));
  console.log("switch transcript", name, JSON.stringify(settled.map((r) => r.value ?? String(r.reason))));
  const runs = settled.map((r) => { if (r.status === "rejected") throw r.reason; return r.value; });
  assert.deepEqual(runs[1], runs[0], name);
  check(runs[0]);
  console.log("PASS", name);
}

// 429 on the first account: one switch notice naming bob, then bob's answer, all in the one turn.
await scenario("429 then success on account 2", "alice", "fixture-switch-429", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Rate limited — switching account", "bob"]]);
  assert.equal(t.rejected.answer, "bob");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
  assert.equal(t.next.answer, "bob");
}, { next: true }));

// Refused after text was shown: the turn moves to bob and asks it to continue, not to start over.
await scenario("429 mid-turn then continue on account 2", "alice", "fixture-switch-mid", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Rate limited — switching account", "bob"]]);
  assert.equal(t.rejected.answer, "partial bob-continued");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
  assert.equal(t.next.answer, "bob");
}, { next: true }));

// A hard usage limit with a reset time: switch at once, no backoff.
await scenario("usage limit then success on account 2", "alice", "fixture-switch-limit", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Usage limit reached — switching account", "bob"]]);
  assert.equal(t.rejected.answer, "bob");
  assert.equal(t.next.answer, "bob");
}, { next: true }));

// 401 on an API key: there is no token to renew, so the turn moves to bob at once.
// (A renewable OAuth token is renewed first: account-retry.mjs covers that on one account.)
await scenario("401 then switch", "alice", "fixture-switch-401", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Switching account", "bob"]]);
  assert.equal(t.rejected.answer, "bob");
  assert.equal(t.next.answer, "bob");
}, { next: true }));

// Every account limited: one switch, then the final error with no backoff wait.
await scenario("all accounts rate limited", "alice", "fixture-429", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["bob"]);
  assert(!t.rejected.events.some((e) => e[0] === "status_update"));
  assert(t.rejected.events.some((e) => e[0] === "error"));
  assert.equal(t.next.answer, "bob");
}, { next: true }));
await scenario("all accounts at their usage limit", "alice", "fixture-reset-time", (t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["bob"]);
  assert(t.rejected.events.some((e) => e[0] === "error" && e[1].startsWith("All accounts have hit their usage limit.")));
});

// Codex: a usage limit or a signed-out login moves the turn to the next account and sends it again.
await scenario("Codex usage limit then success on account 2", "codex", "fixture-codex-switch-limit", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Usage limit reached — switching account", "next"]]);
  assert.equal(t.rejected.answer, "next");
  assert.equal(t.next.answer, "next");
}, { next: true }));
await scenario("Codex signed out then success on account 2", "codex", "fixture-codex-switch-auth", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Account signed out — switching account", "next"]]);
  assert.equal(t.rejected.answer, "next");
  assert.equal(t.next.answer, "next");
}, { next: true }));
await scenario("Codex every account at its usage limit", "codex", "fixture-codex-limit", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["next"]);
  assert(t.rejected.events.some((e) => e[0] === "error"));
}, { unnamedTurns: true }));
