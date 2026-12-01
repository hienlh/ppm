// Paired PostgreSQL / MySQL driver fixtures.
//   bun harness.mjs <postgres|mysql> <suite> <oracle|paired|check>
// Runs inside the runner's sandbox (run-p9-db-driver.sh): two PPM servers (TS oracle, Rust) and one disposable database
// container that both reach through a relay. Each server gets its own database on that container (ppm_ts / ppm_rs),
// seeded identically and reset before every suite, so neither can see the other's writes.
//   oracle  record the TS transcript as the golden and list the steps where Rust differs ("pending Rust differences");
//           exits 0 unless the TS side itself did not behave as the suite expects.
//   paired  fail on any difference between the two transcripts.
//   check   compare the TS transcript with the committed golden, to prove the oracle is deterministic.
import { exportDigest } from "./export-digest.mjs";
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";

const [engine, suiteName, mode = "oracle"] = process.argv.slice(2);
assert(["postgres", "mysql", "sqlite"].includes(engine), "engine must be postgres, mysql or sqlite");
assert(["oracle", "paired", "check"].includes(mode), "mode must be oracle, paired or check");
const sqlite = engine === "sqlite"; // a file on each side: no container, no relay
const db = sqlite ? { port: 0, password: "unused-sqlite-password", image: "none" } : JSON.parse(readFileSync("/scratch/db.json", "utf8")); // { port, password, image }
// The SSH suites' scratch sshd credentials (run-p9-db-ssh.sh); absent for every other suite.
const ssh = existsSync("/scratch/ssh.json") ? JSON.parse(readFileSync("/scratch/ssh.json", "utf8")) : null; // { user, nofwdUser, password, passphrase, relayTs, relayRs }
const outDir = "/scratch/out";
mkdirSync(outDir, { recursive: true });

const sides = [
  { name: "ts", port: process.env.PPM_TS_PORT, home: process.env.PPM_HOME, file: "ppm.db", database: "ppm_ts", data: "/scratch/data-ts",
    lookup: "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'" },
  { name: "rs", port: process.env.PPM_RS_PORT, home: process.env.PPM_RS_HOME, file: "ppm-rs.db", database: "ppm_rs", data: "/scratch/data-rs",
    lookup: "SELECT token FROM auth" },
];
if (ssh) {
  // Each server reaches the sshd through a relay of its own, so the sshd's open connections can be told apart per server.
  sides[0].sshPort = ssh.relayTs; sides[0].sshCount = "/scratch/ssh-ts.count";
  sides[1].sshPort = ssh.relayRs; sides[1].sshCount = "/scratch/ssh-rs.count";
}
for (const side of sides) {
  assert(side.home.startsWith("/scratch/"));
  const store = new Database(`${side.home}/${side.file}`, { readonly: true });
  side.token = store.query(side.lookup).get().token;
  store.close();
  side.ids = {};
}
const user = engine === "postgres" ? "postgres" : "root";
/** The SQLite fixture of one side: a file of its own, outside the PPM folder (which a SQLite connection may not open). */
const fileOf = (side) => side.data + "/library.sqlite";
const dbPort = process.env.DB_RELAY_PORT;
const urlFor = (side, { password = true, credentials = true, database = side.database } = {}) => {
  const login = !credentials ? "" : password ? `${user}:${db.password}@` : `${user}@`;
  return `${engine}://${login}127.0.0.1:${dbPort}/${database}`;
};

// ---------------------------------------------------------------------------------------------- direct database access
async function adminClient() {
  if (engine === "postgres") {
    const postgres = (await import("postgres")).default;
    const sql = postgres({ host: "127.0.0.1", port: Number(dbPort), user, password: db.password, database: "postgres", max: 1, onnotice: () => {} });
    return { run: (text) => sql.unsafe(text), close: () => sql.end() };
  }
  const mysql = await import("mysql2/promise");
  const conn = await mysql.createConnection({ host: "127.0.0.1", port: Number(dbPort), user, password: db.password, multipleStatements: true });
  return { run: async (text) => (await conn.query(text))[0], close: () => conn.end() };
}

async function reseedSide(side) {
  if (sqlite) {
    const { rmSync } = await import("node:fs");
    rmSync(side.data, { recursive: true, force: true });
    mkdirSync(side.data, { recursive: true });
    const file = new Database(fileOf(side), { create: true });
    file.exec(readFileSync("/contracts/db-driver/seed-sqlite.sql", "utf8"));
    file.close();
    return;
  }
  const admin = await adminClient();
  const seed = readFileSync(`/contracts/db-driver/seed-${engine}.sql`, "utf8");
  try {
    if (engine === "postgres") {
      await admin.run(`DROP DATABASE IF EXISTS ${side.database} WITH (FORCE)`);
      await admin.run(`CREATE DATABASE ${side.database}`);
    } else {
      await admin.run(`DROP DATABASE IF EXISTS ${side.database}`);
      await admin.run(`CREATE DATABASE ${side.database} CHARACTER SET utf8mb4`);
    }
  } finally {
    await admin.close();
  }
  if (engine === "postgres") {
    const postgres = (await import("postgres")).default;
    const sql = postgres({ host: "127.0.0.1", port: Number(dbPort), user, password: db.password, database: side.database, max: 1, onnotice: () => {} });
    try { await sql.unsafe(seed); } finally { await sql.end(); }
  } else {
    const mysql = await import("mysql2/promise");
    const conn = await mysql.createConnection({ host: "127.0.0.1", port: Number(dbPort), user, password: db.password, database: side.database, multipleStatements: true });
    try { await conn.query(seed); } finally { await conn.end(); }
  }
}

/** Run SQL straight on one side's own database, bypassing PPM: the truth a transcript is checked against. */
async function directQuery(side, text) {
  if (sqlite) {
    const file = new Database(fileOf(side), { readonly: true });
    try { return JSON.parse(JSON.stringify(file.query(text).all())); } finally { file.close(); }
  }
  if (engine === "postgres") {
    const postgres = (await import("postgres")).default;
    const sql = postgres({ host: "127.0.0.1", port: Number(dbPort), user, password: db.password, database: side.database, max: 1, onnotice: () => {} });
    try { return JSON.parse(JSON.stringify(await sql.unsafe(text))); } finally { await sql.end(); }
  }
  const mysql = await import("mysql2/promise");
  const conn = await mysql.createConnection({ host: "127.0.0.1", port: Number(dbPort), user, password: db.password, database: side.database, dateStrings: true, supportBigNumbers: true, bigNumberStrings: true });
  try { return JSON.parse(JSON.stringify((await conn.query(text))[0])); } finally { await conn.end(); }
}

// -------------------------------------------------------------------------------------------------------- normalisation
const VOLATILE = new Set([
  "created_at", "updated_at", "createdAt", "updatedAt", "ranAt", "executionTimeMs", "durationMs", "installedAt", "exported_at",
  "ticket", "sort_order", "last_used_at", "lastUsedAt", "elapsedMs",
]);
function normText(text) {
  if (ssh) {
    text = text
      .replaceAll(ssh.password, "<ssh-pw>")
      .replaceAll(ssh.passphrase, "<passphrase>")
      .replace(new RegExp(`127\\.0\\.0\\.1:(${ssh.relayTs}|${ssh.relayRs})`, "g"), "<ssh-host>")
      // A fresh sshd makes a fresh host key every run.
      .replace(/SHA256:[A-Za-z0-9+/]{43}/g, "<fingerprint>");
  }
  return text
    .replaceAll(db.password, "<pw>")
    .replace(/ppm_(ts|rs)/g, "<db>")
    .replace(new RegExp(`127\\.0\\.0\\.1:${dbPort}`, "g"), "<host>")
    .replace(/\/scratch\/(reference|rust)/g, "<home>")
    .replace(/\/scratch\/data-(ts|rs)/g, "<data>")
    .replace(/<home>\/ppm(-rs)?\.db/g, "<home>/<store>")
    .replace(/SQLite \d+\.\d+\.\d+/g, "SQLite <version>")
    // The machine's own name and the Docker bridge address say nothing about the driver and must not enter a committed golden.
    .replace(/Checked from the PPM host \([^)]*\)/g, "Checked from the PPM host (<hostname>)")
    .replace(/\b172\.\d+\.\d+\.\d+\b/g, "<docker-gateway>")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (m) => (m === "11111111-2222-3333-4444-555555555555" ? m : "<uuid>"));
}
function normalize(value) {
  if (typeof value === "string") return normText(value);
  if (Array.isArray(value)) return value.map(normalize);
  if (value && typeof value === "object") {
    const out = {};
    // Keys are sorted: JSON objects are unordered, and the two servers do not write them in the same order.
    for (const key of Object.keys(value).sort()) if (!VOLATILE.has(key)) out[key] = normalize(value[key]);
    return out;
  }
  return value;
}
/** Replace the side-specific tokens a suite writes in a request: %URL%, %URLNOPW%, %DB%, %PW%, %TOKEN% and {alias} ids. */
function bind(side, value) {
  if (typeof value === "string") {
    // The relay port is a number wherever a request means one.
    if (value === "%SSHPORT%") return side.sshPort;
    return value
      .replaceAll("%SSHPORT%", String(side.sshPort))
      .replaceAll("%SSHUSER%", ssh?.user ?? "")
      .replaceAll("%SSHPW%", ssh?.password ?? "")
      .replaceAll("%PASSPHRASE%", ssh?.passphrase ?? "")
      .replaceAll("%URLSERVER%", urlFor(side).replace(new RegExp("/" + side.database + "$"), ""))
      .replaceAll("%URLNOUSER%", urlFor(side, { credentials: false }))
      .replaceAll("%URLNOPW%", urlFor(side, { password: false }))
      .replaceAll("%URL%", urlFor(side))
      .replaceAll("%DB%", side.database)
      .replaceAll("%FILE%", fileOf(side))
      .replaceAll("%STORE%", side.home + "/" + side.file)
      .replaceAll("%HOME%", process.env.HOME)
      .replaceAll("%DATA%", side.data)
      .replaceAll("%PW%", db.password)
      .replaceAll("%TOKEN%", side.token)
      .replace(/\{(\w+)\}/g, (all, alias) => (alias in side.ids ? String(side.ids[alias]) : all));
  }
  if (Array.isArray(value)) return value.map((item) => bind(side, item));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, bind(side, v)]));
  return value;
}

// ----------------------------------------------------------------------------------------------------------- requests
async function http(side, method, path, body, options = {}) {
  const target = `http://127.0.0.1:${side.port}${bind(side, path)}`;
  const init = { method, headers: { Authorization: `Bearer ${side.token}` }, signal: AbortSignal.timeout(options.timeoutMs ?? 90_000) };
  if (body !== undefined) {
    init.headers["content-type"] = "application/json";
    init.body = typeof body === "string" && options.rawBody ? body : JSON.stringify(bind(side, body));
  }
  const response = await fetch(target, init);
  const type = response.headers.get("content-type") ?? "";
  const buffer = new Uint8Array(await response.arrayBuffer());
  const result = { status: response.status, type: type.split(";")[0] };
  const disposition = response.headers.get("content-disposition");
  if (disposition) result.disposition = disposition;
  if (suiteName === "exports" && disposition && response.ok) result.sha256 = exportDigest(buffer, side.database);
  if (options.binary) {
    result.size = buffer.length;
    result.magic = Buffer.from(buffer.slice(0, 4)).toString("hex");
    return result;
  }
  const text = new TextDecoder().decode(buffer);
  if (type.includes("ndjson")) {
    result.events = text.split("\n").filter(Boolean).map((line) => normalize(JSON.parse(line)));
  } else if (type.includes("json")) {
    try {
      const parsed = JSON.parse(text);
      result.body = normalize(parsed);
      // The raw one-use ticket of an export, kept off the transcript (non-enumerable) for the suite that downloads it.
      if (parsed?.data?.ticket) Object.defineProperty(result, "ticket", { value: parsed.data.ticket, enumerable: false });
    } catch { result.text = normText(text); }
  } else {
    result.text = normText(text);
  }
  return result;
}

/**
 * What `/api/db/drivers` says that does not depend on how a server ships its driver: the TypeScript server installs a pinned
 * npm package (name, version, bytes, sha256), the Rust one links its driver in. Only the facts a user acts on are compared.
 */
function driverFacts(res) {
  const body = res?.body;
  if (body?.data === undefined) return res;
  return { ...res, body: factsOfBody(body) };
}
function factsOfBody(body) {
  const one = (d) => d && typeof d === "object" && "id" in d
    ? { id: d.id, displayName: d.displayName, engines: d.engines, usedFor: d.usedFor, state: d.state, installing: d.installing, removing: d.removing, installed: d.installed ? true : null }
    : d;
  // A PostgreSQL run installs no MySQL bundle in the TypeScript server, whereas the Rust server links that driver in:
  // whether it is installed says nothing about the PostgreSQL driver under test.
  const hide = (d) => (engine === "postgres" && d?.id === "mysql" ? { ...d, state: undefined, installed: undefined } : d);
  return { ...body, data: Array.isArray(body.data) ? body.data.map((d) => hide(one(d))) : hide(one(body.data)) };
}

// --------------------------------------------------------------------------------------------------------- transcript
const steps = [];
const failures = [];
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
function record(label, request, ts, rs) {
  // The upstream transcript is kept whole. For the driver catalogue, `same` compares the facts a user acts on and
  // `nativeMetadata` labels, apart, what differs because the Rust server links its drivers in (package name, version, size).
  const catalogue = rs !== undefined && request.path?.startsWith("/api/db/drivers");
  const diff = rs === undefined ? null : firstDifference(catalogue ? driverFacts(ts) : ts, catalogue ? driverFacts(rs) : rs);
  const native = catalogue && !firstDifference(ts, rs) ? undefined : catalogue ? { ts: ts.body?.data, rs: rs.body?.data, note: "implementation metadata, excluded from `same`" } : undefined;
  steps.push({ label, request, ts, ...(rs === undefined ? {} : { rs }), same: rs === undefined ? null : diff === null, ...(diff ? { diff } : {}), ...(native ? { nativeMetadata: native } : {}) });
}

// What crossed the last leg of an SSH tunnel (the SSH server's own connection to the database), read by the recorder that
// sits there (final-leg-relay.py; only the ssh-tls runs start one) and followed into /scratch/final.events by the runner.
const FINAL_EVENTS = "/scratch/final.events";
const finalEvents = () => (existsSync(FINAL_EVENTS) ? readFileSync(FINAL_EVENTS, "utf8").split("\n").filter((l) => l.startsWith("{")).map((l) => JSON.parse(l)) : []);
const finalLegMark = () => finalEvents().length;
/** The connections the recorder saw since `mark`, once they have all ended: channels used, markers sent in clear, password in clear. */
async function finalLeg(mark) {
  let last = -1, still = 0;
  for (let waited = 0; waited < 8000 && still < 700; waited += 100) {
    await new Promise((r) => setTimeout(r, 100));
    const n = finalEvents().length;
    still = n === last && n > mark ? still + 100 : 0;
    last = n;
  }
  const seen = finalEvents().slice(mark).filter((e) => e.channel !== "refused");
  return {
    connections: seen.length > 0,
    channels: [...new Set(seen.map((e) => e.channel))].sort(),
    plainMarkers: [...new Set(seen.flatMap((e) => e.plainMarkers))].map((m) => m.replace(/^tlsmark-(ts|rs)-/, "tlsmark-")).sort(),
    passwordInClear: seen.some((e) => e.passwordInClear),
  };
}

const ctx = {
  engine, mode, sides, user, record, fileOf, ssh,
  urlFor, finalLegMark, finalLeg,
  /** SQL on the database server as its administrator, bypassing PPM (MySQL: `FLUSH PRIVILEGES` empties the password cache, so the next login is a full one). */
  async admin(text) {
    const client = await adminClient();
    try { await client.run(text); } finally { await client.close(); }
  },
  /** One request on both servers. `expect` is the status the TS oracle must answer; anything else fails the suite. */
  async step(label, method, path, body, { expect, rs = true, binary = false, timeoutMs } = {}) {
    const options = { binary, timeoutMs };
    const [ts, other] = await Promise.all(sides.map((side) =>
      (side.name === "rs" && !rs ? Promise.resolve(undefined) : http(side, method, path, body, options).catch((e) => ({ status: 0, error: normText(String(e.message)) })))));
    record(label, { method, path, ...(body === undefined ? {} : { body }) }, ts, other);
    if (expect !== undefined && ts.status !== expect) failures.push(`${label}: TS answered ${ts.status}, expected ${expect}: ${JSON.stringify(ts.body ?? ts.text ?? ts.error).slice(0, 300)}`);
    return { ts, rs: other };
  },
  /** Run requests that must overlap (a long script and its Stop), the first being the long one. */
  async overlap(label, run) {
    const results = await Promise.all(sides.map((side) => run(side, (method, path, body) => http(side, method, path, body))));
    record(label, { overlapped: true }, results[0], results[1]);
    return results;
  },
  /** Run SQL directly on each side's own database; the rows are compared between the sides. */
  async dbCheck(label, text) {
    const [ts, rs] = await Promise.all(sides.map((side) => directQuery(side, text).then(normalize, (e) => ({ error: normText(String(e.message)) }))));
    record(label, { dbCheck: text }, ts, rs);
    return ts;
  },
  /** A suite's own claim about what the TS oracle did, checked on TS and (as a pending difference) on Rust. */
  expectTs(label, ok, detail) {
    if (!ok) failures.push(`${label}: ${detail ?? "failed"}`);
  },
  async reseed() {
    await Promise.all(sides.map(reseedSide));
  },
  /** Save a connection on both servers under `alias`, so later paths can say {alias}. */
  async connect(alias, { name = alias, type = engine, readonly = false, extra = {}, url = "%URL%", expect = 201, ...rest } = {}) {
    const { ts, rs } = await ctx.step(`connect ${alias}`, "POST", "/api/db/connections", {
      type, name, connectionConfig: sqlite ? { path: url === "%URL%" ? "%FILE%" : url, ...extra } : { connectionString: url, ...extra }, readonly: readonly ? 1 : 0, ...rest,
    }, { expect });
    for (const [side, answer] of [[sides[0], ts], [sides[1], rs]]) side.ids[alias] = answer?.body?.data?.id ?? "missing";
    return { ts, rs };
  },
  async resetServers() {
    // Every saved connection of both servers is removed so a suite starts from the same empty list.
    for (const side of sides) {
      side.ids = {};
      const list = await http(side, "GET", "/api/db/connections");
      for (const row of list.body?.data ?? []) await http(side, "DELETE", `/api/db/connections/${row.id}`);
    }
  },
  /** One request on one side only (`ts` or `rs`), not recorded: for an action the other side takes another way. */
  http: (sideName, method, path, body, options) => http(sides.find((side) => side.name === sideName), method, path, body, options),
  steps,
};

// ----------------------------------------------------------------------------------------------------------------- run
const suite = (await import(`/contracts/db-driver/suites/${suiteName}.mjs`)).default;
await ctx.reseed();
await ctx.resetServers();
let crashed = null;
try {
  await suite(ctx);
} catch (e) {
  crashed = e;
}

const pending = steps.filter((step) => step.same === false);
const transcript = { engine, suite: suiteName, image: db.image, steps: steps.map(({ label, request, ts }) => ({ label, request, response: ts })) };
const pendingReport = { engine, suite: suiteName, image: db.image, steps: steps.length, pending: pending.map(({ label, request, diff, rs }) => ({ label, request, diff, rust: JSON.stringify(rs).slice(0, 400) })) };
writeFileSync(`${outDir}/${engine}-${suiteName}.json`, `${JSON.stringify(transcript, null, 2)}\n`);
writeFileSync(`${outDir}/${engine}-${suiteName}.pending.json`, `${JSON.stringify(pendingReport, null, 2)}\n`);

const summary = (kind) => console.log(`${kind} ${engine}/${suiteName}: ${steps.length} steps, ${steps.length - pending.length} equal, ${pending.length} differ`);
let exit = 0;
if (crashed) { console.error(`SUITE CRASHED: ${crashed.stack ?? crashed}`); exit = 1; }
if (failures.length) { console.error(`TS ORACLE EXPECTATIONS FAILED:\n  ${failures.join("\n  ")}`); exit = 1; }
if (mode === "check") {
  const goldenPath = `/contracts/db-driver/oracle/${engine}-${suiteName}.json`;
  assert(existsSync(goldenPath), `no golden at ${goldenPath}`);
  const golden = JSON.parse(readFileSync(goldenPath, "utf8"));
  const now = JSON.parse(JSON.stringify(transcript));
  const drift = firstDifference(golden, now);
  if (drift) { console.error(`ORACLE DRIFT in ${engine}/${suiteName}: ${JSON.stringify(drift).slice(0, 600)}`); exit = 1; }
  else console.log(`CHECK ${engine}/${suiteName}: TS transcript equals the committed golden (${steps.length} steps)`);
} else if (mode === "paired") {
  summary("PAIRED");
  for (const step of pending) {
    const rustBody = step.diff?.path === "$.status" ? "  rust=" + JSON.stringify(step.rs?.body).slice(0, 300) : "";
    console.error("  DIFF " + step.label + ": " + JSON.stringify(step.diff).slice(0, 400) + rustBody);
  }
  if (pending.length) exit = 1;
} else {
  summary("ORACLE");
  for (const step of pending.slice(0, 200)) console.log(`  pending: ${step.label} @ ${step.diff.path}`);
}
process.exit(exit);
