#!/usr/bin/env bun
// Paired TS (b22b8718) vs Rust (ppm-server) contract fixture for:
// 1. Assistant cards startup sweep & 90-day retention pruning
//    (TS: assistant-cards-startup.ts:123-133 -> assistant-card-actions.ts:144-154,
//         assistant-cards-db.ts:204-206;
//     Rust: assistant/startup.rs + assistant/card_store.rs).
// 2. Agent org chart switch across a cutover and a restart
//    (TS b22b8718: config.service.ts:280-291 assembleConfig drops agent_org on every start because
//     DEFAULT_CONFIG in types/config.ts:323-380 omits it -> enabled=false & HTTP 409, whatever the row says;
//     Rust import (main 4cfe762d, import_ext/org.rs): the snapshot's agent_org row is NOT copied, so the
//     chart starts off exactly as TS reads it, and the import reports the row it left out;
//     once either server is turned on in-process they answer identically; a Rust that is then restarted
//     on its own database keeps the switch on, which TS cannot do).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { randomBytes, randomUUID } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(HERE, "../..");
const PPM_REPO = resolve(process.env.PPM_REFERENCE || join(REPO, "../ppm"));
const TS_REF = process.env.PPM_TS_REF || "b22b8718a85105537545ea20077409a2586a75a9";
const RS_BIN = resolve(
  process.env.PPM_RS_BINARY ||
    join(
      process.env.CARGO_TARGET_DIR || join(REPO, "target"),
      "debug/ppm-server",
    ),
);
const TS_PORT = Number(process.env.PPM_TS_PORT || 8591);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8593);

assert.ok(existsSync(RS_BIN), `ppm-server binary not found: ${RS_BIN}`);
assert.ok(existsSync(join(PPM_REPO, "node_modules")), `TS reference node_modules not found: ${PPM_REPO}`);

const scratchParent = process.env.PPM_COMPARE_WORKDIR || join(process.env.HOME || "/tmp", ".cache");
mkdirSync(scratchParent, { recursive: true });
const scratch = mkdtempSync(join(scratchParent, "ppm-p15-org-cards."));
chmodSync(scratch, 0o700);

const tsHome = join(scratch, "ts-home");
const rsHome = join(scratch, "rs-home"); // deliberately absent before import-snapshot
const tsSrc = join(scratch, "ts-src");
const projPath = join(scratch, "demo-proj");
const snapDb = join(scratch, "source-snapshot.db");
mkdirSync(tsHome, { recursive: true });
mkdirSync(tsSrc, { recursive: true });
mkdirSync(projPath, { recursive: true });
chmodSync(tsHome, 0o700);

const token = randomBytes(16).toString("hex");
const DAY_MS = 24 * 60 * 60 * 1000;
const nowMs = Date.now();
const oldMs = nowMs - 95 * DAY_MS;

const ids = {
  apprDead: randomUUID(),
  qDead: randomUUID(),
  decOpen: randomUUID(),
  qResolved: randomUUID(),
  oldClosed: randomUUID(),
  oldOpen: randomUUID(),
  oldPending: randomUUID(),
  mgrSession: randomUUID(),
};

const GLOBAL_RULE = "Global rule: always confirm destructive writes.";
const PROJECT_RULE = "Project rule: keep diffs minimal.";

function seedSnapshotDb(tsSrcDir, tsHomeDir, path) {
  // Initialize an authentic TS b22b8718 schema with all migrations cleanly applied.
  const initRes = Bun.spawnSync(
    ["bun", "-e", "import { getDb, closeDb } from './src/services/db.service.ts'; getDb(); closeDb();"],
    {
      cwd: tsSrcDir,
      env: { ...process.env, PPM_HOME: tsHomeDir },
      stdout: "pipe",
      stderr: "pipe",
    },
  );
  assert.equal(initRes.exitCode, 0, `TS initDb failed: ${initRes.stderr.toString()}`);

  const db = new Database(join(tsHomeDir, "ppm.db"));
  db.exec("PRAGMA journal_mode=DELETE;");
  db.query("INSERT INTO projects(path, name, color, sort_order) VALUES(?, 'demo', '#3b82f6', 0)").run(projPath);
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('auth', ?)").run(JSON.stringify({ enabled: true, token }));
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('agent_org', ?)").run(
    JSON.stringify({ enabled: true, rulesAnnounced: [projPath] }),
  );
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('assistant', ?)").run(
    JSON.stringify({ enabled: true, restart_news: false, act_on_own: false, digest: { enabled: false, time: "08:00" } }),
  );
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('tunnel', ?)").run(JSON.stringify({ enabled: false, mode: "quick" }));
  db.query("INSERT OR REPLACE INTO config(key, value) VALUES('share_host', ?)").run(JSON.stringify({ enabled: false, mode: "quick" }));

  db.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id) VALUES(?, 'demo', ?, 'claude')")
    .run(ids.mgrSession, projPath);
  db.query(
    "INSERT INTO manager_chats(project_key, project_path, session_id, provider_id, assigned_by, assigned_at) VALUES(?, ?, ?, 'claude', 'user', ?)",
  ).run(projPath, projPath, ids.mgrSession, nowMs - 10_000);

  db.query(
    "INSERT INTO org_rules(scope_kind, scope_id, approved, accepted, proposed, pending_hash, approved_at, updated_at) VALUES('global', '*', ?, ?, NULL, NULL, ?, ?)",
  ).run(GLOBAL_RULE, GLOBAL_RULE, nowMs - 5000, nowMs - 5000);
  db.query(
    "INSERT INTO org_rules(scope_kind, scope_id, approved, accepted, proposed, pending_hash, approved_at, updated_at) VALUES('project', ?, ?, ?, NULL, NULL, ?, ?)",
  ).run(projPath, PROJECT_RULE, PROJECT_RULE, nowMs - 4000, nowMs - 4000);

  const insCard = db.query(
    `INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, payload_json, status, answer_json, outbound, wake, created_at, updated_at)
     VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, 'sent', ?, ?, ?)`,
  );
  // 1-2: Stale open approval & question cards -> both servers MUST sweep to gone on startup.
  insCard.run(ids.apprDead, "approval", projPath, ids.mgrSession, "Approve command", "Run ls", JSON.stringify({ requestId: "req-dead-appr" }), "open", null, "none", nowMs - 3000, nowMs - 3000);
  insCard.run(ids.qDead, "question", projPath, ids.mgrSession, "Pick option", "A or B", JSON.stringify({ requestId: "req-dead-q" }), "open", null, "none", nowMs - 2000, nowMs - 2000);
  // 3: Open needs_decision -> MUST stay open.
  insCard.run(ids.decOpen, "needs_decision", projPath, ids.mgrSession, "Decision needed", "Choose next step", JSON.stringify({}), "open", null, "none", nowMs - 1000, nowMs - 1000);
  // 4: Already resolved question card -> MUST keep exact answer & status.
  const resolvedAns = JSON.stringify({ by: "user", channel: "chat", at: nowMs - 6000, approved: true, note: "Answered in the manager chat" });
  insCard.run(ids.qResolved, "question", projPath, ids.mgrSession, "Resolved Q", "Done", JSON.stringify({ requestId: "req-done" }), "resolved", resolvedAns, "none", nowMs - 7000, nowMs - 6000);
  // 5: >90d closed non-pending card -> MUST be pruned on startup.
  insCard.run(ids.oldClosed, "needs_decision", projPath, ids.mgrSession, "Ancient answered", "Old", JSON.stringify({}), "answered", JSON.stringify({ by: "user", channel: "ppm", at: oldMs, ok: true }), "none", oldMs, oldMs);
  // 6: >90d open needs_decision card -> MUST be kept.
  insCard.run(ids.oldOpen, "needs_decision", projPath, ids.mgrSession, "Ancient open", "Still waiting", JSON.stringify({}), "open", null, "none", oldMs + 1, oldMs + 1);
  // 7: >90d closed card with wake='pending' -> MUST be kept.
  insCard.run(ids.oldPending, "done", projPath, ids.mgrSession, "Ancient pending wake", "Pending", JSON.stringify({}), "answered", JSON.stringify({ by: "user", channel: "ppm", at: oldMs + 2, ok: true }), "pending", oldMs + 2, oldMs + 2);

  db.close();
  const cpRes = Bun.spawnSync(["cp", join(tsHomeDir, "ppm.db"), path]);
  assert.equal(cpRes.exitCode, 0, "snapshot copy failed");
}

async function waitHealth(port, proc, label) {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      throw new Error(`${label} exited early with code ${proc.exitCode}`);
    }
    try {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`);
      if (r.status === 200) return;
    } catch {}
    await Bun.sleep(150);
  }
  throw new Error(`${label} did not become healthy on port ${port}`);
}

async function api(port, method, path, body) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
    },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  let json = null;
  try {
    json = await res.json();
  } catch {}
  return { status: res.status, json };
}

let tsProc = null;
let rsProc = null;

try {
  // Extract pinned TS b22b8718 source into scratch/ts-src first so TS creates its authentic schema.
  const arch = Bun.spawnSync(
    ["sh", "-eu", "-c", `git -C "$1" archive "$2" src packages package.json | tar -x -C "$3"`, "_", PPM_REPO, TS_REF, tsSrc],
    { stdout: "pipe", stderr: "pipe" },
  );
  assert.equal(arch.exitCode, 0, `git archive failed: ${arch.stderr.toString()}`);
  symlinkSync(join(PPM_REPO, "node_modules"), join(tsSrc, "node_modules"));

  seedSnapshotDb(tsSrc, tsHome, snapDb);

  const imp = Bun.spawnSync(
    [RS_BIN, "import-snapshot", "--from", snapDb, "--source-home", tsHome, "--json"],
    { env: { ...process.env, PPM_RS_HOME: rsHome }, stdout: "pipe", stderr: "pipe" },
  );
  assert.equal(imp.exitCode, 0, `import-snapshot failed: ${imp.stderr.toString()}`);

  assert.match(imp.stdout.toString(), /agent_org not applied \(enabled=true/, "import reports the agent_org row it left out");

  const bootFloorMs = Date.now() - 1000;
  tsProc = Bun.spawn(["bun", "src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"], {
    cwd: tsSrc,
    env: {
      ...process.env,
      PPM_HOME: tsHome,
      TUNNEL_ORIGIN_CERT: join(tsHome, "origin-cert.pem"),
    },
    stdout: "ignore",
    stderr: "ignore",
  });
  const spawnRust = () =>
    Bun.spawn([RS_BIN, "__serve__", String(RS_PORT), "127.0.0.1"], {
      cwd: REPO,
      env: {
        ...process.env,
        PPM_RS_HOME: rsHome,
        PPM_RS_PORT: String(RS_PORT),
        PPM_PUBLIC_PORT: String(RS_PORT),
      },
      stdout: "ignore",
      stderr: "ignore",
    });
  rsProc = spawnRust();

  await Promise.all([
    waitHealth(TS_PORT, tsProc, "TS b22b8718"),
    waitHealth(RS_PORT, rsProc, "Rust ppm-server"),
  ]);

  // --- Scenario A: Assistant cards startup sweep + 90-day retention pruning parity ---
  const [tsCardsRes, rsCardsRes, tsOpenRes, rsOpenRes, tsWaitRes, rsWaitRes] = await Promise.all([
    api(TS_PORT, "GET", "/api/assistant/cards?limit=100"),
    api(RS_PORT, "GET", "/api/assistant/cards?limit=100"),
    api(TS_PORT, "GET", "/api/assistant/cards/open"),
    api(RS_PORT, "GET", "/api/assistant/cards/open"),
    api(TS_PORT, "GET", "/api/assistant/waiting"),
    api(RS_PORT, "GET", "/api/assistant/waiting"),
  ]);
  for (const [name, r] of [
    ["ts cards", tsCardsRes], ["rs cards", rsCardsRes],
    ["ts open", tsOpenRes], ["rs open", rsOpenRes],
    ["ts waiting", tsWaitRes], ["rs waiting", rsWaitRes],
  ]) {
    assert.equal(r.status, 200, `${name} status ${r.status}`);
    assert.equal(r.json?.ok, true, `${name} envelope ok`);
  }

  const byId = (res) => new Map(res.json.data.cards.map((c) => [c.id, c]));
  const tsMap = byId(tsCardsRes);
  const rsMap = byId(rsCardsRes);

  // 1. Both servers pruned oldClosed and kept oldOpen + oldPending + the 4 recent cards (6 total).
  assert.equal(tsMap.has(ids.oldClosed), false, "TS must prune >90d closed non-pending card");
  assert.equal(rsMap.has(ids.oldClosed), false, "RS must prune >90d closed non-pending card");
  assert.equal(tsMap.has(ids.oldOpen), true, "TS must keep >90d open card");
  assert.equal(rsMap.has(ids.oldOpen), true, "RS must keep >90d open card");
  assert.equal(tsMap.has(ids.oldPending), true, "TS must keep >90d wake=pending card");
  assert.equal(rsMap.has(ids.oldPending), true, "RS must keep >90d wake=pending card");
  assert.equal(tsMap.size, 6);
  assert.equal(rsMap.size, 6);

  // 2. Both servers swept stale open approval & question cards to status='gone' with exact answer shape.
  for (const sweptId of [ids.apprDead, ids.qDead]) {
    for (const [side, m] of [["TS", tsMap], ["RS", rsMap]]) {
      const c = m.get(sweptId);
      assert.ok(c, `${side} missing card ${sweptId}`);
      assert.equal(c.status, "gone", `${side} card ${sweptId} must sweep to gone`);
      assert.ok(Number.isInteger(c.updatedAt) && c.updatedAt >= bootFloorMs, `${side} updatedAt >= bootFloorMs`);
      assert.equal(c.answer?.by, "ppm", `${side} answer.by`);
      assert.equal(c.answer?.channel, "ppm", `${side} answer.channel`);
      assert.equal(c.answer?.note, "No longer waiting", `${side} answer.note`);
      assert.ok(Number.isInteger(c.answer?.at) && c.answer.at >= bootFloorMs, `${side} answer.at >= bootFloorMs`);
      assert.deepEqual(Object.keys(c.answer).sort(), ["at", "by", "channel", "note"]);
    }
  }

  // 3. Open waiting cards & waiting counts match identically (only decOpen & oldOpen).
  const openIds = (res) => res.json.data.cards.map((c) => c.id);
  assert.deepEqual(openIds(rsOpenRes), openIds(tsOpenRes));
  assert.deepEqual(openIds(rsOpenRes), [ids.oldOpen, ids.decOpen]);
  assert.deepEqual(rsWaitRes.json.data, tsWaitRes.json.data);
  assert.equal(rsWaitRes.json.data.total, 2);

  // 4. Pre-existing resolved question card keeps identical status & answer on both.
  assert.equal(rsMap.get(ids.qResolved).status, "resolved");
  assert.deepEqual(rsMap.get(ids.qResolved).answer, tsMap.get(ids.qResolved).answer);
  console.log("PASS Scenario A: assistant-cards startup sweep & 90-day retention match TS identically");

  // --- Scenario B: Agent org chart cold-start persistence deviation ---
  const [tsOrgCold, rsOrgCold, tsGlobCold, rsGlobCold, tsMergedCold, rsMergedCold] = await Promise.all([
    api(TS_PORT, "GET", "/api/org"),
    api(RS_PORT, "GET", "/api/org"),
    api(TS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*"),
    api(RS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*"),
    api(TS_PORT, "GET", "/api/org/rules/merged?project=demo"),
    api(RS_PORT, "GET", "/api/org/rules/merged?project=demo"),
  ]);

  // TS b22b8718 cold-start bug: assembleConfig drops agent_org -> enabled=false & 409 on rules.
  assert.equal(tsOrgCold.status, 200);
  assert.equal(tsOrgCold.json.data.enabled, false, "TS b22b8718 reproduces cold-start agent_org drop");
  assert.equal(tsGlobCold.status, 409, "TS b22b8718 returns 409 on global rules after cold start");
  assert.equal(tsMergedCold.status, 409, "TS b22b8718 returns 409 on merged rules after cold start");

  // Rust's import left the switch absent (main 4cfe762d), so the chart starts off as TS reads it.
  assert.equal(rsOrgCold.status, 200);
  assert.equal(rsOrgCold.json.data.enabled, false, "Rust import leaves the agent org chart off, as TS reads it");
  assert.equal(rsGlobCold.status, 409, "Rust returns 409 on global rules while the chart is off");
  assert.equal(rsMergedCold.status, 409, "Rust returns 409 on merged rules while the chart is off");

  // Turning org OFF on both -> both return enabled=false and HTTP 409 on rules.
  assert.equal((await api(TS_PORT, "PUT", "/api/org/settings", { enabled: false })).status, 200);
  assert.equal((await api(RS_PORT, "PUT", "/api/org/settings", { enabled: false })).status, 200);
  assert.equal((await api(TS_PORT, "GET", "/api/org")).json.data.enabled, false);
  assert.equal((await api(RS_PORT, "GET", "/api/org")).json.data.enabled, false);
  assert.equal((await api(TS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*")).status, 409);
  assert.equal((await api(RS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*")).status, 409);

  // Turning org ON in-process on both -> both return IDENTICAL global layer & merged project rules!
  assert.equal((await api(TS_PORT, "PUT", "/api/org/settings", { enabled: true })).status, 200);
  assert.equal((await api(RS_PORT, "PUT", "/api/org/settings", { enabled: true })).status, 200);
  const [tsGlobOn, rsGlobOn, tsMergedOn, rsMergedOn] = await Promise.all([
    api(TS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*"),
    api(RS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*"),
    api(TS_PORT, "GET", "/api/org/rules/merged?project=demo"),
    api(RS_PORT, "GET", "/api/org/rules/merged?project=demo"),
  ]);
  assert.equal(tsGlobOn.status, 200);
  assert.equal(rsGlobOn.status, 200);
  assert.equal(rsGlobOn.json.data.detail.layer.approved, tsGlobOn.json.data.detail.layer.approved);
  assert.equal(tsMergedOn.status, 200);
  assert.equal(rsMergedOn.status, 200);
  assert.equal(rsMergedOn.json.data.view.text, tsMergedOn.json.data.view.text);
  // A Rust restarted on its own database keeps what Settings saved (TS drops it at every start).
  rsProc.kill();
  await rsProc.exited;
  rsProc = spawnRust();
  await waitHealth(RS_PORT, rsProc, "Rust ppm-server (restarted)");
  const rsOrgRestart = await api(RS_PORT, "GET", "/api/org");
  assert.equal(rsOrgRestart.json.data.enabled, true, "Rust keeps agent_org.enabled=true saved before a restart");
  const rsGlobRestart = await api(RS_PORT, "GET", "/api/org/rules/layer?kind=global&id=*");
  assert.equal(rsGlobRestart.status, 200);
  assert.equal(rsGlobRestart.json.data.detail.layer.approved, GLOBAL_RULE);
  console.log("PASS Scenario B: the import leaves the chart off as TS does, turning it on matches, and Rust keeps it on across a restart");

  console.log("PASS p15-org-cards-parity");
} finally {
  for (const p of [tsProc, rsProc]) {
    if (p && p.exitCode === null) {
      try { p.kill(); } catch {}
      try { await p.exited; } catch {}
    }
  }
  rmSync(scratch, { recursive: true, force: true });
}
