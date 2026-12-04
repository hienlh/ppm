// Paired TS (76b70b9d1) == Rust contract for `ppm db tables | schema | data | query | run` on a real
// PostgreSQL or MySQL server (one disposable container the runner starts; see
// run-p15-cli-db-servers.sh). Each side has its own database on the one server, seeded through
// `ppm db run` itself, so the seed is also a check of `run` on a server. Every case runs the same
// argv on both sides and compares exit code, stdout and stderr byte for byte (ANSI included), then
// the audit rows both sides wrote are compared.
import { Database } from "bun:sqlite";
import { mkdirSync, writeFileSync, readFileSync, existsSync } from "node:fs";
import { join } from "node:path";

const ENGINE = process.env.DB_ENGINE; // postgres | mysql
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const DB_FILES = { ts: "ppm.db", rs: "ppm-rs.db" };
const SIDES = ["ts", "rs"];
const db = JSON.parse(readFileSync("/scratch/db.json", "utf8"));
const PORT = process.env.DB_RELAY_PORT || "15432";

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
const dbName = (side) => `app_${side}`;
const url = (side) => {
  const user = ENGINE === "postgres" ? "postgres" : "root";
  return `${ENGINE}://${user}:${db.password}@127.0.0.1:${PORT}/${dbName(side)}`;
};

function norm(side, text) {
  return String(text ?? "")
    .replaceAll(fx(side), "<FX>")
    .replaceAll(dbName(side), "app")
    .replaceAll(db.password, "<PW>")
    .replaceAll("/scratch/reference", "<HOME>")
    .replaceAll("/scratch/rust", "<HOME>")
    .replace(/PPM v\d+\.\d+\.\d+\S*/g, "PPM v<V>")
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

async function pair(label, args, { env, expect } = {}) {
  const out = {};
  for (const side of SIDES) {
    const argv = args.map((a) => a.replaceAll("{FX}", fx(side)).replaceAll("{URL}", url(side)));
    const r = await runCli(side, argv, { env });
    out[side] = { exitCode: r.exitCode, stdout: norm(side, r.stdout), stderr: norm(side, r.stderr) };
  }
  const same = out.ts.exitCode === out.rs.exitCode && out.ts.stdout === out.rs.stdout && out.ts.stderr === out.rs.stderr;
  const expected = expect ? expect(out.ts) : true;
  check(`${label}${expected ? "" : " [oracle did not do what the case expects]"}`, same && expected, same ? out.ts : out);
  return out;
}

const ok = (r) => r.exitCode === 0;
const fails = (text) => (r) => r.exitCode === 1 && r.stderr.includes(text);

// ---- seeds -----------------------------------------------------------------------------------------------------------

const POSTGRES_SEED = `
CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE authors (id serial PRIMARY KEY, name text NOT NULL UNIQUE, born date, meta jsonb, tags text[], mood mood);
CREATE TABLE books (
  id bigserial PRIMARY KEY, author_id integer REFERENCES authors(id), title varchar(80) NOT NULL,
  price numeric(10,2), published timestamptz, in_print boolean NOT NULL DEFAULT true, cover bytea,
  uid uuid, big bigint, rating double precision, CONSTRAINT price_positive CHECK (price IS NULL OR price >= 0));
CREATE TABLE numbers (n integer PRIMARY KEY, label text);
CREATE TABLE no_key (a integer, b text);
CREATE TABLE docs (id integer PRIMARY KEY, body jsonb, raw bytea);
INSERT INTO docs VALUES (1, '{"type":"Buffer","data":[104,105]}', 'hi'), (2, '{"0":1}', ''), (3, '{}', NULL);
CREATE SCHEMA extra;
CREATE TABLE extra.notes (id serial PRIMARY KEY, body text);
INSERT INTO authors (name, born, meta, tags, mood) VALUES
  ('Ada Lovelace', '1815-12-10', '{"k":[1,2],"s":"x"}', '{math,poetry}', 'happy'),
  ('Grace Hopper', '1906-12-09', NULL, NULL, NULL),
  ('Zoë Ünïcode ✓ 日本', '1970-01-01', '{}', '{}', 'sad');
INSERT INTO books (author_id, title, price, published, in_print, cover, uid, big, rating) VALUES
  (1, 'Notes', 12.50, '2020-01-02 03:04:05.678+00', true, '\\xff00ab', '11111111-2222-3333-4444-555555555555', 9007199254740993, 4.25),
  (1, E'Comma, "quote"\\nnewline', 0.00, NULL, false, NULL, NULL, NULL, NULL),
  (2, 'Compilers', 99999999.99, '1952-06-01 00:00:00+00', true, '\\x', NULL, -9223372036854775808, 1e-7),
  (NULL, 'Orphan', NULL, NULL, true, NULL, NULL, 0, NULL);
INSERT INTO numbers SELECT n, 'n' || n FROM generate_series(1, 120) n;
INSERT INTO no_key VALUES (1, 'x'), (1, 'x'), (2, NULL);
INSERT INTO extra.notes (body) VALUES ('first'), (NULL);
CREATE VIEW book_titles AS SELECT b.id, b.title, a.name AS author FROM books b LEFT JOIN authors a ON a.id = b.author_id;
CREATE SEQUENCE order_seq START 100;
`;

const MYSQL_SEED = `
CREATE TABLE authors (id int AUTO_INCREMENT PRIMARY KEY, name varchar(100) NOT NULL UNIQUE, born date, meta json,
  mood enum('sad','ok','happy'), tags set('a','b','c')) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE books (
  id bigint AUTO_INCREMENT PRIMARY KEY, author_id int, title varchar(80) NOT NULL, price decimal(10,2),
  published datetime(3), in_print tinyint(1) NOT NULL DEFAULT 1, cover blob, uid char(36), big bigint, rating double,
  CONSTRAINT fk_author FOREIGN KEY (author_id) REFERENCES authors(id),
  CONSTRAINT price_positive CHECK (price IS NULL OR price >= 0)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE numbers (n int PRIMARY KEY, label varchar(20)) ENGINE=InnoDB;
CREATE TABLE no_key (a int, b varchar(10)) ENGINE=InnoDB;
CREATE TABLE docs (id int PRIMARY KEY, body json, raw blob) ENGINE=InnoDB;
INSERT INTO docs VALUES (1, '{"type":"Buffer","data":[104,105]}', 'hi'), (2, '{"0":1}', ''), (3, '{}', NULL);
INSERT INTO authors (name, born, meta, mood, tags) VALUES
  ('Ada Lovelace', '1815-12-10', '{"k":[1,2],"s":"x"}', 'happy', 'a,b'),
  ('Grace Hopper', '1906-12-09', NULL, NULL, NULL),
  ('Zoë Ünïcode ✓ 日本', '1970-01-01', '{}', 'sad', '');
INSERT INTO books (author_id, title, price, published, in_print, cover, uid, big, rating) VALUES
  (1, 'Notes', 12.50, '2020-01-02 03:04:05.678', 1, X'ff00ab', '11111111-2222-3333-4444-555555555555', 9007199254740993, 4.25),
  (1, 'Comma, "quote"', 0.00, NULL, 0, NULL, NULL, NULL, NULL),
  (2, 'Compilers', 99999999.99, '1952-06-01 00:00:00', 1, X'', NULL, -9223372036854775808, 1e-7),
  (NULL, 'Orphan', NULL, NULL, 1, NULL, NULL, 0, NULL);
INSERT INTO numbers SELECT n, CONCAT('n', n) FROM (WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 120) SELECT n FROM s) t;
INSERT INTO no_key VALUES (1, 'x'), (1, 'x'), (2, NULL);
CREATE VIEW book_titles AS SELECT b.id, b.title, a.name AS author FROM books b LEFT JOIN authors a ON a.id = b.author_id;
`;

for (const side of SIDES) {
  mkdirSync(fx(side), { recursive: true });
  writeFileSync(join(fx(side), "seed.sql"), ENGINE === "postgres" ? POSTGRES_SEED : MYSQL_SEED);
  writeFileSync(join(fx(side), "reads.sql"), "SELECT 1;\nSELECT 2;\n");
  writeFileSync(join(fx(side), "write-ok.sql"), "CREATE TABLE made (a int);\nINSERT INTO made VALUES (1);\nINSERT INTO made VALUES (2);\n");
  writeFileSync(join(fx(side), "rolls-back.sql"), "CREATE TABLE half (a int);\nINSERT INTO half VALUES (1);\nINSERT INTO nope VALUES (1);\n");
  writeFileSync(join(fx(side), "own-tx.sql"), "BEGIN;\nCREATE TABLE inner_tx (a int);\nINSERT INTO inner_tx VALUES (7);\nCOMMIT;\n");
}

function makeWritable(names) {
  for (const side of SIDES) {
    const file = new Database(join(HOMES[side], DB_FILES[side]));
    const table = side === "ts" ? "connections" : "saved_servers";
    for (const name of names) file.query(`UPDATE ${table} SET readonly = 0 WHERE name = ?`).run(name);
    file.close();
  }
}

// ---- connections and the seed ----------------------------------------------------------------------------------------

await pair("add: the read-only connection", ["db", "add", "-n", "ro", "-t", ENGINE, "-c", "{URL}"], { expect: ok });
await pair("add: the writable connection", ["db", "add", "-n", "rw", "-t", ENGINE, "-c", "{URL}"], { expect: ok });
makeWritable(["rw"]);
await pair("list shows the URL without its password", ["db", "list"], { expect: (r) => ok(r) && !r.stdout.includes("<PW>") && r.stdout.includes("***") });
await pair("test: the server answers", ["db", "test", "ro"], { expect: (r) => ok(r) && r.stdout.includes("Connection successful") });
await pair("run: the seed on a read-only connection is refused", ["db", "run", "ro", "{FX}/seed.sql"], { expect: fails("file contains write statements") });
await pair("run: the seed", ["db", "run", "rw", "{FX}/seed.sql"], { expect: (r) => ok(r) && r.stdout.includes("statement(s) executed") });
await pair("run: reads on a read-only connection", ["db", "run", "ro", "{FX}/reads.sql"], { expect: (r) => ok(r) && r.stdout.includes("statement(s) executed") });

// ---- tables / schema / data ------------------------------------------------------------------------------------------

await pair("tables", ["db", "tables", "ro"], { expect: (r) => ok(r) && r.stdout.includes("books") });
await pair("tables --json", ["db", "tables", "ro", "--json"], { expect: ok });
for (const table of ["authors", "books", "numbers", "no_key", "book_titles"]) {
  await pair(`schema ${table}`, ["db", "schema", "ro", table], { expect: ok });
  await pair(`schema ${table} --json`, ["db", "schema", "ro", table, "--json"], { expect: ok });
}
await pair("schema of a missing table", ["db", "schema", "ro", "nope"], { expect: ok });
if (ENGINE === "postgres") {
  await pair("schema in another schema", ["db", "schema", "ro", "notes", "-s", "extra"], { expect: ok });
  await pair("data in another schema", ["db", "data", "ro", "notes", "-s", "extra"], { expect: ok });
}
await pair("data authors", ["db", "data", "ro", "authors"], { expect: (r) => ok(r) && r.stdout.includes("total rows") });
await pair("data authors --json", ["db", "data", "ro", "authors", "--json"], { expect: ok });
await pair("data books", ["db", "data", "ro", "books"], { expect: ok });
await pair("data books --json", ["db", "data", "ro", "books", "--json"], { expect: ok });
await pair("data numbers page 3 of 25", ["db", "data", "ro", "numbers", "-p", "3", "-l", "25"], { expect: ok });
await pair("data numbers: default limit of 50", ["db", "data", "ro", "numbers"], { expect: ok });
await pair("data numbers --order n --desc", ["db", "data", "ro", "numbers", "--order", "n", "--desc", "-l", "5"], { expect: ok });
await pair("data numbers: past the end", ["db", "data", "ro", "numbers", "-p", "99"], { expect: ok });
await pair("data of a missing table", ["db", "data", "ro", "nope"], { expect: (r) => r.exitCode === 1 });
await pair("data --order of a missing column", ["db", "data", "ro", "numbers", "--order", "nope"], { expect: (r) => r.exitCode === 1 });
await pair("data: a table with no key", ["db", "data", "ro", "no_key"], { expect: ok });
await pair("data: a view", ["db", "data", "ro", "book_titles"], { expect: ok });
// JSON that looks like a Node Buffer is an ordinary object (`[object Object]`); only a real bytea / blob is bytes.
await pair("data docs (JSON shaped like a Buffer vs real bytes)", ["db", "data", "ro", "docs"], { expect: ok });
await pair("data docs --json", ["db", "data", "ro", "docs", "--json"], { expect: ok });
await pair("query docs", ["db", "query", "ro", "select * from docs order by id"], { expect: ok });
await pair("query docs --json", ["db", "query", "ro", "select * from docs order by id", "--json"], { expect: ok });
// page and limit are JavaScript doubles all the way to the SQL: a value outside 64 bits reaches the server as the
// text JavaScript writes, and the server's own refusal is the answer.
await pair("data: offset beyond 64 bits", ["db", "data", "ro", "numbers", "-p", "4611686018427387905", "-l", "4"], { expect: (r) => r.exitCode === 1 });
await pair("data: limit beyond 64 bits", ["db", "data", "ro", "numbers", "-l", "99999999999999999999"], { expect: (r) => r.exitCode === 1 });
await pair("data: page 1e19 with limit 0, echoed as JS writes it", ["db", "data", "ro", "numbers", "-p", "10000000000000000000", "-l", "0", "--json"], { expect: ok });
await pair("data: page 1e19 with limit 0, text", ["db", "data", "ro", "numbers", "-p", "10000000000000000000", "-l", "0"], { expect: ok });
await pair("data: offset 2^62 (PostgreSQL reads it as a bigint; mysql2 sends a double the server refuses)", ["db", "data", "ro", "numbers", "-p", "4611686018427387905", "-l", "1", "--json"], { expect: (r) => ok(r) === (ENGINE === "postgres") });
await pair("data: page 1e20 with limit 0, exact stdout (21 digits, no exponent)", ["db", "data", "ro", "numbers", "-p", "100000000000000000000", "-l", "0", "--json"], { expect: (r) => ok(r) && r.stdout.includes('"page": 100000000000000000000,') });
await pair("data: page 1e21 with limit 0, exact stdout (JS exponent form)", ["db", "data", "ro", "numbers", "-p", "1000000000000000000000", "-l", "0", "--json"], { expect: (r) => ok(r) && r.stdout.includes('"page": 1e+21,') });
await pair("data: page 2^53+1", ["db", "data", "ro", "numbers", "-p", "9007199254740993", "-l", "1", "--json"], { expect: ok });
await pair("data: limit that is not a number", ["db", "data", "ro", "numbers", "-l", "abc"], { expect: (r) => r.exitCode === 1 });
await pair("data: negative limit", ["db", "data", "ro", "numbers", "-l", "-1"], { expect: (r) => r.exitCode === 1 });
await pair("data: page 0 (PostgreSQL refuses a negative offset; MySQL clamps it to 0)", ["db", "data", "ro", "numbers", "-p", "0", "-l", "3"], { expect: (r) => ok(r) === (ENGINE === "mysql") });

// ---- query -----------------------------------------------------------------------------------------------------------
if (ENGINE === "postgres") {
  // A repeated column name keeps the last column's value, and the last column's type decides how it prints.
  const buf = "decode('6869','hex')";
  const json = `'{"type":"Buffer","data":[65]}'::jsonb`;
  const bytesFirst = "select " + buf + " as x, " + json + " as x";
  const jsonFirst = "select " + json + " as x, " + buf + " as x";
  await pair("query: repeated name, bytea then JSON look-alike", ["db", "query", "ro", bytesFirst], { expect: (r) => ok(r) && r.stdout.includes("[object Object]") });
  await pair("query: repeated name, JSON look-alike then bytea", ["db", "query", "ro", jsonFirst], { expect: (r) => ok(r) && r.stdout.includes("hi") });
  await pair("query --json: repeated name, bytea then JSON", ["db", "query", "ro", bytesFirst, "--json"], { expect: ok });
  await pair("query --json: repeated name, JSON then bytea", ["db", "query", "ro", jsonFirst, "--json"], { expect: ok });
}

await pair("query select", ["db", "query", "ro", "select * from authors order by id"], { expect: ok });
await pair("query select --json", ["db", "query", "ro", "select * from authors order by id", "--json"], { expect: ok });
await pair("query books --json", ["db", "query", "ro", "select * from books order by id", "--json"], { expect: ok });
await pair("query: no rows", ["db", "query", "ro", "select * from authors where id < 0"], { expect: (r) => ok(r) && r.stdout.includes("(no rows)") });
await pair("query --json: no rows", ["db", "query", "ro", "select * from authors where id < 0", "--json"], { expect: ok });
await pair("query: more than 50 rows", ["db", "query", "ro", "select * from numbers order by n"], { expect: (r) => ok(r) && r.stdout.includes("more rows") });
await pair("query: values", ["db", "query", "ro", "select 1 as a, 2.5 as b, 'x' as c, null as d, true as e"], { expect: ok });
await pair("query: repeated column name", ["db", "query", "ro", "select 1 as a, 2 as a, 3 as b"], { expect: ok });
await pair("query: syntax error", ["db", "query", "ro", "selec 1"], { expect: (r) => r.exitCode === 1 });
await pair("query: missing table", ["db", "query", "ro", "select * from nope"], { expect: (r) => r.exitCode === 1 });
await pair("query: division by zero (an error on PostgreSQL, NULL on MySQL)", ["db", "query", "ro", "select 1/0"], { expect: (r) => (ENGINE === "postgres" ? r.exitCode === 1 : ok(r)) });
await pair("query: write on a read-only connection", ["db", "query", "ro", "delete from numbers"], { expect: fails("is readonly") });
await pair("query: a write hidden in a read the server refuses", ["db", "query", "ro", ENGINE === "postgres" ? "select nextval('order_seq')" : "select 1 into outfile '/tmp/x'"], { expect: (r) => r.exitCode === 1 });
await pair("query: insert on a writable connection", ["db", "query", "rw", "insert into numbers values (500, 'x')"], { expect: (r) => ok(r) && r.stdout.includes("1 row(s) affected") });
await pair("query: update of several rows", ["db", "query", "rw", "update numbers set label = 'y' where n >= 500 or n <= 3"], { expect: (r) => ok(r) && r.stdout.includes("row(s) affected") });
await pair("query: update touching nothing", ["db", "query", "rw", "update numbers set label = 'z' where n = -1"], { expect: (r) => ok(r) && r.stdout.includes("0 row(s) affected") });
await pair("query: constraint failure", ["db", "query", "rw", "insert into authors (name) values ('Ada Lovelace')"], { expect: (r) => r.exitCode === 1 });
await pair("query: foreign key failure", ["db", "query", "rw", "insert into books (author_id, title) values (999, 'x')"], { expect: (r) => r.exitCode === 1 });
await pair("query: delete on a writable connection", ["db", "query", "rw", "delete from numbers where n >= 500"], { expect: ok });
await pair("query: DDL", ["db", "query", "rw", "create table made_by_query (a int)"], { expect: ok });
await pair("query: show", ["db", "query", "ro", ENGINE === "postgres" ? "show server_version_num" : "show tables"], { expect: ok });
await pair("query: explain", ["db", "query", "ro", "explain select * from numbers"], { expect: (r) => r.exitCode === 0 || r.exitCode === 1 });

// ---- run -------------------------------------------------------------------------------------------------------------

await pair("run: a write file", ["db", "run", "rw", "{FX}/write-ok.sql"], { expect: (r) => ok(r) && r.stdout.includes("3 statement(s) executed") });
await pair("run: the same file twice fails", ["db", "run", "rw", "{FX}/write-ok.sql"], { expect: (r) => r.exitCode === 1 });
await pair("run: a failing file", ["db", "run", "rw", "{FX}/rolls-back.sql"], { expect: (r) => r.exitCode === 1 });
await pair("query: what the failing file left behind", ["db", "query", "rw", "select count(*) as n from half"], { expect: (r) => r.exitCode === 0 || r.exitCode === 1 });
if (ENGINE === "postgres") {
  await pair("run: a file with its own BEGIN and COMMIT", ["db", "run", "rw", "{FX}/own-tx.sql"], { expect: ok });
  await pair("query: what the own-transaction file made", ["db", "query", "rw", "select * from inner_tx"], { expect: ok });
}
await pair("query after run sees the new rows", ["db", "query", "ro", "select * from made order by a"], { expect: ok });

// ---- a connection that asks for its password ---------------------------------------------------------------------------

await pair("add: asks for its password", ["db", "add", "-n", "asks", "-t", ENGINE, "-c", "{URL}", "--password-mode", "ask"], { expect: ok });
await pair("tables: asks for its password, no terminal", ["db", "tables", "asks"], { expect: fails("asks for its password each time") });
await pair("query: asks for its password, no terminal", ["db", "query", "asks", "select 1"], { expect: fails("asks for its password each time") });
await pair("test: asks for its password, no terminal", ["db", "test", "asks"], { expect: (r) => r.exitCode === 1 });

// ---- a wrong password and a missing database ---------------------------------------------------------------------------

const wrong = (side) => url(side).replace(db.password, "wrong-password");
for (const side of SIDES) {
  const r = await runCli(side, ["db", "add", "-n", "badpw", "-t", ENGINE, "-c", wrong(side)]);
  check(`${side}: add with a wrong password`, r.exitCode === 0, r);
  const r2 = await runCli(side, ["db", "add", "-n", "nodb", "-t", ENGINE, "-c", url(side).replace(dbName(side), "no_such_db")]);
  check(`${side}: add with a database that does not exist`, r2.exitCode === 0, r2);
}
await pair("tables: a wrong password", ["db", "tables", "badpw"], { expect: (r) => r.exitCode === 1 });
await pair("query: a wrong password", ["db", "query", "badpw", "select 1"], { expect: (r) => r.exitCode === 1 });
await pair("test: a wrong password", ["db", "test", "badpw"], { expect: (r) => r.exitCode === 1 });
await pair("tables: a database that does not exist", ["db", "tables", "nodb"], { expect: (r) => r.exitCode === 1 });

// ---- the audit rows --------------------------------------------------------------------------------------------------

function auditRows(side) {
  const file = join(HOMES[side], "query-audit.db");
  if (!existsSync(file)) return [];
  const audit = new Database(file, { readonly: true });
  const rows = audit
    .query(
      `SELECT connection_name, db_type, source, actor, operation, sql, params_json, status, error, row_count,
              result_head, result_tail, result_truncated, caller_ip, caller_ua
         FROM query_log ORDER BY id`,
    )
    .all();
  audit.close();
  return rows.map((r) => JSON.parse(norm(side, JSON.stringify(r))));
}
const audit = { ts: auditRows("ts"), rs: auditRows("rs") };
check("audit: the commands wrote rows", audit.ts.length > 20, audit.ts.length);
check("audit: the same number of rows", audit.ts.length === audit.rs.length, { ts: audit.ts.length, rs: audit.rs.length });
let firstDifference = null;
for (let i = 0; i < Math.min(audit.ts.length, audit.rs.length); i++) {
  if (JSON.stringify(audit.ts[i]) !== JSON.stringify(audit.rs[i])) {
    firstDifference = { index: i, ts: audit.ts[i], rs: audit.rs[i] };
    break;
  }
}
check("audit: TS == RS row for row", firstDifference === null, firstDifference);

console.log(`p15-cli-db-servers (${ENGINE}): ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
