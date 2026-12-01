import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { spawn } from "node:child_process";
import assert from "node:assert/strict";
import { call, compare, compareIds, finish, HOMES, maskPaths } from "/contracts/basic-lib.mjs";

const root = "/api/antigravity-accounts";
maskPaths(HOMES.ts, HOMES.rs);

// Register a scratch project for the chat usage panel route.
const projPath = "/scratch/ag-usage-proj";
mkdirSync(projPath, { recursive: true });
await compare("register project for usage panel", "/api/projects", "POST", {
  name: "ag-usage",
  path: projPath,
}, { normalize: (r) => r.status });

const normalizeUsage = (u) => {
  if (!u || typeof u !== "object") return u;
  const copy = structuredClone(u);
  if (typeof copy.lastFetchedAt === "string") {
    assert.equal(new Date(copy.lastFetchedAt).toISOString(), copy.lastFetchedAt);
    copy.lastFetchedAt = "TIMESTAMP";
  }
  for (const key of ["session", "weekly"]) {
    if (copy[key] && typeof copy[key] === "object") {
      if (typeof copy[key].resetsInMinutes === "number") copy[key].resetsInMinutes = "MINS";
      if (typeof copy[key].resetsInHours === "number") copy[key].resetsInHours = "HOURS";
    }
  }
  if (Array.isArray(copy.weeklyScoped)) {
    for (const b of copy.weeklyScoped) {
      if (typeof b.resetsInMinutes === "number") b.resetsInMinutes = "MINS";
      if (typeof b.resetsInHours === "number") b.resetsInHours = "HOURS";
    }
  }
  return copy;
};

const normalizeUsageMap = (res) => {
  const out = structuredClone(res);
  if (out.body?.data && typeof out.body.data === "object") {
    for (const [k, v] of Object.entries(out.body.data)) {
      out.body.data[k] = normalizeUsage(v);
    }
  }
  return out;
};

const normalizeAccountRow = (row) => {
  if (!row || typeof row !== "object") return row;
  const copy = structuredClone(row);
  if (typeof copy.addedAt === "string") copy.addedAt = "ADDED_AT";
  return copy;
};

// 1. Baseline: empty account table + disconnected LS status
await compare("empty account table", root, "GET");
await compare("disconnected ambient LS account status", "/api/settings/ai/providers/antigravity/account", "GET");

// 2. Seeded account with CLI fallback, strategy, status, pick, removal
for (const side of ["ts", "rs"]) {
  const db = new Database(HOMES[side] + (side === "ts" ? "/ppm.db" : "/ppm-rs.db"));
  db.query("INSERT INTO antigravity_accounts(id,label,email,home,added_at) VALUES (?,?,?,?,?)")
    .run("fixture-account", "Fixture", "fixture@example.invalid", "", "2026-01-01");
  db.close();
}
await compare("list stored account", root, "GET");
await compare("usage from the fixture CLI", root + "/usage", "GET", undefined, {
  expectStatus: 200,
  normalize(response) {
    const usage = response.body.data["fixture-account"];
    assert.equal(usage.sevenDay, 0.25);
    assert.equal(usage.fiveHour, 0.5);
    return normalizeUsageMap(response);
  },
});
await compare("pick the fixture account", root + "/pick", "POST", {});
for (const strategy of ["invalid", "fill-first", "round-robin", "lowest-usage"]) {
  await compare("set " + strategy, root + "/strategy", "PUT", { strategy });
  await compare("read persisted strategy", root, "GET");
}
for (const status of ["invalid", "disabled", "active"]) {
  await compare("account status " + status, root + "/fixture-account", "PATCH", { status });
}
await compare("missing account", root + "/missing", "PATCH", { status: "active" });
await compare("remove account", root + "/fixture-account", "DELETE");
await compare("list after removal", root, "GET");

// 3. Ambient Language Server discovery, default account sync, and usage panel
const ambientLs = spawn("/scratch/fixture-antigravity-ls", [
  "--ambient-fixture",
  "--csrf_token",
  "ambient-csrf-token",
], {
  env: { HOME: "/scratch/home", PATH: process.env.PATH ?? "/usr/bin" },
  stdio: "ignore",
});
const ambientDaemonDir = "/scratch/home/.gemini/antigravity/daemon";
for (let i = 0; i < 100; i++) {
  if (existsSync(join(ambientDaemonDir, `ls_fixture_${ambientLs.pid}.json`))) break;
  await Bun.sleep(20);
}
assert.ok(
  existsSync(join(ambientDaemonDir, `ls_fixture_${ambientLs.pid}.json`)),
  "ambient fixture LS failed to write daemon discovery file",
);

try {
  await compare("connected ambient LS account status", "/api/settings/ai/providers/antigravity/account", "GET", undefined, {
    expectStatus: 200,
    normalize(res) {
      assert.equal(res.body.data.connected, true);
      assert.equal(res.body.data.name, "Ambient Desktop");
      assert.equal(res.body.data.email, "ambient@example.invalid");
      assert.equal(res.body.data.planName, "Google AI Pro");
      const out = structuredClone(res);
      out.body.data.usage = normalizeUsage(out.body.data.usage);
      return out;
    },
  });

  await compare("GET accounts syncs default ambient LS account", root, "GET", undefined, {
    expectStatus: 200,
    normalize(res) {
      const out = structuredClone(res);
      out.body.data.accounts = out.body.data.accounts.map(normalizeAccountRow);
      assert.equal(out.body.data.accounts.length, 1);
      assert.equal(out.body.data.accounts[0].id, "default");
      assert.equal(out.body.data.accounts[0].email, "ambient@example.invalid");
      assert.equal(out.body.data.accounts[0].planType, "Google AI Pro");
      return out;
    },
  });

  await compare(
    "usage panel reads live ambient LS quota",
    "/api/project/ag-usage/chat/usage?providerId=antigravity&refresh=1",
    "GET",
    undefined,
    {
      expectStatus: 200,
      normalize(res) {
        const out = structuredClone(res);
        out.body.data = normalizeUsage(out.body.data);
        assert.equal(out.body.data.activeAccountId, "default");
        assert.equal(out.body.data.activeAccountLabel, "Ambient Desktop · Google AI Pro");
        assert.equal(out.body.data.fiveHour, 0.30000000000000004);
        return out;
      },
    },
  );
} finally {
  ambientLs.kill("SIGTERM");
  rmSync(ambientDaemonDir, { recursive: true, force: true });
  await Bun.sleep(50);
}

// With ambient LS stopped, usage panel falls back to CLI agy /usage
await compare(
  "usage panel CLI fallback when ambient LS stops",
  "/api/project/ag-usage/chat/usage?providerId=antigravity&refresh=1",
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize(res) {
      const out = structuredClone(res);
      out.body.data = normalizeUsage(out.body.data);
      assert.equal(out.body.data.fiveHour, 0.5);
      assert.equal(out.body.data.sevenDay, 0.25);
      return out;
    },
  },
);

// Remove default account before isolated login tests
await compare("remove synced default account", root + "/default", "DELETE");

// 4. Login validation, headers, failure cleanup, cancel cleanup
await compare("relogin default rejected", root + "/login", "POST", { accountId: "default" }, { expectStatus: 400 });
await compare("relogin missing account rejected", root + "/login", "POST", { accountId: "does-not-exist" }, {
  expectStatus: 400,
  headers: ["cache-control"],
});
await compare("status unknown login id", root + "/login/no-such-id/status", "GET", undefined, {
  expectStatus: 200,
  headers: ["cache-control"],
});
await compare("callback missing code", root + "/login/no-such-id/callback", "POST", {}, {
  expectStatus: 400,
  headers: ["cache-control"],
});

// 4a. Pending login cancelled via DELETE removes home dir
const [cancelTs, cancelRs] = await compare("start login for cancel", root + "/login", "POST", { label: "Cancel Me" }, {
  expectStatus: 200,
  headers: ["cache-control"],
  normalize(res) {
    assert.equal(res["cache-control"], "no-store");
    assert.equal(res.body.data.authUrl, "https://accounts.google.com/o/oauth2/auth?state=fixture");
    const out = structuredClone(res);
    out.body.data.id = "ID";
    return out;
  },
});
const cancelIds = { ts: cancelTs.body.data.id, rs: cancelRs.body.data.id };
for (const side of ["ts", "rs"]) {
  assert.ok(existsSync(join(HOMES[side], "antigravity-accounts", cancelIds[side])), `${side} login home should exist`);
}
await compareIds("pending status before cancel", cancelIds, (id) => `${root}/login/${id}/status`, "GET", undefined, {
  headers: ["cache-control"],
});
await compareIds("cancel pending login", cancelIds, (id) => `${root}/login/${id}`, "DELETE");
await compareIds("status after cancel", cancelIds, (id) => `${root}/login/${id}/status`, "GET", undefined, {
  headers: ["cache-control"],
});
for (const side of ["ts", "rs"]) {
  assert.ok(
    !existsSync(join(HOMES[side], "antigravity-accounts", cancelIds[side])),
    `${side} cancelled login home must be cleaned up`,
  );
}

// 4b. Rejected code cleans up isolated account home dir
const [badTs, badRs] = await compare("start login for rejected code", root + "/login", "POST", { label: "Reject Me" }, {
  expectStatus: 200,
  headers: ["cache-control"],
  normalize(res) {
    const out = structuredClone(res);
    out.body.data.id = "ID";
    return out;
  },
});
const badIds = { ts: badTs.body.data.id, rs: badRs.body.data.id };
await compareIds(
  "callback with invalid code",
  badIds,
  (id) => `${root}/login/${id}/callback`,
  "POST",
  { code: "fixture-invalid" },
  { headers: ["cache-control"] },
);
await compareIds("status after failed callback", badIds, (id) => `${root}/login/${id}/status`, "GET", undefined, {
  headers: ["cache-control"],
});
for (const side of ["ts", "rs"]) {
  assert.ok(
    !existsSync(join(HOMES[side], "antigravity-accounts", badIds[side])),
    `${side} failed login home must be cleaned up`,
  );
}

// 5. Concurrent callback (409) + cancel during submitting (no-op) + LS metadata enrichment on login
const [slowTs, slowRs] = await compare("start login for slow exchange + LS metadata", root + "/login", "POST", {}, {
  expectStatus: 200,
  headers: ["cache-control"],
  normalize(res) {
    const out = structuredClone(res);
    out.body.data.id = "ID";
    return out;
  },
});
const acctIds = { ts: slowTs.body.data.id, rs: slowRs.body.data.id };

const firstCallbacks = Promise.all([
  call("ts", `${root}/login/${acctIds.ts}/callback`, "POST", { code: "fixture-slow-code" }),
  call("rs", `${root}/login/${acctIds.rs}/callback`, "POST", { code: "fixture-slow-code" }),
]);
await Bun.sleep(100);

// Concurrent second callback must answer 409 on both sides with Cache-Control: no-store
await compareIds(
  "concurrent second callback returns 409",
  acctIds,
  (id) => `${root}/login/${id}/callback`,
  "POST",
  { code: "fixture-slow-code" },
  { headers: ["cache-control"] },
);
// DELETE while submitting must NOT abort or remove the flow
await compareIds("cancel during submitting is a no-op", acctIds, (id) => `${root}/login/${id}`, "DELETE");

const [doneTs, doneRs] = await firstCallbacks;
for (const [side, res] of [["ts", doneTs], ["rs", doneRs]]) {
  assert.equal(res.status, 200, `${side} slow callback failed: ${JSON.stringify(res.body)}`);
  assert.equal(res.headers["cache-control"], "no-store");
  assert.equal(res.body.data.state, "done");
  assert.equal(res.body.data.account.id, acctIds[side]);
  assert.equal(res.body.data.account.label, "Fixture LS User");
  assert.equal(res.body.data.account.email, "ls@example.invalid");
  assert.equal(res.body.data.account.planType, "Google AI Pro");
}

// Status after completion stays readable (proving DELETE during submission did not delete it)
await compareIds("status after done", acctIds, (id) => `${root}/login/${id}/status`, "GET", undefined, {
  headers: ["cache-control"],
  normalize(res) {
    const out = structuredClone(res);
    out.body.data.account = normalizeAccountRow(out.body.data.account);
    return out;
  },
});
// Repeat callback after done returns the settled done response
await compareIds(
  "callback after done returns settled state",
  acctIds,
  (id) => `${root}/login/${id}/callback`,
  "POST",
  { code: "fixture-slow-code" },
  {
    headers: ["cache-control"],
    normalize(res) {
      const out = structuredClone(res);
      out.body.data.account = normalizeAccountRow(out.body.data.account);
      return out;
    },
  },
);

// Usage panel + /api/antigravity-accounts/usage for isolated account
await compareIds(
  "usage panel for isolated account",
  acctIds,
  (id) => `/api/project/ag-usage/chat/usage?providerId=antigravity&accountId=${id}`,
  "GET",
  undefined,
  {
    normalize(res) {
      const out = structuredClone(res);
      out.body.data = normalizeUsage(out.body.data);
      assert.equal(out.body.data.activeAccountLabel, "Fixture LS User · Google AI Pro");
      return out;
    },
  },
);

// 6. Relogin restarts managed LS and updates email + planType + label
const [reTs, reRs] = await compareIds(
  "start relogin for isolated account",
  acctIds,
  () => `${root}/login`,
  "POST",
  (id) => ({ accountId: id }),
  {
    headers: ["cache-control"],
    normalize(res) {
      const out = structuredClone(res);
      out.body.data.id = "FLOW_ID";
      return out;
    },
  },
);
const reloginFlowIds = { ts: reTs.body.data.id, rs: reRs.body.data.id };
const [reDoneTs, reDoneRs] = await Promise.all([
  call("ts", `${root}/login/${reloginFlowIds.ts}/callback`, "POST", { code: "fixture-relogin-code" }),
  call("rs", `${root}/login/${reloginFlowIds.rs}/callback`, "POST", { code: "fixture-relogin-code" }),
]);
for (const [side, res] of [["ts", reDoneTs], ["rs", reDoneRs]]) {
  assert.equal(res.status, 200, `${side} relogin callback failed: ${JSON.stringify(res.body)}`);
  assert.equal(res.body.data.state, "done");
  assert.equal(res.body.data.account.id, acctIds[side]);
  assert.equal(res.body.data.account.label, "Relogin User");
  assert.equal(res.body.data.account.email, "relogin@example.invalid");
  assert.equal(res.body.data.account.planType, "Google AI Ultra");
}

// 7. Relogin to an account whose LS fails -> usage falls back to CLI agy /usage
const [fbStartTs, fbStartRs] = await Promise.all([
  call("ts", `${root}/login`, "POST", { accountId: acctIds.ts, label: "Fallback Label" }),
  call("rs", `${root}/login`, "POST", { accountId: acctIds.rs, label: "Fallback Label" }),
]);
const [fbDoneTs, fbDoneRs] = await Promise.all([
  call("ts", `${root}/login/${fbStartTs.body.data.id}/callback`, "POST", { code: "fixture-ls-down-code" }),
  call("rs", `${root}/login/${fbStartRs.body.data.id}/callback`, "POST", { code: "fixture-ls-down-code" }),
]);
for (const [side, res] of [["ts", fbDoneTs], ["rs", fbDoneRs]]) {
  assert.equal(res.status, 200, `${side} fallback relogin failed: ${JSON.stringify(res.body)}`);
  assert.equal(res.body.data.account.label, "Fallback Label");
  assert.equal(res.body.data.account.email, "relogin@example.invalid");
  assert.equal(res.body.data.account.planType, "Google AI Ultra");
}
await compareIds(
  "usage panel falls back to CLI when isolated LS is down",
  acctIds,
  (id) => `/api/project/ag-usage/chat/usage?providerId=antigravity&accountId=${id}&refresh=1`,
  "GET",
  undefined,
  {
    normalize(res) {
      const out = structuredClone(res);
      out.body.data = normalizeUsage(out.body.data);
      assert.equal(out.body.data.fiveHour, 0.5);
      assert.equal(out.body.data.sevenDay, 0.25);
      assert.equal(out.body.data.activeAccountLabel, "Fallback Label · Google AI Ultra");
      return out;
    },
  },
);

// 8. Delete isolated account stops LS and cleans up home directory
await compareIds("delete isolated account", acctIds, (id) => `${root}/${id}`, "DELETE");
for (const side of ["ts", "rs"]) {
  assert.ok(
    !existsSync(join(HOMES[side], "antigravity-accounts", acctIds[side])),
    `${side} deleted account home must be removed`,
  );
}

finish("basic-antigravity-accounts");
