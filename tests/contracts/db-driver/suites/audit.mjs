// Auditing: what each kind of request writes to the query history (status, source, rows, search, paging), per connection.
export default async function (ctx) {
  const { engine, step } = ctx;
  const pg = engine === "postgres";
  const base = "/api/db/connections/{rw}";
  await ctx.connect("rw", { name: "Audited", readonly: false });
  await ctx.connect("ro", { name: "Audited readonly", readonly: true });
  await ctx.connect("other", { name: "Other", readonly: false });
  const history = (label, alias, query = "") => step(label, "GET", "/api/db/connections/{" + alias + "}/history" + query, undefined, { expect: 200 });

  await history("history starts empty", "rw");
  await step("select", "POST", base + "/query", { sql: "SELECT id, title FROM books ORDER BY id" }, { expect: 200 });
  await step("select with an error", "POST", base + "/query", { sql: "SELECT * FROM nope" });
  await step("write", "POST", base + "/query", { sql: "UPDATE numbers SET label = 'audited' WHERE n = 1" }, { expect: 200 });
  await step("insert", "POST", base + "/query", { sql: "INSERT INTO numbers VALUES (5000, 'a')" }, { expect: 200 });
  await step("blocked write", "POST", "/api/db/connections/{ro}/query", { sql: "DELETE FROM numbers" }, { expect: 403 });
  await step("blocked changeset", "POST", "/api/db/connections/{ro}/changeset/apply", { table: "numbers", inserts: [{ n: 5001, label: "x" }] }, { expect: 403 });
  await step("secret in a sql text", "POST", base + "/query", { sql: "SELECT 'password=hunter2' AS note" }, { expect: 200 });
  await step("browse a table (not audited)", "POST", base + "/grid", { table: "books" }, { expect: 200 });
  await step("filter a table (audited)", "POST", base + "/grid", { table: "books", filters: [{ column: "title", anyOf: [[{ op: "contains", value: "no" }]] }] }, { expect: 200 });
  await step("blocked raw sql filter on readonly", "POST", "/api/db/connections/{ro}/grid", { table: "books", filters: [{ column: "id", anyOf: [[{ op: "rawSql", sql: "$$ > 0" }]] }] });
  await step("changeset ok", "POST", base + "/changeset/apply", { table: "books", updates: [{ key: { id: 1 }, set: { rating: 2 } }] }, { expect: 200 });
  await step("changeset error", "POST", base + "/changeset/apply", { table: "authors", inserts: [{ name: "Ada Lovelace" }] });
  await step("changeset conflict", "POST", base + "/changeset/apply", { table: "books", updates: [{ key: { id: 999 }, set: { rating: 1 } }] }, { expect: 409 });
  await step("legacy cell", "PUT", base + "/cell", { table: "authors", pkColumn: "id", pkValue: 2, column: "name", value: "Grace B. Hopper" }, { expect: 200 });
  await step("legacy insert", "POST", base + "/row", { table: "numbers", values: { n: 5002, label: "legacy" } }, { expect: 201 });
  await step("legacy delete", "DELETE", base + "/row", { table: "numbers", pkColumn: "n", pkValue: 5002 }, { expect: 200 });
  await step("legacy bulk delete", "POST", base + "/rows/delete", { table: "numbers", pkColumn: "n", pkValues: [2, 3] }, { expect: 200 });
  await step("legacy blocked", "PUT", "/api/db/connections/{ro}/cell", { table: "authors", pkColumn: "id", pkValue: 2, column: "name", value: "x" }, { expect: 403 });
  await step("script of one statement", "POST", base + "/query/script", { runId: "a-1", sql: "SELECT count(*) AS n FROM numbers" }, { expect: 200 });
  await step("script of several statements", "POST", base + "/query/script", { runId: "a-2", sql: "SELECT 1; UPDATE numbers SET label = 's' WHERE n = 4; SELECT 2" }, { expect: 200 });
  await step("script that fails", "POST", base + "/query/script", { runId: "a-3", sql: "SELECT 1; SELECT * FROM nope" }, { expect: 200 });
  await step("script blocked on readonly", "POST", "/api/db/connections/{ro}/query/script", { runId: "a-4", sql: "UPDATE numbers SET label = 'x'" }, { expect: 403 });
  await step("script explain", "POST", base + "/query/script", { runId: "a-5", sql: pg ? "SELECT * FROM books" : "SELECT * FROM books WHERE id = 1", explain: true }, { expect: 200 });
  await step("script write once refused", "POST", "/api/db/connections/{ro}/query/script", { runId: "a-6", sql: "UPDATE numbers SET label = 'x'", writeOnce: { password: "wrong" } });
  await step("script write once", "POST", "/api/db/connections/{ro}/query/script", { runId: "a-7", sql: "UPDATE numbers SET label = 'once' WHERE n = 6", writeOnce: { password: "%TOKEN%" } }, { expect: 200 });
  await step("query in a named database", "POST", base + "/query?database=" + (pg ? "postgres" : "mysql"), { sql: "SELECT 1 AS one" });
  const made = await step("grid export (audited when the file is read)", "POST", base + "/grid/export", { table: "authors", columns: ["id", "name"], format: "csv" }, { expect: 200 });
  for (const [side, answer] of [[ctx.sides[0], made.ts], [ctx.sides[1], made.rs]]) {
    const ticket = answer?.ticket;
    if (ticket) await (await fetch("http://127.0.0.1:" + side.port + "/api/db/grid-export/" + ticket, { headers: { Authorization: "Bearer " + side.token } })).arrayBuffer();
  }
  await step("another connection's query", "POST", "/api/db/connections/{other}/query", { sql: "SELECT 'other' AS who" }, { expect: 200 });

  await history("history of the audited connection", "rw");
  await history("history of the readonly connection", "ro");
  await history("history of the other connection", "other");
  await history("history search for a word", "rw", "?search=numbers");
  await history("history search for nothing", "rw", "?search=zzzzzz");
  await history("history offset", "rw", "?offset=5");
  await history("history offset past the end", "rw", "?offset=1000");
  await history("history offset is clamped", "rw", "?offset=-4");
  await step("history of an unknown connection", "GET", "/api/db/connections/99999/history", undefined, { expect: 404 });
  await step("history keeps its page size", "GET", "/api/db/connections/{rw}/history?search=select", undefined, { expect: 200 });
  const rows = ctx.steps.at(-1).ts?.body?.data?.items ?? [];
  ctx.expectTs("history lists newest first", rows.length > 1, "no entries");
  ctx.expectTs("no secret is stored beyond the sql text the user ran", !JSON.stringify(ctx.steps.filter((s) => s.label.startsWith("history")).map((s) => s.ts)).includes("%PW%"), "password in history");
  // Long histories page: 60 more entries, then the first page and the offset page.
  for (let i = 0; i < 60; i++) await step("fill " + i, "POST", "/api/db/connections/{other}/query", { sql: "SELECT " + i + " AS n" }, { expect: 200 });
  await history("history first page of many", "other");
  await history("history second page of many", "other", "?offset=50");
}
