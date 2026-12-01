// A saved SQLite connection, by id, against the same file opened as a "file" connection (T1): the same routes, but the
// identity, the read-only flag and the credential-store refusals belong to the saved row, never to the file route.
import { linkSync, mkdirSync, renameSync, symlinkSync, writeFileSync } from "node:fs";

export default async function (ctx) {
  const { step, sides } = ctx;
  const base = "/api/db/connections/{rw}";
  const file = "/api/db/connections/file";
  const at = "path=%FILE%";
  await ctx.connect("rw", { name: "Library", readonly: false });
  await ctx.connect("ro", { name: "Library read only", readonly: true });

  // The data routes the file connection already serves, on the saved id.
  await step("tables live", "GET", base + "/tables", undefined, { expect: 200 });
  await step("tables cached", "GET", base + "/tables?cached=1", undefined, { expect: 200 });
  await step("tables of a file", "GET", file + "/tables?" + at, undefined, { expect: 200 });
  await step("tables in another database", "GET", base + "/tables?database=other");
  await step("schema", "GET", base + "/schema?table=books", undefined, { expect: 200 });
  await step("schema with a foreign key", "GET", base + "/schema?table=book_tags", undefined, { expect: 200 });
  await step("schema of a file", "GET", file + "/schema?" + at + "&table=books", undefined, { expect: 200 });
  await step("schema without a table", "GET", base + "/schema", undefined, { expect: 400 });
  await step("schema of a missing table", "GET", base + "/schema?table=nope");
  await step("data", "GET", base + "/data?table=books&orderBy=id", undefined, { expect: 200 });
  await step("data page", "GET", base + "/data?table=numbers&page=3&limit=5&orderBy=n&orderDir=DESC", undefined, { expect: 200 });
  await step("data limit is raised to one", "GET", base + "/data?table=numbers&limit=0", undefined, { expect: 200 });
  await step("data of a view", "GET", base + "/data?table=book_titles");
  await step("data of a file", "GET", file + "/data?" + at + "&table=books&orderBy=id", undefined, { expect: 200 });
  await step("data without a table", "GET", base + "/data", undefined, { expect: 400 });
  await step("export csv", "GET", base + "/export?table=authors&format=csv", undefined, { expect: 200 });
  await step("export json", "GET", base + "/export?table=books&format=json", undefined, { expect: 200 });

  // Typed queries: the saved row's read-only flag decides, never the file route's.
  const q = (label, id, sql, expect, qs = "") => step(label, "POST", "/api/db/connections/" + id + "/query" + qs, { sql }, { expect });
  await q("select", "{rw}", "SELECT id, title, price, cover, big FROM books ORDER BY id", 200);
  await q("select a file", "file", "SELECT count(*) AS n FROM books", 200, "?" + at);
  await q("update", "{rw}", "UPDATE books SET rating = 1 WHERE id = 3", 200);
  await q("syntax error", "{rw}", "SELEC 1");
  await q("empty sql", "{rw}", "", 400);
  await q("attach is refused", "{rw}", "ATTACH DATABASE '/tmp/x.db' AS x");
  await q("read only refuses a write", "{ro}", "INSERT INTO numbers VALUES (9001, 'x')", 403);
  await q("read only allows a select", "{ro}", "SELECT count(*) AS n FROM numbers", 200);
  await q("read only refuses a pragma write", "{ro}", "PRAGMA user_version = 3");
  await q("a file stays writable", "file", "UPDATE numbers SET label = 'w' WHERE n = 1", 200, "?" + at);
  await q("unknown saved connection", "99999", "SELECT 1", 404);
  await ctx.dbCheck("numbers after the writes", "SELECT n, label FROM numbers WHERE n < 3 ORDER BY n");

  // Changesets and the older write routes on the saved id.
  const cs = (label, id, path, body, expect, qs = "") => step(label, "POST", "/api/db/connections/" + id + "/changeset/" + path + qs, body, { expect });
  await cs("changeset preview", "{rw}", "preview", { table: "books", inserts: [{ title: "Preview" }], updates: [{ key: { id: 1 }, set: { price: 1 } }], deletes: [{ key: { id: 4 } }] }, 200);
  await cs("changeset apply", "{rw}", "apply", { table: "books", inserts: [{ title: "Typed", price: 7.25, in_print: 0 }], updates: [{ key: { id: 2 }, set: { rating: 0.5 } }] }, 200);
  await cs("changeset on a file", "file", "apply", { table: "numbers", inserts: [{ n: 9001, label: "file" }] }, 200, "?" + at);
  await cs("changeset read only", "{ro}", "apply", { table: "numbers", inserts: [{ n: 9002, label: "x" }] }, 403);
  await cs("changeset preview read only", "{ro}", "preview", { table: "numbers", inserts: [{ n: 9002 }] }, 200);
  await ctx.dbCheck("books after the changeset", "SELECT id, title, price, in_print, rating FROM books ORDER BY id");

  // The query log names a saved connection by id and name, a file by its path.
  await step("history of the saved connection", "GET", base + "/history", undefined, { expect: 200 });
  await step("history of the read only connection", "GET", "/api/db/connections/{ro}/history", undefined, { expect: 200 });
  await step("history of the file", "GET", file + "/history?" + at, undefined, { expect: 200 });

  // Test, copy, close and log in.
  await step("test the saved connection", "POST", base + "/test", undefined, { expect: 200 });
  await step("test an unsaved sqlite", "POST", "/api/db/test", { type: "sqlite", connectionConfig: { path: "%FILE%" } }, { expect: 200 });
  await step("test an unsaved sqlite that is missing", "POST", "/api/db/test", { type: "sqlite", connectionConfig: { path: "%DATA%/missing.db" } });
  await step("disconnect", "POST", base + "/disconnect", undefined, { expect: 200 });
  await step("login", "POST", base + "/login", { user: "a", password: "b" });
  await step("duplicate", "POST", base + "/duplicate", undefined, { expect: 201 });
  await step("list", "GET", "/api/db/connections", undefined, { expect: 200 });
  await step("search finds a table", "GET", "/api/db/search?q=book", undefined, { expect: 200 });

  // The file door of a `file` connection, and what a saved row does when its file is odd or gone.
  await step("file without a path", "GET", file + "/tables");
  await step("file with a relative path", "GET", file + "/tables?path=library.sqlite");
  await step("file that is not there", "GET", file + "/tables?path=%DATA%/absent.sqlite");
  await step("file that is a folder", "GET", file + "/tables?path=%DATA%");
  await step("file outside a project truncates a query", "POST", file + "/query?" + at, { sql: "SELECT n FROM numbers ORDER BY n" }, { expect: 200 });
  await step("saved does not truncate a query", "POST", base + "/query", { sql: "SELECT n FROM numbers ORDER BY n" }, { expect: 200 });
  await step("saved runs in WAL", "POST", base + "/query", { sql: "PRAGMA journal_mode" }, { expect: 200 });
  await step("saved enforces foreign keys", "POST", base + "/query", { sql: "PRAGMA foreign_keys" }, { expect: 200 });
  await step("saved foreign key violation", "POST", base + "/query", { sql: "INSERT INTO book_tags VALUES (999, 'x')" });
  await step("saved with a bracket-quoted name", "POST", "/api/db/connections/{ro}/query", { sql: "SELECT [id] FROM [books] WHERE id = 1" }, { expect: 200 });
  await step("saved by name is not a data route", "GET", "/api/db/connections/Library/schema?table=authors", undefined, { expect: 404 });
  await step("saved by a leading integer", "GET", "/api/db/connections/{rw}x/schema?table=authors", undefined, { expect: 200 });
  await step("expression column types", "POST", base + "/query", { sql: "SELECT 'x' AS t, 1 AS i, 1.5 AS f, x'00' AS b, NULL AS n, (SELECT 'y') AS sub" }, { expect: 200 });
  await step("pragma column types", "POST", base + "/query", { sql: "PRAGMA table_info(books)" }, { expect: 200 });
  await step("explain column types", "POST", base + "/query", { sql: "EXPLAIN QUERY PLAN SELECT * FROM books" }, { expect: 200 });
  await step("duplicate column names", "POST", base + "/query", { sql: "SELECT 1 AS a, 2 AS b, 3 AS a" }, { expect: 200 });
  await step("insert returning", "POST", base + "/query", { sql: "INSERT INTO numbers VALUES (7001, 'r') RETURNING n, label" }, { expect: 200 });
  for (const side of sides) {
    writeFileSync(side.data + "/notdb.sqlite", "this is not a database file at all, just text padding to look long enough ".repeat(4));
    writeFileSync(process.env.HOME + "/home-relative.sqlite", "");
  }
  await ctx.connect("notdb", { name: "Not a database", url: "%DATA%/notdb.sqlite" });
  await step("not a database: test", "POST", "/api/db/connections/{notdb}/test");
  await step("not a database: tables", "GET", "/api/db/connections/{notdb}/tables");
  await step("not a database: query", "POST", "/api/db/connections/{notdb}/query", { sql: "SELECT 1" });
  await step("not a database: unsaved test", "POST", "/api/db/test", { type: "sqlite", connectionConfig: { path: "%DATA%/notdb.sqlite" } });
  await ctx.connect("gone", { name: "Gone", url: "%DATA%/gone.sqlite" });
  await step("missing file: test", "POST", "/api/db/connections/{gone}/test");
  await step("missing file: tables", "GET", "/api/db/connections/{gone}/tables");
  await step("missing file: tables cached", "GET", "/api/db/connections/{gone}/tables?cached=1", undefined, { expect: 200 });
  await step("missing file: query", "POST", "/api/db/connections/{gone}/query", { sql: "SELECT 1" });
  await step("missing file: data", "GET", "/api/db/connections/{gone}/data?table=x");
  await step("unsaved test without a path", "POST", "/api/db/test", { type: "sqlite", connectionConfig: {} }, { expect: 400 });
  await step("unsaved test with another type inside", "POST", "/api/db/test", { type: "sqlite", connectionConfig: { type: "postgres", path: "%FILE%" } }, { expect: 400 });
  await step("unsaved test names a missing connection", "POST", "/api/db/test", { type: "sqlite", connectionId: 99999, connectionConfig: { path: "%FILE%" } }, { expect: 404 });
  await step("unsaved test names a saved connection", "POST", "/api/db/test", { type: "sqlite", connectionId: "{rw}", connectionConfig: { path: "%FILE%" } }, { expect: 200 });
  await step("login on a missing connection", "POST", "/api/db/connections/99999/login", { password: "x" }, { expect: 404 });
  await step("login with a bad body", "POST", "/api/db/connections/{rw}/login", { user: 3 }, { expect: 400 });
  await step("disconnect keeps nothing for a file", "POST", base + "/disconnect", { keepLogin: true }, { expect: 200 });
  await step("disconnect a missing connection", "POST", "/api/db/connections/99999/disconnect", undefined, { expect: 404 });
  await step("tilde path saves", "POST", "/api/db/connections", { type: "sqlite", name: "Tilde", connectionConfig: { path: "~/home-relative.sqlite" } }, { expect: 201 });
  await step("tilde path: test by name is not a route", "POST", "/api/db/connections/Tilde/test", undefined, { expect: 404 });

  // The credential stores a connection may never open: refused when saved, and again at every open.
  for (const side of sides) {
    mkdirSync(side.data + "/links", { recursive: true });
    symlinkSync(side.home + "/" + side.file, side.data + "/links/store-link.db");
    linkSync(side.home + "/" + side.file, side.data + "/links/store-hard.db");
    mkdirSync(process.env.HOME + "/.cloudflared", { recursive: true });
    writeFileSync(side.data + "/links/plain.db", "");
  }
  await step("save the PPM database", "POST", "/api/db/connections", { type: "sqlite", name: "Store", connectionConfig: { path: "%STORE%" } });
  await step("save a link to the PPM database", "POST", "/api/db/connections", { type: "sqlite", name: "Link", connectionConfig: { path: "%DATA%/links/store-link.db" } });
  await step("save a hard link to the PPM database", "POST", "/api/db/connections", { type: "sqlite", name: "Hard", connectionConfig: { path: "%DATA%/links/store-hard.db" } });
  await step("save the Cloudflare login", "POST", "/api/db/connections", { type: "sqlite", name: "Cloud", connectionConfig: { path: "%HOME%/.cloudflared/cert.pem" } });
  await step("test the PPM database", "POST", "/api/db/test", { type: "sqlite", connectionConfig: { path: "%STORE%" } });
  await step("open the PPM database as a file", "GET", file + "/tables?path=%STORE%");
  await ctx.connect("swap", { name: "Swapped", url: "%DATA%/links/plain.db" });
  await step("open before the swap", "GET", "/api/db/connections/{swap}/tables", undefined, { expect: 200 });
  for (const side of sides) {
    renameSync(side.data + "/links/plain.db", side.data + "/links/moved.db");
    symlinkSync(side.home + "/" + side.file, side.data + "/links/plain.db");
  }
  await step("open after the swap to a link", "GET", "/api/db/connections/{swap}/tables");
  await step("query after the swap to a link", "POST", "/api/db/connections/{swap}/query", { sql: "SELECT 1" });
  await step("changeset after the swap to a link", "POST", "/api/db/connections/{swap}/changeset/apply", { table: "numbers", inserts: [{ n: 1, label: "x" }] });
  await step("test after the swap to a link", "POST", "/api/db/connections/{swap}/test");
  await step("data after the swap to a link", "GET", "/api/db/connections/{swap}/data?table=numbers");
  await step("a file that is no longer there", "GET", "/api/db/connections/{rw}/tables?cached=1", undefined, { expect: 200 });
  await step("delete the saved connection clears its search rows", "DELETE", "/api/db/connections/{rw}", undefined, { expect: 200 });
  await step("search after delete", "GET", "/api/db/search?q=book", undefined, { expect: 200 });
  await step("tables of a deleted connection", "GET", base + "/tables?cached=1", undefined, { expect: 404 });
}
