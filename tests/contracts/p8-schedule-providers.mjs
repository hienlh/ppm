// Paired TS==Rust contract for prompt schedules across all non-Claude/Codex TS providers:
// mock, cursor, antigravity, and unknown/unregistered provider error parity.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { call, compare, finish, HOMES, maskPaths, PORTS } from "/contracts/basic-lib.mjs";

maskPaths(HOMES.ts, HOMES.rs);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

const MOCK_RESPONSES = [
  "I can help you with that! Let me take a look at the code.",
  "Here's what I found after analyzing the project structure.",
  "I'll make those changes for you. Let me update the file.",
  "That looks like a good approach. Here's my suggestion:",
  "I've reviewed the code and here are my findings.",
];
const MOCK_CODE_BLOCK = "\n\n```typescript\nfunction hello() {\n  console.log('Hello from PPM!');\n}\n```\n";

function openDb(side) {
  const file = side === "ts" ? "ppm.db" : "ppm-rs.db";
  const db = new Database(`${HOMES[side]}/${file}`);
  db.exec("PRAGMA busy_timeout = 10000");
  return db;
}

const dbs = { ts: openDb("ts"), rs: openDb("rs") };
const projPaths = {
  ts: `/scratch/sched-prov-${PORTS.ts}`,
  rs: `/scratch/sched-prov-${PORTS.rs}`,
};
mkdirSync(projPaths.ts, { recursive: true });
mkdirSync(projPaths.rs, { recursive: true });

async function registerProjects() {
  for (const side of ["ts", "rs"]) {
    const res = await call(side, "/api/projects", "POST", {
      name: "sched-prov",
      path: projPaths[side],
    });
    assert.equal(res.status, 201, `${side} project register: ${JSON.stringify(res.body)}`);
  }
}

async function setDefaultProvider(provider) {
  await compare(
    `set default_provider=${provider}`,
    "/api/settings/ai",
    "PUT",
    provider === "mock"
      ? { default_provider: "mock", providers: { mock: { type: "mock" } } }
      : { default_provider: provider },
    {
      expectStatus: 200,
      normalize: (res) => ({
        status: res.status,
        default_provider: res.body?.data?.default_provider,
      }),
    },
  );
}

async function createScheduleBoth(label, spec) {
  const ids = {};
  for (const side of ["ts", "rs"]) {
    const res = await call(side, "/api/schedules", "POST", {
      ...spec,
      project_path: projPaths[side],
    });
    assert.equal(res.status, 201, `${label} (${side}): ${JSON.stringify(res.body)}`);
    ids[side] = res.body.data.id;
    assert.equal(res.body.data.provider_id, spec._expectProvider, `${label} (${side}) provider_id`);
  }
  return ids;
}

async function runAndWait(label, ids, opts = {}) {
  const runs = {};
  const triggers = await Promise.all(
    ["ts", "rs"].map(async (side) => {
      const res = await call(side, `/api/schedules/${ids[side]}/run-now`, "POST");
      assert.equal(res.status, 200, `${label} run-now (${side}): ${JSON.stringify(res.body)}`);
      return [side, res.body.data.runId];
    }),
  );
  const runIds = Object.fromEntries(triggers);

  for (const side of ["ts", "rs"]) {
    const end = Date.now() + (opts.waitMs ?? 30_000);
    let done = null;
    while (Date.now() < end) {
      const res = await call(side, `/api/schedules/${ids[side]}/runs?limit=20`, "GET");
      assert.equal(res.status, 200);
      const row = (res.body.data ?? []).find((r) => r.id === runIds[side]);
      if (row && row.status !== "running") {
        done = row;
        break;
      }
      await sleep(150);
    }
    assert.ok(done, `${label} (${side}) run ${runIds[side]} timed out waiting to finish`);
    runs[side] = done;
  }
  return runs;
}

async function patchBoth(ids, body) {
  const { timeout_ms, ...httpBody } = body;
  for (const side of ["ts", "rs"]) {
    if (Object.keys(httpBody).length > 0) {
      const patchBody = timeout_ms !== undefined && timeout_ms >= 10_000
        ? { ...httpBody, timeout_ms }
        : { ...httpBody, timeout_ms: 60_000 };
      const res = await call(side, `/api/schedules/${ids[side]}`, "PATCH", patchBody);
      assert.equal(res.status, 200, `patch (${side}): ${JSON.stringify(res.body)}`);
    } else if (timeout_ms !== undefined && timeout_ms >= 10_000) {
      const res = await call(side, `/api/schedules/${ids[side]}`, "PATCH", { timeout_ms });
      assert.equal(res.status, 200, `patch timeout (${side}): ${JSON.stringify(res.body)}`);
    }
    if (timeout_ms !== undefined && timeout_ms < 10_000) {
      dbs[side].query("UPDATE schedules SET timeout_ms = ? WHERE id = ?").run(timeout_ms, ids[side]);
    }
  }
}

await registerProjects();

// 1. Mock provider: normal run, "code" block run, session reuse, timeout abort.
await setDefaultProvider("mock");
const mockIds = await createScheduleBoth("create mock schedule", {
  name: "Mock ping",
  cron_expr: "0 0 1 1 *",
  prompt: "quick status ping",
  _expectProvider: "mock",
});
const mockRun1 = await runAndWait("mock run 1", mockIds);
for (const side of ["ts", "rs"]) {
  assert.equal(mockRun1[side].status, "done", `mock run 1 (${side}): ${JSON.stringify(mockRun1[side])}`);
  assert.equal(mockRun1[side].error, null);
  assert.ok(MOCK_RESPONSES.includes(mockRun1[side].output_truncated), `mock run 1 (${side}) unexpected output: ${mockRun1[side].output_truncated}`);
  assert.ok(UUID.test(mockRun1[side].session_id), `mock run 1 (${side}) session_id not uuid`);
}
await patchBoth(mockIds, { prompt: "give me a code example" });
const mockRun2 = await runAndWait("mock code run 2", mockIds);
for (const side of ["ts", "rs"]) {
  assert.equal(mockRun2[side].status, "done", `mock run 2 (${side}): ${JSON.stringify(mockRun2[side])}`);
  assert.equal(mockRun2[side].session_id, mockRun1[side].session_id, `mock run 2 (${side}) must reuse session`);
  assert.ok(mockRun2[side].output_truncated.endsWith(MOCK_CODE_BLOCK), `mock run 2 (${side}) missing code block: ${mockRun2[side].output_truncated}`);
}
await patchBoth(mockIds, { prompt: "quick timeout check", timeout_ms: 100 });
const mockTimeout = await runAndWait("mock timeout", mockIds);
assert.deepEqual(
  { status: mockTimeout.rs.status, error: mockTimeout.rs.error },
  { status: mockTimeout.ts.status, error: mockTimeout.ts.error },
  "mock timeout must match TS",
);
assert.equal(mockTimeout.rs.status, "error");
assert.equal(mockTimeout.rs.error, "Timed out after 100ms (aborted)");

// 2. Cursor provider: run 1 (new), run 2 (resume=true), non-zero exit, timeout abort.
await setDefaultProvider("cursor");
const cursorIds = await createScheduleBoth("create cursor schedule", {
  name: "Cursor job",
  cron_expr: "0 0 1 1 *",
  prompt: "HELLO",
  permission_mode: "bypassPermissions",
  _expectProvider: "cursor",
});
const curRun1 = await runAndWait("cursor run 1", cursorIds);
const normCur = (r) => ({
  status: r.status,
  error: r.error,
  output: r.output_truncated?.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, "<uuid>") ?? null,
  hasSession: UUID.test(r.session_id ?? ""),
});
assert.deepEqual(normCur(curRun1.rs), normCur(curRun1.ts), "cursor run 1 must match TS");
assert.equal(curRun1.rs.status, "done");
assert.equal(curRun1.rs.output_truncated, "Cursor reply resume=false model=none force=true prompt=HELLO");

await patchBoth(cursorIds, { prompt: "FOLLOWUP" });
const curRun2 = await runAndWait("cursor run 2 resume", cursorIds);
assert.deepEqual(normCur(curRun2.rs), normCur(curRun2.ts), "cursor run 2 resume must match TS");
assert.equal(curRun2.rs.session_id, curRun1.rs.session_id, "cursor run 2 reuses schedule session");
assert.ok(curRun2.rs.output_truncated.startsWith("Cursor reply resume=true sid="), `expected resume=true: ${curRun2.rs.output_truncated}`);

await patchBoth(cursorIds, { prompt: "FAIL_NONZERO" });
const curFail = await runAndWait("cursor non-zero exit", cursorIds);
assert.deepEqual(normCur(curFail.rs), normCur(curFail.ts), "cursor non-zero exit must match TS");
assert.equal(curFail.rs.status, "error");
assert.equal(curFail.rs.error, "result: error_during_execution");
assert.equal(curFail.rs.output_truncated, "before fail");

await patchBoth(cursorIds, { prompt: "SLOW_CANCEL", timeout_ms: 800 });
const curSlow = await runAndWait("cursor timeout", cursorIds);
assert.deepEqual(
  { status: curSlow.rs.status, error: curSlow.rs.error },
  { status: curSlow.ts.status, error: curSlow.ts.error },
  "cursor timeout must match TS",
);
assert.equal(curSlow.rs.status, "error");
assert.equal(curSlow.rs.error, "Timed out after 800ms (aborted)");

await patchBoth(cursorIds, { prompt: "CLOSE_STDOUT_LINGER", timeout_ms: 800 });
const tEof = Date.now();
const curEofLinger = await runAndWait("cursor stdout-eof linger timeout", cursorIds);
assert.ok(Date.now() - tEof < 8000, `cursor stdout-eof linger took too long: ${Date.now() - tEof}ms`);
assert.deepEqual(
  {
    status: curEofLinger.rs.status,
    error: curEofLinger.rs.error,
    output: curEofLinger.rs.output_truncated,
  },
  {
    status: curEofLinger.ts.status,
    error: curEofLinger.ts.error,
    output: curEofLinger.ts.output_truncated,
  },
  "cursor stdout-eof linger timeout must match TS",
);
assert.equal(curEofLinger.rs.status, "error");
assert.equal(curEofLinger.rs.error, "Timed out after 800ms (aborted)");
assert.equal(curEofLinger.rs.output_truncated, "eof-then-linger");

// 3. Antigravity provider: run 1 (new), run 2 (Rust session/load continuity vs documented TS bug),
//    bypassPermissions ASK_PERM, default permission ASK_PERM timeout, ERR_MAX_TOKENS, ERR_RPC, CRASH, SLOW_CANCEL timeout.
await setDefaultProvider("antigravity");
const agIds = await createScheduleBoth("create antigravity schedule", {
  name: "Antigravity job",
  cron_expr: "0 0 1 1 *",
  prompt: "WHOAMI",
  permission_mode: "bypassPermissions",
  _expectProvider: "antigravity",
});
const agRun1 = await runAndWait("antigravity run 1", agIds);
const parseSid = (side, out) => {
  const m = String(out ?? "").match(/SID:([^\s]+)/);
  assert.ok(m, `${side}: missing SID in output: ${JSON.stringify(out)}`);
  return m[1];
};
for (const side of ["ts", "rs"]) {
  assert.equal(agRun1[side].status, "done", `ag run 1 (${side}): ${JSON.stringify(agRun1[side])}`);
  assert.equal(agRun1[side].error, null);
  assert.ok(UUID.test(agRun1[side].session_id), `ag run 1 (${side}) session_id not uuid`);
}
const agSid1 = { ts: parseSid("ts", agRun1.ts.output_truncated), rs: parseSid("rs", agRun1.rs.output_truncated) };

// Documented deviation (docs/deviations.md): in TS b22b8718, scheduler-runner.ts `break` on `done`
// closes AntigravityProvider's single-use `live.channel.iterator` while leaving `live` in `this.live`,
// so Run 2 on the same Antigravity schedule yields zero events (`output_truncated: null`).
// Rust closes `agy` after Run 1 and re-opens via `session/load` on Run 2, continuing the same ACP conversation.
const agRun2 = await runAndWait("antigravity run 2 continuity", agIds);
assert.equal(agRun2.ts.status, "done");
assert.equal(agRun2.ts.output_truncated, null, "TS b22b8718 closes single-use live.channel.iterator after run 1");
assert.equal(agRun2.rs.status, "done", `ag run 2 (rs): ${JSON.stringify(agRun2.rs)}`);
assert.equal(agRun2.rs.session_id, agRun1.rs.session_id, "ag run 2 (rs) reuses schedule session");
assert.equal(parseSid("rs", agRun2.rs.output_truncated), agSid1.rs, "ag run 2 (rs) continues same ACP conversation");

// Use fresh Antigravity schedules for each remaining case so TS and Rust compare head-to-head on Run 1.
const agPermBypassIds = await createScheduleBoth("antigravity ASK_PERM bypass", {
  name: "Antigravity perm bypass",
  cron_expr: "0 0 1 1 *",
  prompt: "ASK_PERM",
  permission_mode: "bypassPermissions",
  _expectProvider: "antigravity",
});
const agPermBypass = await runAndWait("antigravity ASK_PERM bypass", agPermBypassIds);
assert.deepEqual(
  { status: agPermBypass.rs.status, error: agPermBypass.rs.error, output: agPermBypass.rs.output_truncated },
  { status: agPermBypass.ts.status, error: agPermBypass.ts.error, output: agPermBypass.ts.output_truncated },
  "antigravity bypass permission must match TS",
);
assert.equal(agPermBypass.rs.output_truncated, "PERM:opt-allow");

const agPermDefaultIds = await createScheduleBoth("antigravity ASK_PERM default", {
  name: "Antigravity perm default",
  cron_expr: "0 0 1 1 *",
  prompt: "ASK_PERM",
  permission_mode: "default",
  _expectProvider: "antigravity",
});
await patchBoth(agPermDefaultIds, { timeout_ms: 800 });
const agPermDefault = await runAndWait("antigravity ASK_PERM default timeout", agPermDefaultIds);
assert.deepEqual(
  { status: agPermDefault.rs.status, error: agPermDefault.rs.error },
  { status: agPermDefault.ts.status, error: agPermDefault.ts.error },
  "antigravity default permission timeout must match TS",
);
assert.equal(agPermDefault.rs.status, "error");
assert.equal(agPermDefault.rs.error, "Timed out after 800ms (aborted)");

const agMaxTokIds = await createScheduleBoth("antigravity ERR_MAX_TOKENS", {
  name: "Antigravity max_tokens",
  cron_expr: "0 0 1 1 *",
  prompt: "ERR_MAX_TOKENS",
  permission_mode: "bypassPermissions",
  _expectProvider: "antigravity",
});
const agMaxTok = await runAndWait("antigravity ERR_MAX_TOKENS", agMaxTokIds);
assert.deepEqual(
  { status: agMaxTok.rs.status, error: agMaxTok.rs.error, output: agMaxTok.rs.output_truncated },
  { status: agMaxTok.ts.status, error: agMaxTok.ts.error, output: agMaxTok.ts.output_truncated },
  "antigravity max_tokens must match TS",
);
assert.equal(agMaxTok.rs.error, "Antigravity stopped: the reply reached its length limit.");

const agRpcIds = await createScheduleBoth("antigravity ERR_RPC", {
  name: "Antigravity rpc error",
  cron_expr: "0 0 1 1 *",
  prompt: "ERR_RPC",
  permission_mode: "bypassPermissions",
  _expectProvider: "antigravity",
});
const agRpcErr = await runAndWait("antigravity ERR_RPC", agRpcIds);
assert.deepEqual(
  { status: agRpcErr.rs.status, error: agRpcErr.rs.error },
  { status: agRpcErr.ts.status, error: agRpcErr.ts.error },
  "antigravity RPC error must match TS",
);
assert.equal(agRpcErr.rs.error, "Antigravity: fixture prompt failure");

const agCrashIds = await createScheduleBoth("antigravity CRASH", {
  name: "Antigravity crash",
  cron_expr: "0 0 1 1 *",
  prompt: "CRASH",
  permission_mode: "bypassPermissions",
  _expectProvider: "antigravity",
});
const agCrash = await runAndWait("antigravity CRASH", agCrashIds);
assert.deepEqual(
  { status: agCrash.rs.status, error: agCrash.rs.error },
  { status: agCrash.ts.status, error: agCrash.ts.error },
  "antigravity unexpected exit must match TS",
);
assert.ok(agCrash.rs.error.includes("Antigravity stopped unexpectedly (exit code 42)"), `err=${agCrash.rs.error}`);

const agSlowIds = await createScheduleBoth("antigravity SLOW_CANCEL", {
  name: "Antigravity timeout",
  cron_expr: "0 0 1 1 *",
  prompt: "SLOW_CANCEL",
  permission_mode: "bypassPermissions",
  _expectProvider: "antigravity",
});
await patchBoth(agSlowIds, { timeout_ms: 800 });
const agSlow = await runAndWait("antigravity SLOW_CANCEL timeout", agSlowIds);
assert.deepEqual(
  { status: agSlow.rs.status, error: agSlow.rs.error },
  { status: agSlow.ts.status, error: agSlow.ts.error },
  "antigravity timeout must match TS",
);
assert.equal(agSlow.rs.error, "Timed out after 800ms (aborted)");

// 4. Unknown provider: fails before creating any session, matching TS exact error text.
const unknownIds = await createScheduleBoth("create unknown-provider schedule seed", {
  name: "Unknown provider job",
  cron_expr: "0 0 1 1 *",
  prompt: "hello",
  _expectProvider: "antigravity",
});
for (const side of ["ts", "rs"]) {
  dbs[side].query("UPDATE schedules SET provider_id = 'no-such-provider', session_id = NULL WHERE id = ?").run(unknownIds[side]);
}
const unknownRun = await runAndWait("unknown provider", unknownIds);
assert.deepEqual(
  { status: unknownRun.rs.status, error: unknownRun.rs.error, session_id: unknownRun.rs.session_id },
  { status: unknownRun.ts.status, error: unknownRun.ts.error, session_id: unknownRun.ts.session_id },
  "unknown provider error must match TS",
);
assert.equal(unknownRun.rs.status, "error");
assert.equal(unknownRun.rs.error, 'Provider "no-such-provider" not found');
assert.equal(unknownRun.rs.session_id, null);

dbs.ts.close();
dbs.rs.close();
finish("p8-schedule-providers");
