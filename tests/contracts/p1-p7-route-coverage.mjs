// P1-P7 route sweep. Runs inside the bwrap namespace of run-p1.sh, against the Rust listener and the
// pinned TypeScript listener at once. Prints the coverage document between @@DOC-BEGIN@@ and @@DOC-END@@.
// Exit codes: 0 clean, 3 gaps or unexpected flags found (report is complete), 1 dead listener,
// crash or capacity failure.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { join } from "node:path";

// Named allowlist for HTTP flags where pinned TS b22b8718 intentionally returns the exact same
// status (and content-type when specified) on this empty/airgapped sweep probe. Never blanket-ignore
// 5xx or HTML: any unlisted route, status drift, content-type drift, or extra flag stays flagged.
export const EXPECTED_FLAGS = Object.freeze({
  "DELETE /api/project/:projectName/files/delete": {
    flag: "5XX-BOTH",
    status: 500,
    ts: "src/server/routes/files.ts:340,347 (errorStatus: src/server/helpers/error-status.ts:9)",
    reason: "Sweep sends DELETE with an empty body; c.req.json() throws SyntaxError and TS errorStatus maps it to 500.",
  },
  "POST /api/project/:projectName/git/publish": {
    flag: "5XX-BOTH",
    status: 500,
    ts: "src/server/routes/git.ts:709-715",
    reason: "Probe repo has no commits or remote; gitWorkflowService.publish throws and TS catch returns 500.",
  },
  "POST /api/project/:projectName/git/pull": {
    flag: "5XX-BOTH",
    status: 500,
    ts: "src/server/routes/git.ts:697-706",
    reason: "Probe repo has no upstream or remote; gitWorkflowService.pull throws and TS catch returns 500.",
  },
  "POST /api/project/:projectName/git/push": {
    flag: "5XX-BOTH",
    status: 500,
    ts: "src/server/routes/git.ts:671-694",
    reason: "Probe repo has no remote or upstream; gitService.push throws and TS catch returns 500.",
  },
  "POST /api/project/:projectName/git/stash": {
    flag: "5XX-BOTH",
    status: 500,
    ts: "src/server/routes/git.ts:769-780",
    reason: "Probe repo has no initial commit yet (git init + untracked file); gitWorkflowService.stash throws and TS catch returns 500.",
  },
  "GET /api/mcp-auth/callback": {
    flag: "HTML-FALSE-GREEN",
    status: 404,
    ct: "text/html",
    ts: "src/server/routes/mcp-auth.ts:87-96 (mounted at src/server/index.ts:252)",
    reason: "OAuth browser redirect callback intentionally renders a 404 text/html page when state is missing/unknown.",
  },
  "POST /api/notifications/push/test": {
    flag: "5XX-BOTH",
    status: 502,
    ts: "src/server/routes/notifications.ts:93-117",
    reason: "Scratch DB has no web-push subscriptions (result.sent === 0); TS explicitly returns 502.",
  },
  "POST /api/settings/design/skill": {
    flag: "5XX-BOTH",
    status: 500,
    ts: "src/server/routes/design-settings.ts:101-112 (download: src/services/design/design-skill-install.service.ts:41)",
    reason: "Attempts to fetch ui-ux-pro-max-cli from registry.npmjs.org inside the airgapped (--unshare-net) namespace; TS catch returns 500.",
  },
});

export const mimeEssence = (r) => (r.ct ?? "").split(";")[0].trim().toLowerCase();
const isHtml = (r) => mimeEssence(r) === "text/html";

export function notes(row) {
  const f = [];
  const { rust: r, ts: t } = row;
  if (r.status === 501) f.push("GAP-501");
  if (r.status === 0) f.push("DEAD");
  else if (r.status >= 500 && r.status !== 501) f.push(t.status >= 500 ? "5XX-BOTH" : "5XX");
  if (isHtml(r) && row.phase !== "static") f.push("HTML-FALSE-GREEN");
  if (r.status === 405 && t.status !== 405) f.push("405-FALSE-GREEN");
  if (r.status === 404 && r.len === 0 && t.status !== 404) f.push("ROUTE-MISS-404");
  if (r.status !== 501 && Math.floor(r.status / 100) !== Math.floor(t.status / 100)) f.push("CLASS-DIFF");
  else if (r.status !== t.status && r.status !== 501) f.push("STATUS-DIFF");
  return f;
}

export function classifyRow(row) {
  const baseFlags = notes(row);
  const entry = EXPECTED_FLAGS[`${row.method} ${row.path}`] ?? null;
  const mediaMismatch =
    entry?.ct !== undefined &&
    (mimeEssence(row.rust) !== entry.ct || mimeEssence(row.ts) !== entry.ct);
  const flags = mediaMismatch ? [...baseFlags, "MEDIA-TYPE-DIFF"] : baseFlags;
  const matched =
    entry !== null &&
    !mediaMismatch &&
    baseFlags.length === 1 &&
    baseFlags[0] === entry.flag &&
    row.rust.status === entry.status &&
    row.ts.status === entry.status;
  return {
    flags,
    allowed: matched ? entry : null,
    unexpectedFlags: matched ? [] : flags,
  };
}

export function computeExitCode({ dead, capacity, rows, negatives, wsRows, wsVerdictFn }) {
  const gaps = rows.filter((r) => r.flags.includes("GAP-501"));
  const flagged = rows.filter((r) => r.unexpectedFlags.some((x) => x !== "GAP-501"));
  const bad =
    dead.length ||
    capacity.some((c) => !c.pass) ||
    rows.some((r) => r.flags.some((x) => ["DEAD", "CRASHED-AFTER"].includes(x)));
  if (bad) return 1;
  if (
    gaps.length ||
    flagged.length ||
    negatives.some((n) => (!n.same && !n.gap) || n.html) ||
    wsRows.some((w) => wsVerdictFn(w.rust, w.ts) !== "same")
  ) {
    return 3;
  }
  return 0;
}

function verifyFlagEnforcement() {
  const mkRow = (method, path, rStatus, tStatus, rCt = "application/json", tCt = "application/json", phase = "P4") => {
    const row = {
      method,
      path,
      phase,
      rust: { status: rStatus, ct: rCt, len: 20 },
      ts: { status: tStatus, ct: tCt, len: 20 },
    };
    return { ...row, ...classifyRow(row) };
  };
  const evalRows = (rows) =>
    computeExitCode({ dead: [], capacity: [{ pass: true }], rows, negatives: [], wsRows: [], wsVerdictFn: () => "same" });

  // 1. All 8 allowlisted routes with their exact matching statuses/types exit 0.
  const baseline = Object.entries(EXPECTED_FLAGS).map(([key, spec]) => {
    const [method, path] = key.split(" ");
    const ct = spec.ct ?? "application/json";
    return mkRow(method, path, spec.status, spec.status, ct, ct);
  });
  assert.equal(baseline.every((r) => r.allowed !== null && r.unexpectedFlags.length === 0), true, "allowlisted baseline");
  assert.equal(evalRows(baseline), 0, "baseline with only allowlisted flags must exit 0");

  // 2. A fake new un-allowlisted 5XX-BOTH route must be caught and exit 3.
  const fake5xxBoth = mkRow("POST", "/api/project/:projectName/git/fake-new-500", 500, 500);
  assert.deepEqual(fake5xxBoth.unexpectedFlags, ["5XX-BOTH"]);
  assert.equal(evalRows([...baseline, fake5xxBoth]), 3, "fake new 5XX-BOTH must fail with exit 3");

  // 3. A fake Rust-only 5XX route must be caught and exit 3.
  const fakeRust5xx = mkRow("GET", "/api/projects", 500, 200, "application/json", "application/json", "P1");
  assert.deepEqual(fakeRust5xx.unexpectedFlags, ["5XX", "CLASS-DIFF"]);
  assert.equal(evalRows([...baseline, fakeRust5xx]), 3, "fake Rust-only 5XX must fail with exit 3");

  // 4. An allowlisted route whose status drifts (either side or both) must NOT be suppressed.
  const driftedOne = mkRow("POST", "/api/notifications/push/test", 500, 502, "application/json", "application/json", "shared");
  assert.equal(driftedOne.allowed, null);
  assert.deepEqual(driftedOne.unexpectedFlags, ["5XX-BOTH", "STATUS-DIFF"]);
  assert.equal(evalRows([driftedOne]), 3, "status drift on allowlisted route must exit 3");

  const driftedBoth = mkRow("POST", "/api/notifications/push/test", 500, 500, "application/json", "application/json", "shared");
  assert.equal(driftedBoth.allowed, null);
  assert.deepEqual(driftedBoth.unexpectedFlags, ["5XX-BOTH"]);
  assert.equal(evalRows([driftedBoth]), 3, "expected status mismatch on allowlisted route must exit 3");

  // 5. A fake HTML-FALSE-GREEN route, drifted mcp-auth status, and MIME-essence mismatches must all exit 3.
  const fakeHtml = mkRow("GET", "/api/projects", 200, 200, "text/html", "application/json", "P1");
  assert.deepEqual(fakeHtml.unexpectedFlags, ["HTML-FALSE-GREEN"]);
  assert.equal(evalRows([fakeHtml]), 3, "fake HTML-FALSE-GREEN must exit 3");

  const driftedCallback = mkRow("GET", "/api/mcp-auth/callback", 200, 200, "text/html", "text/html", "P5");
  assert.equal(driftedCallback.allowed, null);
  assert.deepEqual(driftedCallback.unexpectedFlags, ["HTML-FALSE-GREEN"]);
  assert.equal(evalRows([driftedCallback]), 3, "status drift on allowlisted HTML route must exit 3");

  // TS 404 text/html vs Rust 404 application/json (no notes() flags, but expected media type drifted).
  const callbackJson = mkRow("GET", "/api/mcp-auth/callback", 404, 404, "application/json", "text/html; charset=UTF-8", "P5");
  assert.equal(callbackJson.allowed, null);
  assert.deepEqual(callbackJson.unexpectedFlags, ["MEDIA-TYPE-DIFF"]);
  assert.equal(evalRows([callbackJson]), 3, "Rust JSON vs TS HTML on allowlisted HTML route must exit 3");

  // MIME essence must match exactly (reject prefix/substring lookalikes like text/html-extra).
  const callbackExtra = mkRow("GET", "/api/mcp-auth/callback", 404, 404, "text/html-extra", "text/html", "P5");
  assert.equal(callbackExtra.allowed, null);
  assert.deepEqual(callbackExtra.unexpectedFlags, ["MEDIA-TYPE-DIFF"]);
  assert.equal(evalRows([callbackExtra]), 3, "text/html-extra must not match normalized text/html essence");

  const callbackExtraBoth = mkRow("GET", "/api/mcp-auth/callback", 404, 404, "text/html-extra", "text/html-extra", "P5");
  assert.equal(callbackExtraBoth.allowed, null);
  assert.deepEqual(callbackExtraBoth.unexpectedFlags, ["MEDIA-TYPE-DIFF"]);
  assert.equal(evalRows([callbackExtraBoth]), 3, "text/html-extra on both sides must exit 3");

  // Normalized MIME essence with charset parameters and mixed case still matches cleanly.
  const callbackParams = mkRow("GET", "/api/mcp-auth/callback", 404, 404, "TEXT/HTML; charset=utf-8", "text/html; charset=UTF-8", "P5");
  assert.notEqual(callbackParams.allowed, null);
  assert.deepEqual(callbackParams.unexpectedFlags, []);
  assert.equal(evalRows([callbackParams]), 0, "normalized text/html with charset parameters must exit 0");
}

verifyFlagEnforcement();
if (process.argv.includes("--self-test")) {
  console.log("PASS p1-p7-route-coverage allowlist & fake-flag self-test (8 allowlisted, 9 negative cases)");
  process.exit(0);
}

const RUST = Number(process.env.PPM_RS_PORT), TS = Number(process.env.PPM_REF_PORT);
const rustHome = process.env.PPM_RS_HOME, tsHome = process.env.PPM_HOME;
for (const h of [rustHome, tsHome]) if (!h?.startsWith("/scratch/")) throw new Error("run in the scratch namespace");
const PROJECT = "coverage-project";

const tokenOf = {
  rust: () => { const db = new Database(join(rustHome, "ppm-rs.db"), { readonly: true }); const r = db.query("SELECT token FROM auth").get(); db.close(); return r.token; },
  ts: () => { const db = new Database(join(tsHome, "ppm.db"), { readonly: true }); const r = db.query("SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'").get(); db.close(); return r.token; },
};
// Read once per listener and again only after a 401: parallel readers of a live WAL database get SQLITE_BUSY.
const cached = {};
const tokenFor = (who, refresh = false) => { if (refresh || !cached[who]) { try { cached[who] = tokenOf[who](); } catch (e) { if (!cached[who]) throw e; } } return cached[who]; };
const base = { rust: "http://127.0.0.1:" + RUST, ts: "http://127.0.0.1:" + TS };

// ---- phase of each mounted route -------------------------------------------------------------
const OWNED = [
  [/^\/api\/health(\/|$)|^\/api\/info(\/|$)|^\/api\/auth(\/|$)|^\/api\/feature-intros(\/|$)|^\/api\/project\/:[^/]+\/workspace(\/|$)/, "P1"],
  [/^\/api\/projects\/git\/clone$/, "P4"],
  [/^\/api\/projects(\/|$)/, "P1"],
  [/^\/api\/fs(\/|$)|^\/api\/html-preview(\/|$)|^\/api\/project\/:[^/]+\/files(\/|$)/, "P2"],
  [/^\/api\/project\/:[^/]+\/shell(\/|$)/, "P3"],
  [/^\/api\/project\/:[^/]+\/git(\/|$)/, "P4"],
  [/^\/api\/settings\/mcp(\/|$)|^\/api\/(chat|accounts|approval-rules|tab-tools-mcp|mcp-auth)(\/|$)|^\/api\/project\/:[^/]+\/(chat|tags)(\/|$)/, "P5"],
  [/^\/api\/codex-accounts(\/|$)/, "P6"],
  [/^\/api\/(extensions|ext-mcp|lsp)(\/|$)|^\/api\/project\/:[^/]+\/lsp(\/|$)/, "P7"],
  // Families PLAN.md splits between phases (bootstrap reads in P1, the rest in P8/P10).
  [/^\/api\/(settings|system|notifications)(\/|$)/, "shared"],
];
const phaseOf = (p) => { for (const [re, ph] of OWNED) if (re.test(p)) return ph; return null; };

const inventory = await Bun.file("/scratch/route-inventory.json").json();
const probes = new Map(); // "path method" -> {path, method, phase}
const skippedAll = [];
const outOfScope = new Map();
for (const { method, path } of inventory) {
  if (path === "/*" || path === "*") continue; // static fallback, probed separately
  const phase = phaseOf(path);
  if (!phase) { const fam = path.split("/").slice(0, 3).join("/"); outOfScope.set(fam, (outOfScope.get(fam) ?? 0) + 1); continue; }
  if (method === "ALL" && !path.endsWith("-mcp")) { skippedAll.push(path); continue; } // middleware on a prefix
  for (const m of method === "ALL" ? ["GET", "POST", "DELETE", "PUT", "PATCH", "OPTIONS", "HEAD"] : [method]) probes.set(path + " " + m, { path, method: m, phase });
}
const mountedMethods = new Map();
for (const { path, method } of probes.values()) { if (!mountedMethods.has(path)) mountedMethods.set(path, new Set()); mountedMethods.get(path).add(method); }

// A parameter with a constraint (`:action{abort|continue}`) only matches a value that satisfies it, so
// use the first alternative; any other value would test the router's 404, not the route.
const concrete = (path) => path
  .replace(/:(\w+)(?:\{([^}]+)\})?/g, (_, n, re) => (/^(project|projectName)$/.test(n) || (n === "name" && path.startsWith("/api/projects/"))) ? PROJECT : /^[\w-]+(\|[\w-]+)+$/.test(re ?? "") ? re.split("|")[0] : "9371")
  .replace(/\*/g, "x/y");

// ---- setup: one real project with a git repo on both servers ---------------------------------
mkdirSync("/tmp/" + PROJECT, { recursive: true });
await Bun.spawn(["git", "init", "-q", "/tmp/" + PROJECT]).exited;
await Bun.write("/tmp/" + PROJECT + "/a.txt", "hello\n");
async function call(who, method, path, { body, auth = true, raw, refresh = false } = {}) {
  const t0 = performance.now();
  const headers = {};
  if (auth) headers.Authorization = "Bearer " + tokenFor(who, refresh);
  let payload = raw;
  if (payload === undefined && body !== undefined) { headers["Content-Type"] = "application/json"; payload = JSON.stringify(body); }
  try {
    const r = await fetch(base[who] + path, { method, headers, body: payload, redirect: "manual", signal: AbortSignal.timeout(10000) });
    const ct = r.headers.get("content-type") ?? "";
    const text = ["HEAD"].includes(method) ? "" : await Promise.race([r.text(), Bun.sleep(3000).then(() => "")]).catch(() => "");
    r.body?.cancel().catch(() => {});
    return { status: r.status, ct, len: text.length, head: text.slice(0, 80), ms: performance.now() - t0 };
  } catch (e) { return { status: 0, ct: "", len: 0, head: String(e.name ?? e), ms: performance.now() - t0 }; }
}
for (const who of ["rust", "ts"]) {
  const r = await call(who, "POST", "/api/projects", { body: { path: "/tmp/" + PROJECT, name: PROJECT } });
  if (r.status !== 201 && r.status !== 200) throw new Error(who + " could not register the probe project: " + r.status + " " + r.head);
}

const alive = async (who) => (await call(who, "GET", "/api/health", { auth: false })).status === 200;

// ---- HTTP sweep ------------------------------------------------------------------------------
const bodyOf = (m) => (["POST", "PUT", "PATCH"].includes(m) ? { body: {} } : {});
const rows = [];
const order = [...probes.values()].sort((a, b) => (a.method === "DELETE") - (b.method === "DELETE") || a.path.localeCompare(b.path) || a.method.localeCompare(b.method));
let dead = [];
const applyFlags = (row) => Object.assign(row, classifyRow(row));
for (const p of order) {
  const [rust, ts] = [await call("rust", p.method, concrete(p.path), bodyOf(p.method)), await call("ts", p.method, concrete(p.path), bodyOf(p.method))];
  const row = applyFlags({ ...p, rust, ts });
  // A 401 after an earlier write means the token changed; the next call re-reads it, so ask once more.
  if (rust.status === 401 || ts.status === 401) { row.rust = await call("rust", p.method, concrete(p.path), { ...bodyOf(p.method), refresh: true }); row.ts = await call("ts", p.method, concrete(p.path), { ...bodyOf(p.method), refresh: true }); applyFlags(row); }
  row.healthAfter = { rust: await alive("rust"), ts: await alive("ts") };
  if (!row.healthAfter.rust) { dead.push(p.method + " " + p.path); row.flags.push("CRASHED-AFTER"); row.unexpectedFlags.push("CRASHED-AFTER"); }
  if (!row.healthAfter.ts) { row.flags.push("REFERENCE-DOWN-AFTER"); row.unexpectedFlags.push("REFERENCE-DOWN-AFTER"); }
  rows.push(row);
  if (!row.healthAfter.rust) break;
}

// ---- unmounted methods: both servers must refuse them the same way ------------------------------
const negatives = [];
for (const path of [...mountedMethods.keys()].sort()) {
  const missing = ["PATCH", "PUT", "DELETE", "POST"].find((m) => !mountedMethods.get(path).has(m) && !mountedMethods.get(path).has("OPTIONS"));
  if (!missing || path.endsWith("-mcp")) continue;
  const [rust, ts] = [await call("rust", missing, concrete(path), bodyOf(missing)), await call("ts", missing, concrete(path), bodyOf(missing))];
  negatives.push({ path, method: missing, rust, ts, same: rust.status === ts.status, gap: rust.status === 501, html: isHtml(rust) });
}

// ---- static fallback ---------------------------------------------------------------------------
const staticProbes = [
  ["GET", "/", "app shell"], ["GET", "/project/" + PROJECT + "/editor/src/main.js", "deep link whose tail looks like a file"],
  ["GET", "/assets/missing-0000.js", "missing hashed chunk must not be HTML"], ["GET", "/api/no-such-route", "unknown API path"],
  ["POST", "/api/no-such-route", "unknown API path, POST"], ["GET", "/api/no-such-route", "unknown API path, signed in", true], ["POST", "/api/no-such-route", "unknown API path, POST, signed in", true], ["GET", "/api/project/" + PROJECT + "/no-such-route", "unknown project API path, signed in", true], ["GET", "/ws/nope", "unknown ws path without upgrade"], ["HEAD", "/", "HEAD shell"],
].map(([method, path, why, auth = false]) => ({ method, path, why, auth }));
const staticRows = [];
for (const s of staticProbes) staticRows.push({ ...s, rust: await call("rust", s.method, s.path, { auth: s.auth }), ts: await call("ts", s.method, s.path, { auth: s.auth }) });

// ---- WebSocket upgrades ----------------------------------------------------------------------
function ws(who, path, { token = true, wait = 400 } = {}) {
  return new Promise((resolve) => {
    const url = "ws://127.0.0.1:" + (who === "rust" ? RUST : TS) + path + (token ? (path.includes("?") ? "&" : "?") + "token=" + encodeURIComponent(tokenFor(who)) : "");
    const out = { opened: false, frames: [], closed: null };
    let sock; try { sock = new WebSocket(url); } catch (e) { return resolve({ ...out, err: String(e) }); }
    sock.binaryType = "arraybuffer";
    const guard = setTimeout(() => { try { sock.close(); } catch {} resolve({ ...out, err: "timeout" }); }, 5000);
    sock.onopen = () => { out.opened = true; setTimeout(() => { try { sock.close(1000); } catch {} }, wait); };
    sock.onmessage = (e) => out.frames.push(typeof e.data === "string" ? "text:" + e.data.slice(0, 24).replace(/[^\x20-\x7e]/g, "?") : "binary:" + e.data.byteLength);
    sock.onerror = () => { out.err = out.err ?? "error"; };
    sock.onclose = (e) => { clearTimeout(guard); out.closed = e.code; resolve(out); };
  });
}
const wsCases = [
  ["/ws/health", false, "P1"], ["/ws/global", true, "P1"], ["/ws/global", false, "P1 (no token)"], ["/ws/extensions", true, "P7"], ["/ws/extensions", false, "P7 (no token)"],
  ["/ws/project/" + PROJECT + "/terminal/9371", true, "P3"], ["/ws/project/" + PROJECT + "/terminal/9371", false, "P3 (no token)"],
  ["/ws/project/" + PROJECT + "/chat/9371?providerId=claude", true, "P5"], ["/ws/project/" + PROJECT + "/chat/9371?providerId=codex", true, "P6"], ["/ws/project/" + PROJECT + "/chat/9371", true, "P5/P6 (no providerId)"], ["/ws/project/" + PROJECT + "/chat/9371?providerId=claude", false, "P5 (no token)"],
  ["/ws/project/" + PROJECT + "/lsp", true, "P7"], ["/ws/project/" + PROJECT + "/lsp", false, "P7 (no token)"],
  ["/ws/project/" + PROJECT + "/bogus/1", true, "unknown type"], ["/ws/project/no-such-project/terminal/9371", true, "unknown project"],
];
const wsRows = [];
for (const [path, token, phase] of wsCases) wsRows.push({ path, token, phase, rust: await ws("rust", path, { token }), ts: await ws("ts", path, { token }) });
const wsDesc = (r) => (r.opened ? "101" : "refused") + (r.closed != null ? " close " + r.closed : "") + (r.frames.length ? " first=" + r.frames[0] : "") + (r.err && !r.opened ? " (" + r.err + ")" : "");
const wsSame = (a, b) => a.opened === b.opened;
// An upgrade can match while what follows does not: say so rather than call it the same.
const wsVerdict = (a, b) => !wsSame(a, b) ? "DIFF" : (a.closed !== b.closed || (a.frames[0] ?? "").slice(0, 14) !== (b.frames[0] ?? "").slice(0, 14)) ? "same upgrade, different close or first frame" : "same";

// ---- capacity ---------------------------------------------------------------------------------
const capacity = [];
async function burst(name, n, make) {
  const t0 = performance.now(); const rs = await Promise.all(Array.from({ length: n }, make));
  const ok = rs.filter((r) => r.status === 200).length; const lat = rs.map((r) => r.ms).sort((a, b) => a - b);
  const p99 = lat[Math.floor(lat.length * 0.99) - 1] ?? lat.at(-1);
  capacity.push({ name, n, ok, p99: Math.round(p99), total: Math.round(performance.now() - t0), pass: ok === n && p99 < 3000 });
}
await burst("300 concurrent GET /api/health", 300, () => call("rust", "GET", "/api/health", { auth: false }));
await burst("100 concurrent GET /api/projects", 100, () => call("rust", "GET", "/api/projects"));
const big = await call("rust", "PUT", "/api/settings/ui-prefs", { raw: JSON.stringify({ pad: "x".repeat(6 * 1024 * 1024) }) });
capacity.push({ name: "6 MiB JSON body to a JSON route answers (no crash)", n: 1, ok: big.status > 0 ? 1 : 0, p99: Math.round(big.ms), total: Math.round(big.ms), pass: big.status > 0 && big.status < 500 && big.status !== 405, note: "HTTP " + big.status });
const socks = await Promise.all(Array.from({ length: 50 }, () => ws("rust", "/ws/health", { token: false, wait: 200 })));
capacity.push({ name: "50 concurrent /ws/health upgrades", n: 50, ok: socks.filter((s) => s.opened).length, p99: 0, total: 0, pass: socks.every((s) => s.opened) });
const aliveEnd = await alive("rust");
capacity.push({ name: "listener answers /api/health after all probes", n: 1, ok: aliveEnd ? 1 : 0, p99: 0, total: 0, pass: aliveEnd });

// ---- report -------------------------------------------------------------------------------------
const e = (s) => String(s).replace(/\|/g, "\\|");
const phases = ["P1", "P2", "P3", "P4", "P5", "P6", "P7", "shared"];
const gaps = rows.filter((r) => r.flags.includes("GAP-501"));
const flagged = rows.filter((r) => r.unexpectedFlags.some((x) => x !== "GAP-501"));
const allowedRows = rows.filter((r) => r.allowed && r.unexpectedFlags.length === 0);
const fmtFlags = (r) => r.unexpectedFlags.length ? r.unexpectedFlags.join(", ") : r.allowed ? `ALLOWLISTED (${r.allowed.flag})` : "-";
const lines = [];
lines.push(`PROBED ${rows.length} of ${probes.size} method/route pairs (${inventory.length} mounted registrations in the pinned inventory; ${skippedAll.length} ALL-on-prefix middleware entries skipped; ${[...outOfScope.values()].reduce((a, b) => a + b, 0)} registrations in P8-P10 families not probed here).`);
lines.push(`SUMMARY 501=${gaps.length} flagged=${flagged.length} allowed=${allowedRows.length} negative-same=${negatives.filter((n) => n.same && !n.html).length} negative-501=${negatives.filter((n) => n.gap).length} negative-diff=${negatives.filter((n) => !n.same && !n.gap).length} negative-html=${negatives.filter((n) => n.html).length} of ${negatives.length} ws-upgrade-diffs=${wsRows.filter((w) => !wsSame(w.rust, w.ts)).length} ws-other-diffs=${wsRows.filter((w) => wsVerdict(w.rust, w.ts) !== "same" && wsSame(w.rust, w.ts)).length} of ${wsRows.length} capacity-fail=${capacity.filter((c) => !c.pass).length} dead=${dead.length}`);
lines.push("@@DOC-BEGIN@@");
lines.push("### Counts by phase\n\n| Phase | Pairs | 501 | Flagged (not 501) | Allowlisted | Rust = TS status |\n|---|---:|---:|---:|---:|---:|");
for (const ph of phases) { const rs = rows.filter((r) => r.phase === ph); lines.push(`| ${ph} | ${rs.length} | ${rs.filter((r) => r.flags.includes("GAP-501")).length} | ${rs.filter((r) => r.unexpectedFlags.some((x) => x !== "GAP-501")).length} | ${rs.filter((r) => r.allowed && r.unexpectedFlags.length === 0).length} | ${rs.filter((r) => r.rust.status === r.ts.status).length} |`); }
lines.push("\n### HTTP routes\n\nFlags: `GAP-501` not implemented; `HTML-FALSE-GREEN` an `/api` path answered with text/html; `MEDIA-TYPE-DIFF` response MIME essence drifted from an allowlisted route's expected media type; `405-FALSE-GREEN` Rust says method not allowed where TS routes it; `ROUTE-MISS-404` Rust answered an empty-bodied 404 (axum's default) where TS did not; `CLASS-DIFF` / `STATUS-DIFF` Rust and TS differ in status class / status; `5XX` Rust answered 5xx where TS did not, `5XX-BOTH` both did (no remote, no network); `ALLOWLISTED (...)` matches an exact entry in `EXPECTED_FLAGS` for TS b22b8718; `DEAD`, `CRASHED-AFTER` the listener failed. Writes send `{}`; a 400 or 404 on both servers proves the route is mounted, not that it works.\n");
lines.push("| Phase | Route | Method | Rust | TS | Rust type | Flags |\n|---|---|---|---:|---:|---|---|");
for (const ph of phases) for (const r of rows.filter((x) => x.phase === ph)) lines.push(`| ${ph} | \`${e(r.path)}\` | ${r.method} | ${r.rust.status} | ${r.ts.status} | ${e(r.rust.ct.split(";")[0] || "-")} | ${fmtFlags(r)} |`);
lines.push("\n### Allowlisted flags\n\n| Route | Method | Flag | Status | TS b22b8718 | Reason |\n|---|---|---|---:|---|---|");
for (const r of allowedRows) lines.push(`| \`${e(r.path)}\` | ${r.method} | ${r.allowed.flag} | ${r.allowed.status} | \`${e(r.allowed.ts)}\` | ${e(r.allowed.reason)} |`);
lines.push("\n### Unmounted-method probes\n\nOne method the TS server does not mount on each path. Both servers must refuse it alike, and never with HTML.\n\n| Route | Method | Rust | TS | Result |\n|---|---|---:|---:|---|");
for (const n of negatives) lines.push(`| \`${e(n.path)}\` | ${n.method} | ${n.rust.status} | ${n.ts.status} | ${n.html ? "HTML-FALSE-GREEN" : n.same ? "same" : n.gap ? "501 (family not implemented)" : "DIFF"} |`);
lines.push("\n### Static and fallback paths\n\n| Probe | Method | Path | Rust | TS | Rust type | TS type |\n|---|---|---|---:|---:|---|---|");
for (const s of staticRows) lines.push(`| ${e(s.why)} | ${s.method} | \`${e(s.path)}\` | ${s.rust.status} | ${s.ts.status} | ${e(s.rust.ct.split(";")[0] || "-")} | ${e(s.ts.ct.split(";")[0] || "-")} |`);
lines.push("\n### WebSocket upgrades\n\n| Phase | Path | Token | Rust | TS | Result |\n|---|---|---|---|---|---|");
for (const w of wsRows) lines.push(`| ${w.phase} | \`${e(w.path)}\` | ${w.token ? "yes" : "no"} | ${e(wsDesc(w.rust))} | ${e(wsDesc(w.ts))} | ${wsVerdict(w.rust, w.ts)} |`);
lines.push("\n### Capacity and crash checks\n\n| Check | Result | Detail |\n|---|---|---|");
for (const c of capacity) lines.push(`| ${e(c.name)} | ${c.pass ? "pass" : "FAIL"} | ${c.ok}/${c.n} ok${c.p99 ? ", p99 " + c.p99 + " ms" : ""}${c.note ? ", " + c.note : ""} |`);
lines.push("\nHealth was polled on both listeners after every route; " + (dead.length ? "Rust stopped answering after: " + dead.join(", ") : "neither stopped answering at any point") + ".");
lines.push("\n### Skipped ALL registrations\n\n" + (skippedAll.length ? skippedAll.map((p) => "`" + p + "`").join(", ") : "none"));
lines.push("@@DOC-END@@");
console.log(lines.join("\n"));
process.exitCode = computeExitCode({ dead, capacity, rows, negatives, wsRows, wsVerdictFn: wsVerdict });
