// GET /chat/usage for Claude: the chat footer's 5h / weekly rings (web and the Android app) read it.
// TS answers from the stored limits of the account the chat runs on (its binding, else the tab's ?accountId);
// both sides get one Claude account per name and the same stored reading, and the answers are compared field by field.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { call, compare, compareIds, finish, HOMES } from "/contracts/basic-lib.mjs";

const project = "usage-claude";
const path = "/scratch/" + project;
mkdirSync(path, { recursive: true });
await compare("register project", "/api/projects", "POST", { name: project, path }, { normalize: (r) => r.status });
const usage = (query) => "/api/project/" + project + "/chat/usage?providerId=claude" + query;

// No account yet: nothing to report on either side, with or without a tab's account.
await compare("no account", usage(""));
await compare("no account, session", usage("&session=usage-session-1"));
await compare("no account, accountId", usage("&accountId=not-an-account"));

const ids = { alice: {}, bob: {} };
for (const name of ["alice", "bob"]) {
  for (const side of ["ts", "rs"]) {
    const r = await call(side, "/api/accounts", "POST", { apiKey: "fixture-" + name, label: name === "alice" ? "Alice" : undefined });
    assert.equal(r.status, 200, side + " add " + name + ": " + JSON.stringify(r.body));
    ids[name][side] = r.body.data.id;
  }
}

// One stored reading per account, written the way each side stores it.
const soon = (h) => new Date(Date.now() + h * 3600e3).toISOString();
// Recorded "now": TS orders a reading by recorded_at, and adding an account may already have stored one.
const now = new Date().toISOString().slice(0, 19).replace("T", " ");
const readings = {
  alice: { recorded: now, five: [0.1, soon(3)], week: [0.2, soon(100)] },
  bob: { recorded: now, five: [0.08, soon(3.5)], week: [0.42, soon(115)], opus: [0.05, soon(115)] },
};
const ts = new Database(join(HOMES.ts, "ppm.db"));
const rs = new Database(join(HOMES.rs, "ppm-rs.db"));
for (const [name, r] of Object.entries(readings)) {
  ts.query(`INSERT INTO claude_limit_snapshots(provider, account_id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at, weekly_opus_util, weekly_opus_resets_at, recorded_at)
    VALUES ('claude', ?, ?, ?, ?, ?, ?, ?, ?)`).run(ids[name].ts, r.five[0], r.five[1], r.week[0], r.week[1], r.opus?.[0] ?? null, r.opus?.[1] ?? null, r.recorded);
  const bucket = ([utilization, resetsAt], windowHours) => ({ utilization, resetsAt, resetsInMinutes: windowHours === 5 ? 1 : null, resetsInHours: windowHours === 5 ? null : 1, windowHours });
  const stored = { lastFetchedAt: r.recorded.replace(" ", "T") + "Z", session: bucket(r.five, 5), weekly: bucket(r.week, 168) };
  if (r.opus) stored.weeklyOpus = bucket(r.opus, 168);
  rs.query("INSERT INTO managed_usage(account_id, recorded_at, usage) VALUES (?, ?, ?)").run(ids[name].rs, r.recorded, JSON.stringify(stored));
}
// A second project whose chat runs on alice.
mkdirSync("/scratch/usage-other", { recursive: true });
await compare("register another project", "/api/projects", "POST", { name: "usage-other", path: "/scratch/usage-other" }, { normalize: (r) => r.status });
const bind = (session, side, id) => side === "ts"
  ? ts.query("INSERT INTO session_metadata(session_id, account_id) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET account_id = excluded.account_id").run(session, id)
  : rs.query("INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES (?, 'claude', ?)").run(session, id);
const chat = (session, name) => rs.query("INSERT OR IGNORE INTO chat_sessions(id, project, title, created) VALUES (?, ?, 'usage', '2026-12-05T00:00:00Z')").run(session, name);
// usage-session-1 is a chat of this project and runs on bob.
chat("usage-session-1", project);
for (const side of ["ts", "rs"]) bind("usage-session-1", side, ids.bob[side]);
// A Codex chat of the same project whose thread id is also "usage-session-1", bound to alice: TS reads a binding
// under the session's own id only, so it must not be the one answered.
chat("usage-codex-1", project);
rs.query("INSERT INTO codex_sessions(id, thread_id) VALUES ('usage-codex-1', 'usage-session-1')").run();
bind("usage-codex-1", "rs", ids.alice.rs);
// usage-session-2 is a chat of the other project, on alice.
chat("usage-session-2", "usage-other");
for (const side of ["ts", "rs"]) bind("usage-session-2", side, ids.alice[side]);
ts.close();
rs.close();

// Reset countdowns are worked out at read time, so the two reads may straddle a minute: masked in the
// comparison, then checked separately to agree within one minute.
const BUCKETS = ["session", "weekly", "weeklyOpus", "weeklySonnet"];
// The account the answer names other than the one in the path differs by side too: named after its person.
const names = (text) => [["alice", ids.alice], ["bob", ids.bob]].reduce((t, [n, s]) => t.split(s.ts).join(n.toUpperCase()).split(s.rs).join(n.toUpperCase()), text);
const normalize = (view) => {
  const body = JSON.parse(names(JSON.stringify(view.body)));
  for (const key of BUCKETS) {
    const b = body?.data?.[key];
    if (!b) continue;
    if (typeof b.resetsInMinutes === "number") b.resetsInMinutes = "MINS";
    if (typeof b.resetsInHours === "number") b.resetsInHours = "HOURS";
  }
  return { ...view, body };
};
const countdownsAgree = (label, a, b) => {
  for (const key of BUCKETS) {
    const [t, r] = [a?.data?.[key], b?.data?.[key]];
    if (!t || !r) continue; // a missing bucket already failed the comparison
    if (typeof t.resetsInMinutes === "number") assert.ok(Math.abs(t.resetsInMinutes - r.resetsInMinutes) <= 1, label + " " + key + " minutes " + t.resetsInMinutes + " vs " + r.resetsInMinutes);
    if (typeof t.resetsInHours === "number") assert.ok(Math.abs(t.resetsInHours - r.resetsInHours) <= 0.02, label + " " + key + " hours " + t.resetsInHours + " vs " + r.resetsInHours);
  }
};

for (const [label, mk, account] of [
  ["session bound to bob", () => usage("&session=usage-session-1"), "bob"],
  ["tab asking about alice", (id) => usage("&accountId=" + id), "alice"],
  ["binding wins over the tab's account", (id) => usage("&session=usage-session-1&accountId=" + id), "alice"],
]) {
  const [a, b] = await compareIds(label, ids[account], mk, "GET", undefined, { normalize, expectStatus: 200 });
  console.log("SHOWN " + label + " " + JSON.stringify({ ts: a.body, rs: b.body }));
  // A ring needs the 5h or weekly figure: an answer without them hides it.
  assert.equal(typeof a.body.data.fiveHour, "number", label + ": reference fiveHour");
  countdownsAgree(label, a.body, b.body);
}
await compare("tab asking about an unknown account", usage("&accountId=not-an-account"), "GET", undefined, { expectStatus: 200 });

// One-sided (docs/deviations.md): another project's session through this project's route. TS answers that chat's
// account (alice); Rust treats it as no session and answers the tab's account (bob), never alice.
{
  const label = "another project's session";
  const [a, b] = await Promise.all(["ts", "rs"].map((side) => call(side, usage("&session=usage-session-2&accountId=" + ids.bob[side]))));
  console.log("SHOWN " + label + " " + JSON.stringify({ ts: a.body, rs: b.body }));
  assert.equal(a.status, 200);
  assert.equal(b.status, 200);
  assert.equal(a.body.data.activeAccountId, ids.alice.ts, label + ": TS answers the other project's binding");
  assert.equal(b.body.data.activeAccountId, ids.bob.rs, label + ": Rust answers the tab's account");
  assert.ok(!JSON.stringify(b.body).includes(ids.alice.rs), label + ": Rust never names the other project's account");
  console.log("PASS " + label + " (one-sided)");
}

finish("basic-usage-claude");
