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
// A 1x1 PNG: an attachment the retry must carry over.
const PIXEL = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

async function turn(c, session, content, provider = "claude", opts = {}) {
  const ws = new WebSocket("ws://127.0.0.1:" + c.port + "/ws/project/switch-test/chat/" + session + "?providerId=" + provider + "&token=" + encodeURIComponent(c.password));
  try {
    return await new Promise((resolve, reject) => {
      const events = [], toolOutputs = []; let sent = false, steered = false, answer = "", finish = null;
      // A follow-up sent with "Send now" during the turn, as the composer does.
      const steer = () => { if (opts.steer && !steered) { steered = true; ws.send(JSON.stringify({ type: "message", content: opts.steer, queued: true, sendNow: true, clientMessageId: crypto.randomUUID() })); } };
      const wanted = opts.dones ?? 1;
      const end = () => { clearTimeout(timer); resolve({ events, answer, session, toolOutputs }); };
      const timer = setTimeout(() => reject(Error("Timeout on " + c.port + " " + content + " " + JSON.stringify(events))), 60000);
      ws.onmessage = (e) => {
        const f = JSON.parse(e.data);
        if (f.type === "session_migrated") session = f.newSessionId;
        // The fake Claude CLI runs no UserPromptSubmit hook, so only Codex names its turns here.
        if (f.type === "turn_started" && provider === "codex") events.push([f.type]);
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(), ...(opts.image ? { images: [{ mediaType: "image/png", data: PIXEL }] } : {}), ...(opts.mode ? { permissionMode: opts.mode } : {}), ...(opts.priority ? { priority: opts.priority } : {}) }));
          // The fake Claude CLI names no turn, so its follow-up goes after a pause.
          if (provider === "claude") setTimeout(steer, 500);
        }
        if (f.type === "turn_started" && provider === "codex") steer();
        if (f.type === "tool_result") toolOutputs.push([typeof f.output, f.output]);
        if (f.type === "approval_request") events.push([f.type, f.tool]);
        if (f.type === "approval_resolved") events.push([f.type, f.approved]);
        if (f.type === "account_retry") events.push([f.type, f.reason, f.accountLabel]);
        if (f.type === "status_update" && f.phase === "retrying") events.push([f.type, f.message]);
        if (f.type === "text") { answer += f.content; if (events.at(-1)?.[0] !== "text") events.push(["text"]); }
        if (f.type === "error") events.push([f.type, f.message]);
        if (f.type === "turn_stop") events.push([f.type, f.stop.subtype, f.stop.message]);
        if (f.type === "done") events.push([f.type, f.resultSubtype]);
        // Codex may not say idle after done: give stragglers a moment, then stop listening.
        if (f.type === "done" && provider === "codex" && !finish) finish = setTimeout(end, 500);
        if (f.type === "phase_changed" && f.phase === "idle" && events.filter((e) => e[0] === "done").length >= wanted && provider === "claude") end();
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
  // No PPM account at all: the CLI runs on its own sign-in.
  if (first === "none") return ids;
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
  if (first === "single") return ids;
  const [status, bob] = await c("/api/accounts", "POST", { apiKey: "fixture-bob", label: "bob" });
  assert.equal(status, 200);
  ids.push(bob.data.id);
  return ids;
}

/** Minutes left on a cooldown, when it is short enough to tell one escalation step from the next. */
const minutesLeft = (a) => {
  const left = (a.cooldownUntil - Date.now() / 1000) / 60;
  return left < 60 ? Math.round(left) : "later";
};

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
  return rows.data.map((a) => [a.label ?? a.email, lapsed(a) ? "active" : a.status, ...(a.status === "cooldown" && !lapsed(a) ? [minutesLeft(a)] : [])]);
}

async function scenario(name, first, content, check) {
  const provider = first === "codex" ? "codex" : "claude";
  const settled = await Promise.allSettled(clients.map(async (c, i) => {
    const ids = await accounts(c, first);
    const [, made] = await c(route, "POST", { providerId: provider, accountId: ids[0] });
    // A turn before the refused one: the retry's new CLI then resumes a transcript that already holds the prompt.
    const warm = check.warmup ? await turn(c, made.data.id, check.warmup, provider) : null;
    const rejected = await turn(c, warm?.session ?? made.data.id, content, provider, i === 1 && check.rust ? { ...check, ...check.rust } : check);
    const after = await stored(c, provider);
    const next = check.next ? await turn(c, rejected.session, "ordinary next turn", provider) : null;
    // TS names a Codex turn from the `turn/start` reply only when that reply beats the turn's
    // error notification, so a turn refused at once may or may not be named there.
    const events = check.unnamedTurns ? rejected.events.filter((e) => e[0] !== "turn_started") : rejected.events;
    return { rejected: { events, answer: rejected.answer, ...(check.toolOutputs ? { toolOutputs: rejected.toolOutputs } : {}) }, after, next: next && { answer: next.answer, events: next.events } };
  }));
  console.log("switch transcript", name, JSON.stringify(settled.map((r) => r.value ?? String(r.reason))));
  try {
    const runs = settled.map((r) => { if (r.status === "rejected") throw r.reason; return r.value; });
    // A deviation (docs/deviations.md) has an expectation of its own.
    if (check.rust) check.rust.check(runs[1]);
    else assert.deepEqual(runs[1], runs[0], name);
    check(runs[0]);
    console.log("PASS", name);
  } catch (e) {
    // Every scenario runs, so one report shows each difference.
    console.log("FAIL", name, String(e.message).split("\n")[0]);
    failures.push(name);
  }
}
const failures = [];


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

// Refused while an approval card is open: the turn still moves to bob.
await scenario("429 with an approval card open", "alice", "fixture-switch-approval", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["bob"]);
  assert.equal(t.rejected.answer, "bob");
}, { next: true, mode: "default" }));

// Refused after a follow-up was steered in: the reference sends only the follow-up again, PPM both (ppm/203).
await scenario("429 after a steered follow-up", "alice", "fixture-switch-steer", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["bob"]);
  assert.equal(t.rejected.answer, "bob-followup");
}, { next: true, steer: "steer-followup", rust: { dones: 2, check: (t) => {
  assert.deepEqual(t.rejected.events.map((e) => e[2] ?? e[1] ?? e[0]), ["bob", "text", "success", "text", "success"]);
  assert.equal(t.rejected.answer, "bobbob-followup");
  assert.equal(t.next.answer, "bob");
} } }));

// Text streamed but no assistant message committed: the original prompt goes again, image and all.
await scenario("429 after streamed text only", "alice", "fixture-switch-delta", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["bob"]);
  assert.equal(t.rejected.answer, "partial bob-image");
}, { next: true, image: true }));

// One account refused with a 429 and then a 401 in one turn: the auth cooldown is the second step.
await scenario("cooldown escalates per account", "single", "fixture-escalate", (t) => {
  assert.equal(t.rejected.events.filter((e) => e[0] === "status_update").length, 1);
  assert.deepEqual(t.after, [["alice", "cooldown", 10]]);
});

// Codex: a refusal answered by turn/start itself, and a follow-up steered into the refused turn.
await scenario("Codex refusal returned by turn/start", "codex", "fixture-codex-switch-start", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["next"]);
  assert.equal(t.rejected.answer, "next");
}, { next: true, unnamedTurns: true }));
// The switch's new app-server reads the next account's MCP config again: its own servers are set
// to ask, the refused account's are not carried over, and PPM's own server never asks.
await scenario("Codex switch sets the next account's MCP servers to ask", "codex", "fixture-codex-switch-mcp", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["next"]);
  assert.equal(t.rejected.answer, 'next {"mcp_servers.next_tools.default_tools_approval_mode": "prompt"}');
}, { mode: "default" }));
await scenario("Codex steered follow-up replayed on account 2", "codex", "fixture-codex-switch-steer", Object.assign((t) => {
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry").map((e) => e[2]), ["next"]);
  assert.equal(t.rejected.answer, "next-steered");
}, { next: true, steer: "steer-followup" }));

// ppm/56: refused on a later turn, the prompt is sent again to a CLI resuming a transcript that already holds it. Sent
// with the uuid it first had, the CLI skips it as a duplicate and the turn never ends; the reference sends it without.
for (const priority of [undefined, "next"]) {
  await scenario("401 on a later turn of a resumed session" + (priority ? " (priority " + priority + ")" : ""), "alice", "fixture-switch-401", Object.assign((t) => {
    assert.deepEqual(t.rejected.events.filter((e) => e[0] === "account_retry"), [["account_retry", "Switching account", "bob"]]);
    assert.equal(t.rejected.answer, "bob");
    assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
    assert.equal(t.next.answer, "bob");
  }, { next: true, warmup: "ordinary first turn", priority }));
}

// ppm/56: an MCP tool's block array reaches the chat as the reference's text, never as an array the tool card throws on.
await scenario("MCP tool result reaches the chat as text", "single", "fixture-mcp-blocks", Object.assign((t) => {
  assert.deepEqual(t.rejected.toolOutputs, [["string", '[{"type":"text","text":"MsgID,UserID\\n1,U1"},{"type":"text","text":"two"}]']]);
  assert.equal(t.rejected.answer, "alice");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
}, { toolOutputs: true }));

// ppm/57: an API error the CLI closes with a `success` result still ends the turn in error. A refusal shows the CLI's own
// words, a billing error its hint; the done reads error_during_execution, and history keeps neither error row.
const REFUSAL = "Claude Code is unable to respond to this request, which appears to violate our Usage Policy.";
for (const [name, content, said] of [
  ["refusal closed by a success result", "fixture-api-refusal", REFUSAL],
  ["billing error closed by a success result", "fixture-api-billing", "Billing error on this account. Check your subscription status."],
]) {
  await scenario(name, "single", content, (t) => {
    assert.deepEqual(t.rejected.events.filter((e) => e[0] === "error"), [["error", said]]);
    assert.equal(t.rejected.answer, "");
    assert.deepEqual(t.rejected.events.at(-1), ["done", "error_during_execution"]);
  });
}

// ppm/57: with no PPM account (the CLI's own sign-in) a rate limit or a server error still waits and tries again, as
// TS does whatever the account; it never ends the turn at once saying it had retried.
for (const [name, content] of [
  ["rate limit with no PPM account waits and retries", "fixture-assistant-rate-once"],
  ["server error with no PPM account waits and retries", "fixture-assistant-overload-once"],
]) {
  await scenario(name, "none", content, (t) => {
    assert.deepEqual(t.rejected.events.filter((e) => e[0] === "status_update"), [["status_update", "Đang thử lại (1/3)..."]]);
    assert.equal(t.rejected.events.some((e) => e[0] === "error"), false);
    assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
  });
}

// ppm/68 (G20): an image the API refuses stays in the transcript the CLI replays, so the server closes the CLI, takes
// images out of the transcript pass by pass and sends the turn again; with nothing left to remove it says so.
const retrying = (t) => t.rejected.events.filter((e) => e[0] === "status_update").map((e) => e[1]);
await scenario("a refused image in a tool result is stripped and the turn retried", "single", "fixture-image-tool", (t) => {
  assert.deepEqual(retrying(t), ["Removing oversized images..."]);
  assert.equal(t.rejected.events.some((e) => e[0] === "error"), false);
  assert.equal(t.rejected.answer, "alice");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
});
// The refusal is the turn's first assistant message: nothing has progressed, so the prompt goes again (TS buildRetryMsg),
// not the continuation nudge, even when the frame carries no `error` code (ppm/79).
await scenario("a refused image as the turn's first message sends the prompt again", "single", "fixture-image-bare", (t) => {
  assert.deepEqual(retrying(t), ["Removing oversized images..."]);
  assert.equal(t.rejected.answer, "alice");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
});
await scenario("an image within the cap goes only on the last pass", "single", "fixture-image-attach", (t) => {
  assert.deepEqual(retrying(t), ["Removing oversized images...", "Removing attached images...", "Removing all images..."]);
  assert.equal(t.rejected.events.some((e) => e[0] === "error"), false);
  assert.equal(t.rejected.answer, "alice");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "success"]);
});
await scenario("a refused image that cannot be removed ends the turn with the reason", "single", "fixture-image-none", (t) => {
  assert.deepEqual(retrying(t), ["Removing oversized images...", "Removing attached images...", "Removing all images..."]);
  assert.deepEqual(t.rejected.events.filter((e) => e[0] === "error"), [["error", "The API refused an image in this conversation, but nothing could be removed automatically (no images left in the transcript). Open Session debug to remove images yourself, start a new session, or use /compact to summarise the history away."]]);
  assert.equal(t.rejected.answer, "");
  assert.deepEqual(t.rejected.events.at(-1), ["done", "error_during_execution"]);
});

if (failures.length) { console.log("FAILED", JSON.stringify(failures)); process.exit(1); }
console.log("ALL PASS");
