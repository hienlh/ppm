// SQLite twin of query-edit: the NDJSON script runner, the grid, changesets and the older one-row endpoints on a saved SQLite
// connection. Plain /query is already covered by sqlite-saved.
export default async function (ctx) {
  const { step } = ctx;
  const base = "/api/db/connections/{rw}";
  const script = (label, body, expect) => step(label, "POST", base + "/query/script", { runId: "run-" + label.replace(/\W+/g, "-"), ...body }, { expect });
  const grid = (label, body, expect) => step(label, "POST", base + "/grid", { table: "books", ...body }, { expect });
  await ctx.connect("rw", { name: "Read write", readonly: false });
  await ctx.connect("ro", { name: "Read only", readonly: true });

  // The script runner: one NDJSON event per line.
  await script("script statements", { sql: "SELECT 1 AS one; SELECT n FROM numbers WHERE n < 3 ORDER BY n; UPDATE numbers SET label = 'z' WHERE n = 1" }, 200);
  await script("script stops at an error", { sql: "SELECT 1; SELECT * FROM nope; SELECT 2" }, 200);
  await script("script continues on error", { sql: "SELECT 1; SELECT * FROM nope; SELECT 2", continueOnError: true }, 200);
  await script("script row limit", { sql: "SELECT n FROM numbers ORDER BY n", maxRows: 100 }, 200);
  await script("script row limit is brought within bounds", { sql: "SELECT n FROM numbers ORDER BY n", maxRows: 7 }, 200);
  await script("script explain", { sql: "SELECT * FROM books WHERE id = 1", explain: true }, 200);
  await script("script explain refuses several statements", { sql: "SELECT 1; SELECT 2", explain: true });
  await script("script empty", { sql: "   " }, 400);
  await script("script only a comment", { sql: "-- nothing" }, 400);
  await script("script pragma and returning", { sql: "PRAGMA table_info(numbers); INSERT INTO numbers VALUES (8001, 'p') RETURNING n" }, 200);
  await script("script bracket and backtick names", { sql: "SELECT [n] FROM [numbers] WHERE n = 2; SELECT `n` FROM numbers WHERE n = 3" }, 200);
  await script("script comments and quotes", { sql: "SELECT 'a;b' AS t; /* c; */ SELECT \"it's\" AS u -- trailing" }, 200);
  await script("script attach is refused", { sql: "SELECT 1; ATTACH DATABASE ':memory:' AS x" }, 200);
  await script("script duplicate names and blobs", { sql: "SELECT 1 AS a, 2 AS a, x'ff00' AS b, 9007199254740993 AS big" }, 200);
  await step("script bad run id", "POST", base + "/query/script", { sql: "SELECT 1", runId: "bad id!" }, { expect: 400 });
  await step("script no run id", "POST", base + "/query/script", { sql: "SELECT 1" }, { expect: 400 });
  await step("script on readonly", "POST", "/api/db/connections/{ro}/query/script", { sql: "SELECT 1; DELETE FROM numbers", runId: "ro-1" }, { expect: 403 });
  await step("script a read on readonly", "POST", "/api/db/connections/{ro}/query/script", { sql: "SELECT count(*) AS n FROM numbers", runId: "ro-2" }, { expect: 200 });
  await step("script on an unknown connection", "POST", "/api/db/connections/99999/query/script", { sql: "SELECT 1", runId: "x" }, { expect: 404 });
  await step("cancel an unknown run", "POST", base + "/query/cancel", { runId: "nobody" }, { expect: 200 });
  await step("cancel without a run id", "POST", base + "/query/cancel", {}, { expect: 400 });

  // The grid: typed filters, sort, paging, counts and values.
  await grid("grid first page", { limit: 2 }, 200);
  await grid("grid second page", { limit: 2, offset: 2 }, 200);
  await grid("grid sort two columns", { sort: [{ column: "in_print", dir: "DESC" }, { column: "id", dir: "DESC" }] }, 200);
  await grid("grid contains", { filters: [{ column: "title", anyOf: [[{ op: "contains", value: "COMP" }]] }] }, 200);
  await grid("grid contains is ASCII-insensitive only", { filters: [{ column: "name", anyOf: [[{ op: "contains", value: "ÜNÏ" }]] }], table: "authors" }, 200);
  await grid("grid starts and ends", { filters: [{ column: "title", anyOf: [[{ op: "startsWith", value: "n" }], [{ op: "endsWith", value: "s" }]] }] }, 200);
  await grid("grid eq number", { filters: [{ column: "id", anyOf: [[{ op: "eq", value: 3 }]] }] }, 200);
  await grid("grid gt and lt", { filters: [{ column: "price", anyOf: [[{ op: "gt", value: 1 }, { op: "lt", value: 100000000 }]] }] }, 200);
  await grid("grid in list", { filters: [{ column: "id", anyOf: [[{ op: "in", values: [1, 3, null] }]] }] }, 200);
  await grid("grid null and not null", { filters: [{ column: "cover", anyOf: [[{ op: "isNull" }]] }, { column: "price", anyOf: [[{ op: "notNull" }]] }] }, 200);
  await grid("grid empty and not empty", { filters: [{ column: "title", anyOf: [[{ op: "notEmpty" }]] }] }, 200);
  await grid("grid boolean", { filters: [{ column: "in_print", anyOf: [[{ op: "isFalse" }]] }] }, 200);
  await grid("grid boolean true", { filters: [{ column: "in_print", anyOf: [[{ op: "isTrue" }]] }] }, 200);
  await grid("grid date range", { filters: [{ column: "published", anyOf: [[{ op: "dateRange", from: "2020-01-01 00:00:00", to: "2020-02-01 00:00:00", offset: "+00:00" }]] }] }, 200);
  await grid("grid raw sql", { filters: [{ column: "id", anyOf: [[{ op: "rawSql", sql: "$$ > 1" }]] }] });
  await grid("grid any column", { anyColumn: [{ column: "*", anyOf: [[{ op: "contains", value: "ada" }]] }] });
  await grid("grid unknown column", { filters: [{ column: "nope", anyOf: [[{ op: "eq", value: 1 }]] }] }, 400);
  await grid("grid bad operator", { filters: [{ column: "id", anyOf: [[{ op: "nope", value: 1 }]] }] }, 400);
  await grid("grid no table", { table: "" }, 400);
  await grid("grid missing table", { table: "nope" }, 404);
  await step("grid no key table", "POST", base + "/grid", { table: "no_key" }, { expect: 200 });
  await step("grid composite key", "POST", base + "/grid", { table: "book_tags" }, { expect: 200 });
  await step("grid view", "POST", base + "/grid", { table: "book_titles" }, { expect: 200 });
  await step("grid rowid table", "POST", base + "/grid", { table: "numbers", limit: 3 }, { expect: 200 });
  await step("grid limit over the maximum", "POST", base + "/grid", { table: "numbers", limit: 1000000 });
  await step("grid with an injection in a filter value", "POST", base + "/grid", { table: "books", filters: [{ column: "title", anyOf: [[{ op: "eq", value: "x'; DROP TABLE books; --" }]] }] }, { expect: 200 });
  await step("grid count", "POST", base + "/grid/count", { table: "numbers" }, { expect: 200 });
  await step("grid count filtered exact", "POST", base + "/grid/count", { table: "numbers", exact: true, filters: [{ column: "n", anyOf: [[{ op: "le", value: 10 }]] }] }, { expect: 200 });
  await step("grid values", "POST", base + "/grid/values", { table: "books", column: "in_print" }, { expect: 200 });
  await step("grid values searched", "POST", base + "/grid/values", { table: "authors", column: "name", search: "GRACE" }, { expect: 200 });
  await step("grid values unknown column", "POST", base + "/grid/values", { table: "books", column: "nope" }, { expect: 400 });
  await step("grid on readonly is allowed", "POST", "/api/db/connections/{ro}/grid", { table: "books", limit: 1 }, { expect: 200 });

  // Changesets: preview, then apply; inserts get the database's own defaults.
  const cs = (label, path, body, expect) => step(label, "POST", base + "/changeset/" + path, body, { expect });
  await cs("changeset preview", "preview", { table: "books", inserts: [{ title: "Preview" }], updates: [{ key: { id: 1 }, set: { price: 1 } }], deletes: [{ key: { id: 4 } }] }, 200);
  await cs("changeset preview keeps request key order", "preview", { table: "numbers", inserts: [{ n: 9002, label: "x" }] }, 200);
  await cs("changeset apply insert update delete", "apply", { table: "books", inserts: [{ title: "Typed", price: "7.25", published: "2021-05-06 07:08:09", in_print: false, big: 123, rating: 0.5, cover: { $binary: "/wCr", size: 3 } }], updates: [{ key: { id: 1 }, set: { price: 2, title: "Notes 2" } }], deletes: [{ key: { id: 4 } }] }, 200);
  await ctx.dbCheck("rows after typed changeset", "SELECT id, title, price, in_print, big, rating, typeof(cover) AS cover FROM books ORDER BY id");
  await cs("changeset composite key", "apply", { table: "book_tags", inserts: [{ book_id: 2, tag: "c" }], deletes: [{ key: { book_id: 1, tag: "a" } }] }, 200);
  await cs("changeset delete that cascades counts every change", "apply", { table: "books", deletes: [{ key: { id: 3 } }] }, 409);
  await ctx.dbCheck("book_tags after the cascade", "SELECT book_id, tag FROM book_tags ORDER BY book_id, tag");
  await cs("changeset empty", "apply", { table: "books" });
  await cs("changeset no table", "apply", { inserts: [{ a: 1 }] }, 400);
  await cs("changeset update with no set", "apply", { table: "books", updates: [{ key: { id: 1 }, set: {} }] }, 400);
  await cs("changeset unknown column", "apply", { table: "books", inserts: [{ nope: 1 }] });
  await cs("changeset unknown table", "apply", { table: "nope", inserts: [{ a: 1 }] }, 404);
  await cs("changeset not json", "apply", undefined, 400);
  await cs("changeset update of a missing row", "apply", { table: "books", updates: [{ key: { id: 4242 }, set: { price: 1 } }] });
  await cs("changeset violates a key", "apply", { table: "authors", inserts: [{ name: "Ada Lovelace" }] });
  await cs("changeset rolls everything back", "apply", { table: "numbers", inserts: [{ n: 9100, label: "a" }, { n: 9100, label: "dup" }] });
  await ctx.dbCheck("numbers after the rollback", "SELECT count(*) AS n FROM numbers WHERE n >= 9100");
  await step("changeset on readonly", "POST", "/api/db/connections/{ro}/changeset/apply", { table: "numbers", inserts: [{ n: 9001, label: "x" }] }, { expect: 403 });
  await step("changeset preview on readonly", "POST", "/api/db/connections/{ro}/changeset/preview", { table: "numbers", inserts: [{ n: 9001, label: "x" }] }, { expect: 200 });

  // The older one-row endpoints run as changesets.
  const legacy = (label, method, path, body, expect) => step(label, method, base + path, body, { expect });
  await legacy("legacy update cell", "PUT", "/cell", { table: "authors", pkColumn: "id", pkValue: 1, column: "name", value: "Ada L." }, 200);
  await legacy("legacy update cell by key", "PUT", "/cell", { table: "book_tags", key: { book_id: 2, tag: "c" }, column: "tag", value: "d" }, 200);
  await legacy("legacy update missing row", "PUT", "/cell", { table: "authors", pkColumn: "id", pkValue: 999, column: "name", value: "x" }, 409);
  await legacy("legacy update missing fields", "PUT", "/cell", { table: "authors" }, 400);
  await legacy("legacy insert row", "POST", "/row", { table: "numbers", values: { n: 9001, label: "added" } }, 201);
  await legacy("legacy insert row without values", "POST", "/row", { table: "numbers", values: {} }, 400);
  await legacy("legacy insert violates a key", "POST", "/row", { table: "numbers", values: { n: 9001, label: "again" } });
  await legacy("legacy delete row", "DELETE", "/row", { table: "numbers", pkColumn: "n", pkValue: 9001 }, 200);
  await legacy("legacy delete missing row", "DELETE", "/row", { table: "numbers", pkColumn: "n", pkValue: 9001 }, 409);
  await legacy("legacy bulk delete", "POST", "/rows/delete", { table: "numbers", pkColumn: "n", pkValues: [1, 2, 3] }, 200);
  await legacy("legacy bulk delete by keys", "POST", "/rows/delete", { table: "numbers", keys: [{ n: 4 }, { n: 5 }] }, 200);
  await legacy("legacy bulk delete without ids", "POST", "/rows/delete", { table: "numbers" }, 400);
  await step("legacy write on readonly", "PUT", "/api/db/connections/{ro}/cell", { table: "authors", pkColumn: "id", pkValue: 1, column: "name", value: "x" }, { expect: 403 });
  await ctx.dbCheck("numbers after legacy writes", "SELECT count(*) AS n, min(n) AS lo FROM numbers");
  await ctx.dbCheck("authors after legacy writes", "SELECT id, name FROM authors ORDER BY id");
  await step("history after the edits", "GET", base + "/history?limit=500", undefined, { expect: 200 });
}
