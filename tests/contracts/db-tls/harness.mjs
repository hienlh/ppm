// Paired PostgreSQL / MySQL TLS fixtures.
//   bun harness.mjs <postgres|mysql> <oracle|paired|check>
// Runs inside run-p9-db-tls.sh's sandbox: the TypeScript server (oracle) and the Rust server, one disposable database container
// that serves TLS (its certificate is swapped through tls-control.py) and one that never offers it. For every server certificate
// (good, dnsonly, wronghost, expired, selfsigned, selfsigned-leaf, none), every client trust (no CA, the signing CA, another CA, the
// certificate itself) and every TLS mode the pinned server knows plus the absent / default one, each server is asked to
//   1. POST /api/db/test        -> what it answers, and
//   2. if that connected: save the connection and run `SELECT 'tlsmark-<side>-<n>'` -> what it answers,
// and the relay (tls-relay.py) reports what actually crossed the wire for each: a TLS handshake or not, and whether the marker
// was readable in clear text. The two servers' answers and wire reports must be equal.
//   oracle  record the TS transcript (oracle/<engine>-tls.json) and list where Rust differs (oracle/<engine>-tls.pending.json);
//           exits non-zero only if the TS side does not behave as the model below says (that would be a bad fixture).
//   paired  fail on any difference between the servers.
//   check   compare the TS transcript with the committed golden.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import net from "node:net";

const [engine, mode = "oracle"] = process.argv.slice(2);
assert(["postgres", "mysql"].includes(engine), "engine must be postgres or mysql");
assert(["oracle", "paired", "check"].includes(mode), "mode must be oracle, paired or check");
const pg = engine === "postgres";
const db = JSON.parse(readFileSync("/scratch/tls.json", "utf8")); // { password, image }
const outDir = "/scratch/out";
mkdirSync(outDir, { recursive: true });
const EVENTS = "/scratch/capture/events.jsonl";
const TLS_PORT = Number(process.env.DB_RELAY_TLS_PORT), PLAIN_PORT = Number(process.env.DB_RELAY_PLAIN_PORT);
const PUB = "/scratch/tls-public";
const user = pg ? "postgres" : "root";

const sides = [
  { name: "ts", port: process.env.PPM_TS_PORT, home: process.env.PPM_HOME, file: "ppm.db", database: "ppm_ts",
    lookup: "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'" },
  { name: "rs", port: process.env.PPM_RS_PORT, home: process.env.PPM_RS_HOME, file: "ppm-rs.db", database: "ppm_rs",
    lookup: "SELECT token FROM auth" },
];
for (const side of sides) {
  assert(side.home.startsWith("/scratch/"));
  const store = new Database(`${side.home}/${side.file}`, { readonly: true });
  side.token = store.query(side.lookup).get().token;
  store.close();
}

// --------------------------------------------------------------------------------------------------- normalisation
const VOLATILE = new Set(["created_at", "updated_at", "createdAt", "updatedAt", "elapsedMs", "durationMs", "executionTimeMs", "sort_order", "ticket"]);
function normText(text) {
  return text
    .replaceAll(db.password, "<pw>")
    .replace(/ppm_(ts|rs)/g, "<db>")
    .replace(new RegExp(`127\\.0\\.0\\.1:(${TLS_PORT}|${PLAIN_PORT})`, "g"), "<host>")
    .replace(/localhost:(\d+)/g, "localhost:<port>")
    .replace(/\/scratch\/(reference|rust)/g, "<home>")
    .replace(/\/scratch\/tls-public/g, "<certs>")
    .replace(/Checked from the PPM host \([^)]*\)/g, "Checked from the PPM host (<hostname>)")
    .replace(/\b172\.\d+\.\d+\.\d+\b/g, "<docker-gateway>")
    .replace(/tlsmark-(ts|rs)-/g, "tlsmark-")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<uuid>");
}
function normalize(value) {
  if (typeof value === "string") return normText(value);
  if (Array.isArray(value)) return value.map(normalize);
  if (value && typeof value === "object") {
    const out = {};
    for (const key of Object.keys(value).sort()) if (!VOLATILE.has(key)) out[key] = normalize(value[key]);
    return out;
  }
  return value;
}

async function http(side, method, path, body) {
  const init = { method, headers: { Authorization: `Bearer ${side.token}` }, signal: AbortSignal.timeout(60_000) };
  if (body !== undefined) { init.headers["content-type"] = "application/json"; init.body = JSON.stringify(body); }
  try {
    const response = await fetch(`http://127.0.0.1:${side.port}${path}`, init);
    const text = await response.text();
    let json;
    try { json = JSON.parse(text); } catch { /* not JSON */ }
    return { status: response.status, ...(json !== undefined ? { body: normalize(json) } : { text: normText(text) }), raw: json };
  } catch (e) {
    return { status: 0, error: normText(String(e.message)) };
  }
}
const visible = ({ raw, ...rest }) => rest;

// ------------------------------------------------------------------------------------------------------- the wire
const events = () => (existsSync(EVENTS) ? readFileSync(EVENTS, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
/** The connections that opened and closed after `from`, once every one of them has closed. */
async function wireSince(from) {
  const deadline = Date.now() + 8000;
  let list;
  for (;;) {
    list = events().slice(from);
    const open = new Set(list.filter((e) => e.ev === "open").map((e) => e.id));
    for (const e of list) if (e.ev === "close") open.delete(e.id);
    if (open.size === 0 || Date.now() > deadline) break;
    await Bun.sleep(40);
  }
  return list.filter((e) => e.ev === "close").map(({ ev, id, tag, ...rest }) => {
    const wire = { tag, ...rest, plainMarkers: (rest.plainMarkers ?? []).map(normText) };
    // A server that answers N to the SSL request ends the TLS attempt; what a client writes after that is not compared
    // (postgres.js under Bun still writes a ClientHello into the refused connection).
    if (wire.serverAnswer === "N") { delete wire.hello; wire.channel = "plain"; }
    return wire;
  }).sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));
}

async function control(scenario) {
  await new Promise((resolve, reject) => {
    const socket = net.createConnection("/scratch/sock/ctl.sock");
    let data = "";
    socket.on("data", (d) => (data += d));
    socket.on("error", reject);
    socket.on("close", () => (data.trim() === "ok" ? resolve() : reject(new Error(`control: ${data.trim()}`))));
    socket.write(`cert ${scenario}\n`);
  });
}

// ------------------------------------------------------------------------------------------------------ the model
// What the TS oracle must do, from the pinned source's own semantics (postgres.js / mysql2 over Bun with PPM's identity check).
// `null` = not asserted (recorded only): the cases where the answer depends on a library detail the model does not claim to know.
const TRUST = { none: null, ca: `${PUB}/ca.pem`, ca2: `${PUB}/ca2.pem`, selfsigned: `${PUB}/selfsigned.crt`, selfsignedLeaf: `${PUB}/selfsigned-leaf.crt`, selfsignedWronghost: `${PUB}/selfsigned-wronghost.crt`, selfsignedExpired: `${PUB}/selfsigned-expired.crt`, selfsignedClientauth: `${PUB}/selfsigned-clientauth.crt`, garbage: `${PUB}/not-pem.pem`, missing: `${PUB}/absent.pem` };
function chainOk(scenario, trust) {
  if (["good", "dnsonly", "wronghost"].includes(scenario)) return trust === "ca";
  if (scenario === "clientauth") return trust === "ca" ? null : false; // purpose: recorded, not asserted
  if (scenario === "expired") return null; // the chain is fine, the date is not: every verifying mode refuses
  if (scenario === "selfsigned") return trust === "selfsigned";
  if (scenario === "selfsigned-leaf") return trust === "selfsignedLeaf" ? null : false;
  if (scenario === "selfsigned-wronghost") return trust === "selfsignedWronghost";
  if (scenario === "selfsigned-expired") return null;
  if (scenario === "selfsigned-clientauth") return trust === "selfsignedClientauth" ? null : false;
  return false;
}
function hostOk(scenario, host) {
  if (scenario === "good" || scenario === "clientauth" || scenario === "selfsigned" || scenario === "selfsigned-leaf" || scenario === "selfsigned-clientauth" || scenario === "expired" || scenario === "selfsigned-expired") return true;
  if (scenario === "dnsonly") return host === "localhost";
  return false;
}
/** 'tls' | 'plain' | 'fail' | null for one cell. `level`: 0 none, 1 prefer, 2 require, 3 verify-ca, 4 verify-full. */
function expected({ scenario, trust, host, level }) {
  const offered = scenario !== "off";
  // PostgreSQL's `prefer` takes TLS when it is offered; MySQL's PREFERRED is plain text in mysql2 (no "TLS if offered").
  if (level === 0 || (level === 1 && !pg)) return "plain";
  if (level === 1) return offered ? "tls" : "plain";
  if (!offered) return "fail";
  if (level === 2) return "tls";
  if (scenario === "expired" || scenario === "selfsigned-expired") return "fail";
  const chain = chainOk(scenario, trust);
  if (chain === null) return null;
  if (!chain) return "fail";
  if (level === 3) return "tls";
  return hostOk(scenario, host) ? "tls" : "fail";
}

// ---------------------------------------------------------------------------------------------------- the matrix
const steps = [];
const failures = [];
let counter = 0;
const levels = pg
  ? [["(absent)", null, 0], ["disable", "disable", 0], ["prefer", "prefer", 1], ["require", "require", 2], ["verify-ca", "verify-ca", 3], ["verify-full", "verify-full", 4]]
  : [["(absent)", null, 0], ["DISABLED", "DISABLED", 0], ["PREFERRED", "PREFERRED", 1], ["REQUIRED", "REQUIRED", 2], ["VERIFY_CA", "VERIFY_CA", 3], ["VERIFY_IDENTITY", "VERIFY_IDENTITY", 4]];
const PARAM = pg ? "sslmode" : "ssl-mode";

function urlFor(side, { scenario, host, param, value }) {
  const port = scenario === "off" ? PLAIN_PORT : TLS_PORT;
  const q = value === null || value === undefined ? "" : `?${param}=${encodeURIComponent(value)}`;
  return `${engine}://${user}:${db.password}@${host}:${port}/${side.database}${q}`;
}

/** One cell on one server: the test, then (when it connected) a marker query, each with what the wire saw. */
async function cellOn(side, cell, n) {
  const connectionConfig = { connectionString: urlFor(side, cell), ...(cell.trust && TRUST[cell.trust] ? { ssl: { ca: TRUST[cell.trust] } } : {}) };
  if (cell.clientKey) {
    Object.assign(connectionConfig.ssl, { cert: PUB + "/clientauth.crt", key: PUB + "/client.enc", keyPassword: cell.clientKey });
  }
  const out = {};
  let mark = events().length;
  const test = await http(side, "POST", "/api/db/test", { type: engine, connectionConfig });
  out.test = visible(test);
  out.testWire = await wireSince(mark);
  if (test.raw?.data?.ok) {
    const saved = await http(side, "POST", "/api/db/connections", { type: engine, name: `tls-${n}`, connectionConfig, readonly: 1 });
    const id = saved.raw?.data?.id;
    out.saved = saved.status;
    if (id !== undefined) {
      mark = events().length;
      const query = await http(side, "POST", `/api/db/connections/${id}/query`, { sql: `SELECT 'tlsmark-${side.name}-${n}' AS m` });
      out.query = visible(query);
      await http(side, "POST", `/api/db/connections/${id}/disconnect`, {});
      out.queryWire = await wireSince(mark);
      await http(side, "DELETE", `/api/db/connections/${id}`);
    }
  }
  return out;
}

function allDifferences(a, b, path = "$", out = []) {
  if (JSON.stringify(a) === JSON.stringify(b)) return out;
  if (a && b && typeof a === "object" && typeof b === "object" && Array.isArray(a) === Array.isArray(b)) {
    for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) allDifferences(a[key], b[key], path + (Array.isArray(a) ? "[" + key + "]" : "." + key), out);
    return out;
  }
  out.push({ path, ts: a, rs: b });
  return out;
}

function firstDifference(a, b, path = "$") {
  if (JSON.stringify(a) === JSON.stringify(b)) return null;
  if (a && b && typeof a === "object" && typeof b === "object" && Array.isArray(a) === Array.isArray(b)) {
    for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) {
      const inner = firstDifference(a[key], b[key], `${path}${Array.isArray(a) ? `[${key}]` : `.${key}`}`);
      if (inner) return inner;
    }
  }
  return { path, ts: a, rs: b };
}

/** What TS did, as one word: tls, plain or fail; from the test answer and the wire. */
function outcome(r) {
  if (!r.test.body?.data?.ok) return "fail";
  const channels = new Set((r.queryWire ?? r.testWire).map((c) => c.channel).filter((c) => c !== "refused"));
  if (channels.has("tls") && !channels.has("plain")) return "tls";
  if (channels.has("plain") && !channels.has("tls")) return "plain";
  return "mixed";
}

async function cell(label, spec, assert_ = true) {
  const n = ++counter;
  const [ts, rs] = [await cellOn(sides[0], spec, n), await cellOn(sides[1], spec, n)];
  if (spec.clientKey) assert.equal(outcome(ts), spec.clientKey === "fixture-key" ? "tls" : "fail", label);
  const all = allDifferences(ts, rs);
  const diff = all[0] ?? null;
  steps.push({ label, request: { scenario: spec.scenario, host: spec.host, trust: spec.trust ?? "none", [PARAM]: spec.value ?? "(absent)" }, ts, rs, same: diff === null, ...(diff ? { diff, all } : {}) });
  if (assert_ && spec.level !== undefined) {
    const want = expected(spec);
    const got = outcome(ts);
    if (want !== null && want !== got) failures.push(`${label}: the TS oracle ${got === "fail" ? "failed" : "used " + got}, the model says ${want}`);
    // Whatever the model says, an encrypted connection must never show its statement in clear text, and a plain one must.
    for (const wire of [ts.queryWire ?? []].flat()) {
      if (got === "tls" && wire.plainMarkers.length) failures.push(`${label}: TS marker readable on a TLS connection`);
      if (got === "plain" && wire.channel === "plain" && !wire.plainMarkers.length && ts.query) failures.push(`${label}: TS plain connection carried no readable marker`);
    }
  }
}

async function matrix() {
  const trustsFor = {
    off: ["none"],
    good: ["none", "ca", "ca2"],
    clientauth: ["ca"],
    dnsonly: ["ca"],
    wronghost: ["ca"],
    expired: ["ca"],
    selfsigned: ["none", "selfsigned"],
    "selfsigned-leaf": ["selfsignedLeaf"],
    // A certificate the SSL tab's CA file lists is trusted as it is, and nothing else about it is waived.
    "selfsigned-wronghost": ["selfsignedWronghost", "ca"],
    "selfsigned-expired": ["selfsignedExpired"],
    "selfsigned-clientauth": ["selfsignedClientauth"],
  };
  const hostsFor = { good: ["127.0.0.1", "localhost"], dnsonly: ["127.0.0.1", "localhost"] };
  for (const scenario of ["off", "good", "clientauth", "dnsonly", "wronghost", "expired", "selfsigned", "selfsigned-leaf", "selfsigned-wronghost", "selfsigned-expired", "selfsigned-clientauth"]) {
    if (scenario !== "off") await control(scenario);
    for (const host of hostsFor[scenario] ?? ["127.0.0.1"]) {
      for (const trust of trustsFor[scenario]) {
        // The two mode sweeps that do not depend on trust are run with the signing CA only, to keep the matrix readable.
        for (const [name, value, level] of levels) {
          // A host name only matters to the verifying modes.
          if (host === "localhost" && level < 3) continue;
          await cell(`${scenario} | ${host} | ca=${trust} | ${PARAM}=${name}`, { scenario, host, trust, param: PARAM, value, level });
        }
      }
    }
  }
}

/** Spellings, aliases and the TLS parameter's other names, on a server whose certificate the CA signed. */
async function spellings() {
  await control("good");
  const names = pg
    ? [["sslmode", ["false", "0", "allow", "no-verify", "true", "1", "REQUIRE", "Verify-CA", "VERIFY-FULL", "bogus", ""]], ["ssl", ["true", "require", "verify-full", "0", "bogus"]]]
    : [["ssl-mode", ["disable", "disabled", "false", "0", "prefer", "preferred", "require", "no-verify", "true", "1", "verify-ca", "verify_ca", "verify-full", "verify-identity", "verify_identity", "bogus", ""]],
       ["sslmode", ["required", "VERIFY_IDENTITY", "bogus"]], ["sslMode", ["REQUIRED", "VERIFY_CA"]], ["ssl", ["true", "verify-full", "0", "bogus"]]];
  for (const [param, values] of names) {
    for (const value of values) {
      await cell(`spelling | ${param}=${value}`, { scenario: "good", host: "127.0.0.1", trust: "ca", param, value }, false);
    }
  }
}

/** The SSL tab's files: a CA file that is missing or is not a certificate, with every mode that reads it. */
async function badFiles() {
  await control("good");
  for (const trust of ["missing", "garbage"]) {
    for (const [name, value] of levels.filter(([, , l]) => l >= 1)) {
      await cell(`ca file ${trust} | ${PARAM}=${name}`, { scenario: "good", host: "127.0.0.1", trust, param: PARAM, value }, false);
    }
  }
  for (const [label, clientKey] of [["correct", "fixture-key"], ["incorrect", "wrong-fixture-key"]]) {
    await cell("encrypted client key | " + label, { scenario: "good", host: "127.0.0.1", trust: "ca", param: PARAM, value: pg ? "verify-full" : "VERIFY_IDENTITY", clientKey }, false);
  }
  // Files without the mode that reads them: the URL asks for no TLS, so the tab's files are not even opened.
  await cell(`ca file missing | ${PARAM}=(absent)`, { scenario: "good", host: "127.0.0.1", trust: "missing", param: PARAM, value: null }, false);
}

let crashed = null;
try {
  await matrix();
  await spellings();
  await badFiles();
} catch (e) {
  crashed = e;
}

const pending = steps.filter((s) => !s.same);
const transcript = { engine, suite: "tls", image: db.image, steps: steps.map(({ label, request, ts }) => ({ label, request, response: ts })) };
const pendingReport = { engine, suite: "tls", image: db.image, steps: steps.length, pending: pending.map(({ label, request, diff, all, rs }) => ({ label, request, diff, paths: all.map((d) => d.path), rust: JSON.stringify(rs).slice(0, 600) })) };
writeFileSync(`${outDir}/${engine}-tls.json`, `${JSON.stringify(transcript, null, 2)}\n`);
writeFileSync(`${outDir}/${engine}-tls.pending.json`, `${JSON.stringify(pendingReport, null, 2)}\n`);

let exit = 0;
if (crashed) { console.error(`SUITE CRASHED: ${crashed.stack ?? crashed}`); exit = 1; }
if (failures.length) { console.error(`TS ORACLE EXPECTATIONS FAILED:\n  ${failures.join("\n  ")}`); exit = 1; }
const summary = (kind) => console.log(`${kind} ${engine}/tls: ${steps.length} cells, ${steps.length - pending.length} equal, ${pending.length} differ`);
if (mode === "check") {
  const goldenPath = `/contracts/db-tls/oracle/${engine}-tls.json`;
  assert(existsSync(goldenPath), `no golden at ${goldenPath}`);
  const drift = firstDifference(JSON.parse(readFileSync(goldenPath, "utf8")), JSON.parse(JSON.stringify(transcript)));
  if (drift) { console.error(`ORACLE DRIFT: ${JSON.stringify(drift).slice(0, 600)}`); exit = 1; }
  else console.log(`CHECK ${engine}/tls: TS transcript equals the committed golden (${steps.length} cells)`);
} else if (mode === "paired") {
  summary("PAIRED");
  for (const s of pending) console.error(`  DIFF ${s.label}: ${JSON.stringify(s.diff).slice(0, 500)}`);
  if (pending.length) exit = 1;
} else {
  summary("ORACLE");
  for (const s of pending.slice(0, 400)) console.log(`  pending: ${s.label} @ ${s.diff.path}`);
}
process.exit(exit);
