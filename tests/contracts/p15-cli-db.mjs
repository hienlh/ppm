// Paired TS (76b70b9d1) == Rust contract for p15-cli Slice (c) `db *`:
//   list, add, edit, remove, test, duplicate, import, tables, schema, data, query, run, driver *.
// Every case runs the same argv on both sides against twin SQLite fixtures and compares exit code,
// stdout and stderr byte for byte (ANSI included) after the side's own paths, the banner version and
// timings are normalised. The audit rows the data commands write (`source: cli`) are compared at
// the end. There is no network in the sandbox, so PostgreSQL / MySQL are covered through what the
// CLI says before and when a connection cannot be opened.
import { Database } from "bun:sqlite";
import { mkdirSync, writeFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { dropRustOnlyHelp } from "./rust-only-help.mjs";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8521),
  rs: Number(process.env.PPM_RS_PORT || 8519),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const DB_FILES = { ts: "ppm.db", rs: "ppm-rs.db" };
const SIDES = ["ts", "rs"];

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : typeof detail === "string" ? detail : JSON.stringify(detail, null, 1));
  }
}

const fx = (side) => `/scratch/fx/${side}`;

function norm(side, text) {
  // `ppm db history` is Rust-only (docs/deviations.md): its help line is checked one-sided below.
  return (side === "rs" ? dropRustOnlyHelp(text, "db") : String(text ?? ""))
    .replaceAll(fx(side), "<FX>")
    .replace(/PPM v\d+\.\d+\.\d+\S*/g, "PPM v<V>")
    .replaceAll("/scratch/reference", "<HOME>")
    .replaceAll("/scratch/rust", "<HOME>")
    .replace(/ppm(-rs)?\.db/g, "<DB>")
    .replace(/^\[(db|config)\] .*\n/gm, "")
    .replace(/\((\d+)ms\)/g, "(<N>ms)")
    .replace(/"executionTimeMs": \d+/g, '"executionTimeMs": 0');
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extra,
  };
}

async function runCli(side, args, { env = {}, cwd = "/oracle" } = {}) {
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, { cwd, env: baseEnv(env), stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

/** The same argv on both sides; `{FX}` in an argument is that side's fixture folder. */
async function pair(label, args, { env, expect, loose } = {}) {
  const out = {};
  for (const side of SIDES) {
    const argv = args.map((a) => a.replaceAll("{FX}", fx(side)).replaceAll("{DB}", join(HOMES[side], DB_FILES[side])));
    const r = await runCli(side, argv, { env });
    out[side] = { exitCode: r.exitCode, stdout: norm(side, r.stdout), stderr: norm(side, r.stderr) };
  }
  // `loose`: the Rust build carries its own MySQL driver, so what a driver is and says differs by design;
  // exit codes are compared and `loose(rs)` says what the Rust side must show instead.
  const same = loose
    ? out.ts.exitCode === out.rs.exitCode && loose(out.rs)
    : out.ts.exitCode === out.rs.exitCode && out.ts.stdout === out.rs.stdout && out.ts.stderr === out.rs.stderr;
  let expected = true;
  if (expect) expected = expect(out.ts);
  check(`${label}${expected ? "" : " [oracle did not do what the case expects]"}`, same && expected, same ? out.ts : out);
  return out;
}

// ---- fixtures ---------------------------------------------------------------------------------------------------

const longBio = "B".repeat(75);
for (const side of SIDES) {
  mkdirSync(fx(side), { recursive: true });
  const db = new Database(join(fx(side), "app.db"));
  db.exec(`
    CREATE TABLE users(id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT DEFAULT 'none@example.com',
      manager_id INTEGER REFERENCES users(id), score REAL, avatar BLOB, bio TEXT, big INTEGER);
    INSERT INTO users(name, email, manager_id, score, avatar, bio, big) VALUES
      ('Ann', 'ann@example.com', NULL, 3.0, x'0102ff', NULL, 9007199254740993),
      ('Bob', NULL, 1, 2.5, NULL, '${longBio}', 12),
      ('Çelik 😀', 'c@example.com', 1, NULL, x'00', 'line1
line2', -5);
    CREATE TABLE orders(id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER NOT NULL REFERENCES users(id), total REAL);
    INSERT INTO orders(user_id, total) VALUES (1, 10.5), (1, 20), (2, 7.25);
    CREATE TABLE pairs(a INTEGER, b TEXT, PRIMARY KEY(a, b));
    CREATE TABLE wr(k TEXT PRIMARY KEY, v) WITHOUT ROWID;
    CREATE TABLE big(n INTEGER);
    CREATE VIEW v1 AS SELECT id, name FROM users;
  `);
  const insert = db.prepare("INSERT INTO big(n) VALUES (?)");
  for (let i = 0; i < 120; i++) insert.run(i);
  db.close();
  const odd = new Database(join(fx(side), "odd.db"));
  odd.exec(`CREATE TABLE "we ird""name"(x, "y z"); INSERT INTO "we ird""name" VALUES (1, 2);`);
  odd.close();
  new Database(join(fx(side), "empty.db")).close();
  writeFileSync(join(fx(side), "ok.sql"), "CREATE TABLE made(a); INSERT INTO made VALUES (1); INSERT INTO made VALUES (2);\n");
  writeFileSync(join(fx(side), "reads.sql"), "SELECT 1;\nSELECT 2;\n");
  writeFileSync(join(fx(side), "bad.sql"), "INSERT INTO nope VALUES (1);\n");
  writeFileSync(join(fx(side), "blank.sql"), "  \n\t\n");
  writeFileSync(join(fx(side), "attach.sql"), "ATTACH DATABASE '/tmp/x.db' AS x;\n");
  const entry = (name, extra = {}) => ({
    type: "sqlite", name, group_name: null, color: null, readonly: 1, ai_access: 1,
    connection_config: JSON.stringify({ type: "sqlite", path: join(fx(side), "odd.db") }), ...extra,
  });
  const exported = {
    version: 1,
    exported_at: "2026-01-01T00:00:00.000Z",
    connections: [
      entry("imp", { group_name: "Imported", color: "#00ff00", readonly: 0, ai_access: 0 }),
      entry("ro"),
      entry("worse", { type: "oracle" }),
      entry("broken", { connection_config: "{" }),
      { type: "sqlite", name: "incomplete" },
      entry("guarded", { connection_config: JSON.stringify({ type: "sqlite", path: join(HOMES[side], DB_FILES[side]) }) }),
    ],
  };
  writeFileSync(join(fx(side), "import-ok.json"), JSON.stringify(exported));
  writeFileSync(join(fx(side), "import-data.json"), JSON.stringify({ ok: true, data: { connections: [entry("viaData")] } }));
  mkdirSync(join(fx(side), "a-folder-with-a-rather-long-name-to-push-the-path-past-seventy"), { recursive: true });
  new Database(join(fx(side), "a-folder-with-a-rather-long-name-to-push-the-path-past-seventy", "x.db")).close();
  writeFileSync(join(fx(side), "notjson.json"), "not json");
  writeFileSync(join(fx(side), "nolist.json"), '{"hello": 1}');
}

function makeWritable(names) {
  for (const side of SIDES) {
    const db = new Database(join(HOMES[side], DB_FILES[side]));
    const table = side === "ts" ? "connections" : "saved_sqlite";
    for (const name of names) db.query(`UPDATE ${table} SET readonly = 0 WHERE name = ?`).run(name);
    db.close();
  }
}

const ok = (r) => r.exitCode === 0;
const fails = (text) => (r) => r.exitCode === 1 && r.stderr.includes(text);

// ---- 1. empty list, add, list ---------------------------------------------------------------------------------------

await pair("list: nothing saved", ["db", "list"], { expect: (r) => ok(r) && r.stdout.includes("No connections saved.") });
await pair("list --json: nothing saved", ["db", "list", "--json"], { expect: (r) => ok(r) && r.stdout.trim() === "[]" });
await pair("tables: unknown connection", ["db", "tables", "ghost"], { expect: fails("Connection not found:") });
await pair("query: unknown connection", ["db", "query", "ghost", "select 1"], { expect: fails("Connection not found:") });

await pair("add: bad type", ["db", "add", "-n", "x", "-t", "oracle"], { expect: fails("--type must be one of") });
await pair("add: sqlite without --file", ["db", "add", "-n", "x", "-t", "sqlite"], { expect: fails("SQLite requires --file") });
await pair("add: postgres without --connection-string", ["db", "add", "-n", "x", "-t", "postgres"], { expect: fails("requires --connection-string") });
await pair("add: bad --password-mode", ["db", "add", "-n", "x", "-t", "sqlite", "-f", "{FX}/app.db", "--password-mode", "nope"], { expect: fails("--password-mode must be") });
await pair("add: password mode on a SQLite file", ["db", "add", "-n", "x", "-t", "sqlite", "-f", "{FX}/app.db", "--password-mode", "ask"], { expect: fails("has no password") });
await pair("add: bad --ai", ["db", "add", "-n", "x", "-t", "sqlite", "-f", "{FX}/app.db", "--ai", "maybe"], { expect: fails("--ai must be on or off") });
await pair("add: missing --name", ["db", "add", "-t", "sqlite", "-f", "{FX}/app.db"], { expect: (r) => r.exitCode === 1 });
await pair("add: sqlite ro", ["db", "add", "-n", "ro", "-t", "sqlite", "-f", "{FX}/app.db"], { expect: (r) => ok(r) && r.stdout.includes("Added connection:") });
await pair("add: duplicate name", ["db", "add", "-n", "ro", "-t", "sqlite", "-f", "{FX}/app.db"], { expect: (r) => r.exitCode === 1 });
await pair("add: sqlite rw (group, colour, ai off)", ["db", "add", "-n", "rw", "-t", "sqlite", "-f", "{FX}/app.db", "-g", "Work", "--color", "#3b82f6", "--ai", "off"], { expect: ok });
await pair("add: database with an odd table name", ["db", "add", "-n", "odd", "-t", "sqlite", "-f", "{FX}/odd.db"], { expect: ok });
await pair("add: empty database", ["db", "add", "-n", "empty", "-t", "sqlite", "-f", "{FX}/empty.db"], { expect: ok });
await pair("add: postgres with a password in the URL", ["db", "add", "-n", "pg", "-t", "postgres", "-c", "postgres://alice:s3cret@127.0.0.1:1/appdb"], { expect: ok });
await pair("add: mysql asking for its password (no driver note: the driver is built in)", ["db", "add", "-n", "my", "-t", "mysql", "-c", "mysql://bob@127.0.0.1:1/shop", "--password-mode", "ask"], {
  expect: (r) => ok(r) && r.stdout.includes("driver is not installed yet"),
  loose: (r) => r.stdout.includes("Added connection:") && !r.stdout.includes("not installed"),
});
makeWritable(["rw"]);

await pair("list: table", ["db", "list"], { expect: (r) => ok(r) && r.stdout.includes("RW") && r.stdout.includes("RO") });
await pair("list --json", ["db", "list", "--json"], { expect: (r) => ok(r) && JSON.parse(r.stdout).length === 6 });

// ---- 2. tables / schema / data ----------------------------------------------------------------------------------------

for (const name of ["ro", "rw"]) {
  await pair(`tables ${name}`, ["db", "tables", name], { expect: (r) => ok(r) && r.stdout.includes("users") });
}
await pair("tables --json", ["db", "tables", "ro", "--json"], { expect: ok });
await pair("tables: empty database", ["db", "tables", "empty"], { expect: (r) => ok(r) && r.stdout.includes("No tables found.") });
await pair("tables --json: empty database", ["db", "tables", "empty", "--json"], { expect: (r) => ok(r) && r.stdout.trim() === "[]" });
await pair("tables by numeric id", ["db", "tables", "1"], { expect: ok });
await pair("tables by an id that names no connection, then by name", ["db", "tables", "99"], { expect: fails("Connection not found:") });

await pair("schema users", ["db", "schema", "ro", "users"], { expect: (r) => ok(r) && r.stdout.includes("PK") });
await pair("schema users --json", ["db", "schema", "ro", "users", "--json"], { expect: ok });
await pair("schema orders --json (autoincrement, fk)", ["db", "schema", "ro", "orders", "--json"], { expect: ok });
await pair("schema pairs (composite key)", ["db", "schema", "ro", "pairs"], { expect: ok });
await pair("schema without rowid", ["db", "schema", "ro", "wr", "--json"], { expect: ok });
await pair("schema of a missing table", ["db", "schema", "ro", "nope"], { expect: ok });
await pair("schema: odd table name is not escaped by the reference", ["db", "schema", "odd", 'we ird"name'], { expect: fails("syntax error") });
await pair("tables: odd table name is not escaped by the reference", ["db", "tables", "odd"], { expect: fails("unrecognized token") });
await pair("schema of a view", ["db", "schema", "ro", "v1"], { expect: ok });

await pair("data users", ["db", "data", "ro", "users"], { expect: (r) => ok(r) && r.stdout.includes("total rows") });
await pair("data users --json", ["db", "data", "ro", "users", "--json"], { expect: ok });
await pair("data big page 2 limit 25", ["db", "data", "ro", "big", "-p", "2", "-l", "25"], { expect: ok });
await pair("data big: default limit shows all 50 of 120", ["db", "data", "ro", "big"], { expect: ok });
await pair("data big: limit 100 cut by the display at 100", ["db", "data", "ro", "big", "-l", "100"], { expect: ok });
await pair("data big --order n --desc", ["db", "data", "ro", "big", "--order", "n", "--desc", "-l", "5"], { expect: ok });
await pair("data big --order of a missing column (SQLite reads it as text)", ["db", "data", "ro", "big", "--order", "nope", "-l", "3"], { expect: ok });
await pair("data of a missing table", ["db", "data", "ro", "nope"], { expect: (r) => r.exitCode === 1 });
await pair("data: page past the end", ["db", "data", "ro", "big", "-p", "50"], { expect: ok });
await pair("data: page 0", ["db", "data", "ro", "big", "-p", "0", "-l", "3"], { expect: ok });
await pair("data: negative limit", ["db", "data", "ro", "big", "-l", "-1"], { expect: ok });
await pair("data: limit that is not a number", ["db", "data", "ro", "big", "-l", "abc"], { expect: (r) => r.exitCode === 1 });
await pair("data: empty table", ["db", "data", "ro", "pairs"], { expect: (r) => ok(r) && r.stdout.includes("(no rows)") });
await pair("data: odd table name", ["db", "data", "odd", 'we ird"name'], { expect: ok });
// page and limit are JavaScript doubles: parseInt rounds, the offset is computed on doubles, and a result that is
// not a 64-bit whole number reaches SQLite as a REAL, which OFFSET refuses.
await pair("data: offset beyond 64 bits (a REAL reaches OFFSET)", ["db", "data", "ro", "big", "-p", "4611686018427387905", "-l", "4"], { expect: (r) => r.exitCode === 1 });
await pair("data: page 1e20 with limit 0, exact stdout (21 digits, no exponent)", ["db", "data", "ro", "big", "-p", "100000000000000000000", "-l", "0", "--json"], { expect: (r) => ok(r) && r.stdout.includes('"page": 100000000000000000000,') });
await pair("data: page 1e21 with limit 0, exact stdout (JS exponent form)", ["db", "data", "ro", "big", "-p", "1000000000000000000000", "-l", "0", "--json"], { expect: (r) => ok(r) && r.stdout.includes('"page": 1e+21,') });
await pair("data: page 2^53+1 echoes the double", ["db", "data", "ro", "big", "-p", "9007199254740993", "-l", "1", "--json"], { expect: ok });
await pair("data: page 2^53+1, text", ["db", "data", "ro", "big", "-p", "9007199254740993", "-l", "1"], { expect: ok });
await pair("data: limit beyond 64 bits (a REAL reaches LIMIT)", ["db", "data", "ro", "big", "-l", "99999999999999999999"], { expect: (r) => r.exitCode === 1 });
await pair("data: limit 0", ["db", "data", "ro", "big", "-p", "1e19", "-l", "0", "--json"], { expect: ok });
await pair("data: a view has no rowid", ["db", "data", "ro", "v1", "--json"], { expect: fails("no such column: rowid") });

// ---- 3. query ----------------------------------------------------------------------------------------------------------

await pair("query select", ["db", "query", "ro", "select * from users"], { expect: (r) => ok(r) && r.stdout.includes("Ann") });
await pair("query select --json", ["db", "query", "ro", "select * from users", "--json"], { expect: ok });
await pair("query: no rows", ["db", "query", "ro", "select * from users where id < 0"], { expect: (r) => ok(r) && r.stdout.includes("(no rows)") });
await pair("query --json: no rows", ["db", "query", "ro", "select * from users where id < 0", "--json"], { expect: ok });
await pair("query: more than 50 rows", ["db", "query", "ro", "select * from big"], { expect: (r) => ok(r) && r.stdout.includes("more rows") });
await pair("query: numbers and text", ["db", "query", "ro", "select 1 as a, 2.0 as b, 'x' as c, null as d, 1.5e10 as e, 9007199254740993 as f"], { expect: ok });
await pair("query: empty blob prints as nothing, not [object Object]", ["db", "query", "ro", "select zeroblob(0) as z, x'' as e, x'0102' as b, 1 as n"], { expect: (r) => ok(r) && !r.stdout.includes("[object Object]") });
await pair("query --json: empty blob", ["db", "query", "ro", "select zeroblob(0) as z, x'0102' as b", "--json"], { expect: ok });
await pair("query: repeated column name", ["db", "query", "ro", "select 1 as a, 2 as a, 3 as b"], { expect: ok });
await pair("query: only the first statement answers", ["db", "query", "ro", "select 1 as one; select 2 as two"], { expect: ok });
await pair("query: pragma", ["db", "query", "ro", "pragma table_info(orders)"], { expect: ok });
await pair("query: with", ["db", "query", "ro", "with t(x) as (select 1) select x from t"], { expect: ok });
await pair("query: explain", ["db", "query", "ro", "explain select 1"], { expect: ok });
await pair("query: syntax error", ["db", "query", "ro", "selec 1"], { expect: (r) => r.exitCode === 1 });
await pair("query: missing table", ["db", "query", "ro", "select * from nope"], { expect: (r) => r.exitCode === 1 });
await pair("query: write on a read-only connection", ["db", "query", "ro", "delete from big"], { expect: fails("is readonly") });
await pair("query: VACUUM INTO on a read-only connection", ["db", "query", "ro", "vacuum into '/tmp/x.db'"], { expect: fails("is readonly") });
await pair("query: attach refused", ["db", "query", "rw", "attach database '/tmp/x.db' as x"], { expect: fails("ATTACH and DETACH") });
await pair("query: insert on a writable connection", ["db", "query", "rw", "insert into big(n) values (500)"], { expect: (r) => ok(r) && r.stdout.includes("1 row(s) affected") });
await pair("query: two writes in one text", ["db", "query", "rw", "insert into big(n) values (501); insert into big(n) values (502)"], { expect: (r) => ok(r) && r.stdout.includes("2 row(s) affected") });
await pair("query: update touching nothing", ["db", "query", "rw", "update big set n = 1 where n = -99"], { expect: (r) => ok(r) && r.stdout.includes("0 row(s) affected") });
await pair("query: DDL", ["db", "query", "rw", "create table made_by_query(a)"], { expect: (r) => ok(r) && r.stdout.includes("0 row(s) affected") });
await pair("query: constraint failure", ["db", "query", "rw", "insert into users(id, name) values (1, 'dup')"], { expect: (r) => r.exitCode === 1 });
await pair("query: foreign key enforced", ["db", "query", "rw", "insert into orders(user_id, total) values (999, 1)"], { expect: (r) => r.exitCode === 1 });
await pair("query: delete on a writable connection", ["db", "query", "rw", "delete from big where n >= 500"], { expect: ok });
await pair("query: a blob", ["db", "query", "ro", "select avatar from users where avatar is not null"], { expect: ok });
await pair("query --json: a blob", ["db", "query", "ro", "select avatar from users where id = 1", "--json"], { expect: ok });
await pair("query: long text cut at 60", ["db", "query", "ro", "select bio from users where id = 2"], { expect: ok });
await pair("query: multi-line text", ["db", "query", "ro", "select bio from users where id = 3"], { expect: ok });
await pair("query: empty statement", ["db", "query", "ro", " "], { expect: (r) => r.exitCode === 1 });

// ---- 4. run ------------------------------------------------------------------------------------------------------------

await pair("run: a file that does not exist", ["db", "run", "rw", "{FX}/missing.sql"], { expect: fails("File not found:") });
await pair("run: an empty file", ["db", "run", "rw", "{FX}/blank.sql"], { expect: (r) => r.exitCode === 0 && r.stderr.includes("File is empty:") });
await pair("run: a write file on a read-only connection", ["db", "run", "ro", "{FX}/ok.sql"], { expect: fails("file contains write statements") });
await pair("run: reads on a read-only connection", ["db", "run", "ro", "{FX}/reads.sql"], { expect: (r) => ok(r) && r.stdout.includes("script executed") });
await pair("run: a write file", ["db", "run", "rw", "{FX}/ok.sql"], { expect: (r) => ok(r) && r.stdout.includes("script executed") });
await pair("run: the same file twice fails", ["db", "run", "rw", "{FX}/ok.sql"], { expect: (r) => r.exitCode === 1 });
await pair("run: failing statement", ["db", "run", "rw", "{FX}/bad.sql"], { expect: (r) => r.exitCode === 1 });
await pair("run: attach refused", ["db", "run", "rw", "{FX}/attach.sql"], { expect: fails("ATTACH and DETACH") });
await pair("query after run sees the new rows", ["db", "query", "ro", "select * from made order by a"], { expect: (r) => ok(r) && r.stdout.includes("2") });

// ---- 5. AI chat ---------------------------------------------------------------------------------------------------------

const ai = { PPM_AI_CHAT: "1" };
await pair("ai chat: list hides what is not available", ["db", "list"], { env: ai, expect: (r) => ok(r) && r.stdout.includes("not available to the AI chat") });
await pair("ai chat: list --json notes it on stderr", ["db", "list", "--json"], { env: ai, expect: (r) => ok(r) && r.stderr.includes("not available to the AI chat") });
await pair("ai chat: tables is handed to the tool", ["db", "tables", "ro"], { env: ai, expect: fails("does not run inside an AI chat") });
await pair("ai chat: schema is handed to the tool", ["db", "schema", "ro", "users"], { env: ai, expect: fails("db_query") });
await pair("ai chat: data is handed to the tool", ["db", "data", "ro", "users"], { env: ai, expect: fails("db_query") });
await pair("ai chat: query is handed to the tool", ["db", "query", "ro", "select 1"], { env: ai, expect: fails("db_query") });
await pair("ai chat: run is handed to the tool", ["db", "run", "ro", "{FX}/reads.sql"], { env: ai, expect: fails("db_execute") });
await pair("ai chat: a connection the user hid", ["db", "tables", "rw"], { env: ai, expect: fails("is not available to the AI chat") });
await pair("ai chat: query on a hidden connection", ["db", "query", "rw", "select 1"], { env: ai, expect: fails("is not available to the AI chat") });
await pair("ai chat: run on a hidden connection", ["db", "run", "rw", "{FX}/reads.sql"], { env: ai, expect: fails("is not available to the AI chat") });
await pair("ai chat: add with --ai on", ["db", "add", "-n", "aix", "-t", "sqlite", "-f", "{FX}/app.db", "--ai", "on"], { env: ai, expect: fails("does not make a connection available") });
await pair("ai chat: add of a URL with a password", ["db", "add", "-n", "aix", "-t", "postgres", "-c", "postgres://u:pw@127.0.0.1:1/d"], { env: ai, expect: fails("holds a password") });
await pair("ai chat: import", ["db", "import", "{FX}/nolist.json"], { env: ai, expect: fails("does not import connections") });
await pair("ai chat: edit of a hidden connection", ["db", "edit", "rw", "--name", "rw2"], { env: ai, expect: fails("is not available to the AI chat") });

// ---- 6. server connections that cannot be opened ------------------------------------------------------------------

await pair("tables: PostgreSQL that refuses the connection", ["db", "tables", "pg"], { expect: (r) => r.exitCode === 1 });
await pair("schema: PostgreSQL that refuses the connection", ["db", "schema", "pg", "users"], { expect: (r) => r.exitCode === 1 });
await pair("data: PostgreSQL that refuses the connection", ["db", "data", "pg", "users"], { expect: (r) => r.exitCode === 1 });
await pair("query: PostgreSQL that refuses the connection", ["db", "query", "pg", "select 1"], { expect: (r) => r.exitCode === 1 });
await pair("query: write refused before connecting (read-only)", ["db", "query", "pg", "delete from t"], { expect: fails("is readonly") });
await pair("run: PostgreSQL that refuses the connection", ["db", "run", "pg", "{FX}/reads.sql"], { expect: (r) => r.exitCode === 1 });
await pair("tables: a connection that asks for its password, no terminal", ["db", "tables", "my"], { expect: fails("asks for its password each time") });
await pair("query: a connection that asks for its password, no terminal", ["db", "query", "my", "select 1"], { expect: fails("asks for its password each time") });

// ---- 7. edit, duplicate, test, remove, import, driver ----------------------------------------------------------------

await pair("edit: nothing to change", ["db", "edit", "ro"], { expect: fails("Nothing to change") });
await pair("edit: unknown connection", ["db", "edit", "ghost", "--name", "x"], { expect: fails("Connection not found:") });
await pair("edit: rename", ["db", "edit", "empty", "--name", "blank"], { expect: (r) => ok(r) && r.stdout.includes("Updated connection:") });
await pair("edit: group and colour", ["db", "edit", "blank", "-g", "Archive", "--color", "#ff0000"], { expect: ok });
await pair("edit: clear group and colour", ["db", "edit", "blank", "-g", "", "--color", "none"], { expect: ok });
await pair("edit: a SQLite file takes --file only", ["db", "edit", "ro", "-c", "postgres://x"], { expect: fails("takes --file only") });
await pair("edit: a server takes no --file", ["db", "edit", "pg", "-f", "{FX}/app.db"], { expect: fails("takes --connection-string, not --file") });
await pair("edit: new URL for a server", ["db", "edit", "pg", "-c", "postgres://alice@127.0.0.1:2/appdb"], { expect: ok });
await pair("edit: password mode", ["db", "edit", "pg", "--password-mode", "ask-user"], { expect: ok });
await pair("duplicate", ["db", "duplicate", "ro"], { expect: (r) => ok(r) && r.stdout.includes("Copied connection:") });
await pair("list after edits", ["db", "list"], { expect: ok });
await pair("test: SQLite", ["db", "test", "ro"], { expect: (r) => ok(r) && r.stdout.includes("Connection successful") });
await pair("test: unknown", ["db", "test", "ghost"], { expect: (r) => r.exitCode === 1 });
{
  // Known difference (docs/deviations.md): the reference's test counts rows with an unescaped table name, so a
  // quote in one fails the whole test; Rust quotes the name and succeeds.
  const ts = await runCli("ts", ["db", "test", "odd"], {});
  const rs = await runCli("rs", ["db", "test", "odd"], {});
  check("test: SQLite with a quote in a table name — TS fails on it, Rust succeeds (deviation)",
    ts.exitCode === 1 && /unrecognized token/.test(ts.stdout + ts.stderr) && rs.exitCode === 0 && rs.stdout.includes("Connection successful"),
    JSON.stringify({ ts, rs }, null, 1));
}
await pair("test: PostgreSQL that refuses the connection", ["db", "test", "pg"], { expect: (r) => r.exitCode === 1 });
await pair("test: asks for a password, no terminal", ["db", "test", "my"], { expect: (r) => r.exitCode === 1 && r.stderr.includes("no terminal") });
await pair("import: no file", ["db", "import", "{FX}/gone.json"], { expect: fails("File not found:") });
await pair("import: not JSON", ["db", "import", "{FX}/notjson.json"], { expect: fails("is not JSON") });
await pair("import: no connections list", ["db", "import", "{FX}/nolist.json"], { expect: fails("not a PPM connections export") });
await pair("import: a file that brings connections, some refused", ["db", "import", "{FX}/import-ok.json"], { expect: (r) => ok(r) && r.stdout.includes("Imported") });
await pair("import: the data envelope", ["db", "import", "{FX}/import-data.json"], { expect: ok });
await pair("list after import", ["db", "list"], { expect: (r) => ok(r) && r.stdout.includes("Imported") });
await pair("list --json after import", ["db", "list", "--json"], { expect: ok });
await pair("add: a path long enough to be cut in the list", ["db", "add", "-n", "longpath", "-t", "sqlite", "-f", "{FX}/a-folder-with-a-rather-long-name-to-push-the-path-past-seventy/x.db"], { expect: ok });
await pair("list: the long path is cut at 70", ["db", "list"], { expect: (r) => ok(r) && r.stdout.includes("...") });
await pair("add: ai on outside a chat", ["db", "add", "-n", "aion", "-t", "sqlite", "-f", "{FX}/empty.db", "--ai", "on"], { expect: ok });
await pair("edit: a SQLite file", ["db", "edit", "aion", "-f", "{FX}/app.db"], { expect: ok });
await pair("edit: ai off", ["db", "edit", "aion", "--ai", "off"], { expect: ok });
await pair("edit: bad password mode", ["db", "edit", "pg", "--password-mode", "nope"], { expect: fails("--password-mode must be") });
await pair("edit: a path in PPM's own folder", ["db", "edit", "aion", "-f", "{DB}"], { expect: fails("protected location") });
await pair("remove: unknown", ["db", "remove", "ghost"], { expect: fails("Connection not found:") });
await pair("remove", ["db", "remove", "blank"], { expect: (r) => ok(r) && r.stdout.includes("Removed connection:") });
// The Status cell of one driver's row in the `driver list` table.
const driverStatus = (stdout, id) => {
  const line = stdout.split("\n").find((l) => l.startsWith("| " + id + " "));
  return line ? line.split("|").map((c) => c.trim()).filter(Boolean).pop() : undefined;
};
await pair("driver list (the Rust MySQL driver is built in; SSH is missing until installed, as in TS)", ["db", "driver", "list"], {
  expect: (r) => ok(r) && driverStatus(r.stdout, "mysql") === "not installed" && driverStatus(r.stdout, "ssh") === "not installed",
  loose: (r) => driverStatus(r.stdout, "mysql") === "installed" && driverStatus(r.stdout, "ssh") === "not installed",
});
await pair("driver list --json", ["db", "driver", "list", "--json"], {
  expect: (r) => ok(r) && JSON.parse(r.stdout).every((d) => d.state === "missing"),
  loose: (r) => {
    const drivers = JSON.parse(r.stdout);
    const [mysql, ssh] = drivers;
    return drivers.map((d) => d.id).join() === "mysql,ssh" && mysql.state === "installed" && mysql.installed?.builtIn === true && ssh.state === "missing" && ssh.installed === null;
  },
});
await pair("driver remove: unknown id", ["db", "driver", "remove", "nope"], { expect: (r) => r.exitCode === 1 });
await pair("driver install: unknown id", ["db", "driver", "install", "nope"], { expect: (r) => r.exitCode === 1 });
await pair("db --help", ["db", "--help"], { expect: ok });
// Help pages: the group, every subcommand (read from TS's own list), the nested `driver` group, and the `help` forms.
{
  const names = (page) => {
    const lines = page.split("\n");
    return lines.slice(lines.indexOf("Commands:") + 1).filter((l) => /^  \S/.test(l)).map((l) => l.trim().split(/\s+/)[0]).filter((n) => n !== "help");
  };
  const group = await pair("db -h", ["db", "-h"], { expect: ok });
  await pair("db (no subcommand)", ["db"], {});
  await pair("db help", ["db", "help"], { expect: ok });
  const subs = names(group.ts.stdout);
  check("the TS db help lists the subcommands", subs.length >= 12, group.ts.stdout);
  for (const sub of subs) {
    await pair(`db ${sub} --help`, ["db", sub, "--help"], { expect: ok });
    await pair(`db help ${sub}`, ["db", "help", sub], { expect: ok });
  }
  await pair("db driver (no subcommand)", ["db", "driver"], {});
  const driver = await pair("db driver --help", ["db", "driver", "--help"], { expect: ok });
  for (const sub of names(driver.ts.stdout)) {
    await pair(`db driver ${sub} --help`, ["db", "driver", sub, "--help"], { expect: ok });
    await pair(`db driver help ${sub}`, ["db", "driver", "help", sub], { expect: ok });
  }
}
await pair("db: an unknown subcommand", ["db", "nope"], { expect: (r) => r.exitCode === 1 });
await pair("db query: missing sql", ["db", "query", "ro"], { expect: (r) => r.exitCode === 1 });
await pair("db data --help", ["db", "data", "--help"], { expect: ok });


// ---- 8. with a PPM running: the connection commands go through it ------------------------------------------------------

function startLiveServer(side, port) {
  const args = ["__serve__", String(port), "127.0.0.1"];
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, { env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }), stdin: "ignore", stdout: "ignore", stderr: "pipe" });
}
async function waitFor(fn, timeoutMs = 15_000, stepMs = 100) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await fn()) return true;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return false;
}
const servers = {};
try {
  for (const side of SIDES) {
    servers[side] = startLiveServer(side, PORTS[side]);
    const ready = await waitFor(async () => (await fetch(`http://127.0.0.1:${PORTS[side]}/api/health`)).status < 500);
    check(`${side}: live server started on ${PORTS[side]}`, ready);
  }
  const live = async (label, args, opts = {}) => {
    const out = {};
    for (const side of SIDES) {
      const r = await runCli(side, args.map((a) => a.replaceAll("{FX}", fx(side))), opts);
      out[side] = {
        exitCode: r.exitCode,
        stdout: norm(side, r.stdout),
        stderr: norm(side, r.stderr).replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<P>").replace(/PPM \S+ \(<DB>\)/g, "PPM <profile> (<DB>)"),
      };
    }
    const same = out.ts.exitCode === out.rs.exitCode && out.ts.stdout === out.rs.stdout && out.ts.stderr === out.rs.stderr;
    // `list` and the data commands read ppm.db themselves, whether or not a PPM runs.
    const through = opts.inProcess
      ? out.ts.stderr === ""
      : out.ts.stderr.includes("127.0.0.1:<P>") && !out.ts.stderr.includes("written directly");
    check(`live: ${label}${through ? "" : " [oracle did not go through the server]"}`, same && through, same ? out.ts : out);
  };
  await live("list reads the database itself", ["db", "list"], { inProcess: true });
  await live("tables reads the database itself", ["db", "tables", "ro"], { inProcess: true });
  await live("add", ["db", "add", "-n", "livedb", "-t", "sqlite", "-f", "{FX}/app.db"]);
  await live("edit", ["db", "edit", "livedb", "--name", "livedb2", "-g", "Live"]);
  await live("test", ["db", "test", "livedb2"]);
  await live("duplicate", ["db", "duplicate", "livedb2"]);
  await live("remove", ["db", "remove", "livedb2"]);
} finally {
  for (const side of SIDES) {
    try { servers[side]?.kill("SIGTERM"); } catch {}
  }
  for (const side of SIDES) {
    try { await servers[side]?.exited; } catch {}
  }
}

// ---- 9. the audit rows -----------------------------------------------------------------------------------------------

function auditRows(side) {
  const file = join(HOMES[side], "query-audit.db");
  if (!existsSync(file)) return [];
  const db = new Database(file, { readonly: true });
  const rows = db
    .query(
      `SELECT connection_name, db_type, source, actor, operation, sql, params_json, status, error, row_count,
              result_head, result_tail, result_truncated, caller_ip, caller_ua
         FROM query_log ORDER BY id`,
    )
    .all();
  db.close();
  return rows.map((r) => JSON.parse(norm(side, JSON.stringify(r))));
}
const audit = { ts: auditRows("ts"), rs: auditRows("rs") };
check("audit: the commands wrote rows", audit.ts.length > 20, audit.ts.length);
check("audit: every row is source cli, actor cli", audit.ts.every((r) => r.source === "cli" && r.actor === "cli"), audit.ts.slice(0, 2));
check("audit: the same number of rows", audit.ts.length === audit.rs.length, { ts: audit.ts.length, rs: audit.rs.length });
let firstDifference = null;
for (let i = 0; i < Math.min(audit.ts.length, audit.rs.length); i++) {
  if (JSON.stringify(audit.ts[i]) !== JSON.stringify(audit.rs[i])) {
    firstDifference = { index: i, ts: audit.ts[i], rs: audit.rs[i] };
    break;
  }
}
check("audit: TS == RS row for row", firstDifference === null, firstDifference);

// `ppm db history` is Rust-only (ppm/85, docs/deviations.md): it reads back the audit rows the commands above wrote.
{
  const ts = await runCli("ts", ["db", "history", "ro"]);
  check("the reference has no `db history`", ts.exitCode !== 0 && /unknown command 'history'/.test(ts.stderr), ts);
  const rows = await runCli("rs", ["db", "history", "ro", "--json", "--limit", "500"]);
  let parsed = [];
  try { parsed = JSON.parse(rows.stdout); } catch {}
  check("`db history ro --json` lists that connection's statements, source cli", rows.exitCode === 0 && parsed.length > 0 && parsed.every((r) => r.source === "cli"), rows);
  const one = await runCli("rs", ["db", "history", "ro", "-n", "1"]);
  check("`db history -n 1` prints one statement", one.exitCode === 0 && one.stdout.replace(/\x1b\[[0-9;]*m/g, "").split("\n").filter((l) => /^\d{4}-/.test(l)).length === 1, one);
  const ghost = await runCli("rs", ["db", "history", "ghost"]);
  check("`db history` of an unknown connection exits 1", ghost.exitCode === 1 && ghost.stderr.includes("Connection not found:"), ghost);
  const bad = await runCli("rs", ["db", "history", "ro", "--limit", "501"]);
  check("`db history --limit 501` is refused", bad.exitCode === 1 && bad.stderr.includes("--limit takes a whole number from 1 to 500"), bad);
}

console.log(`p15-cli-db: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
