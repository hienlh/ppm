// Rollback: what a failed save, a failed batch, a stopped script and a refused write leave behind. After every
// failure the rows are read straight from each side's own database, so a half-applied change cannot hide behind a status.
export default async function (ctx) {
  const { engine, step } = ctx;
  const pg = engine === "postgres";
  const base = "/api/db/connections/{rw}";
  const apply = (label, body, expect) => step(label, "POST", base + "/changeset/apply", body, { expect });
  const books = () => ctx.dbCheck("books", "SELECT id, author_id, title, price FROM books ORDER BY id");
  const authors = () => ctx.dbCheck("authors", "SELECT id, name FROM authors ORDER BY id");
  await ctx.connect("rw", { name: "Read write", readonly: false });
  await ctx.connect("ro", { name: "Read only", readonly: true });
  const before = await books();

  // A later statement fails: the earlier ones in the same changeset must not stay.
  await apply("unique violation after a good insert", { table: "authors", inserts: [{ name: "Fresh One" }, { name: "Ada Lovelace" }] });
  await authors();
  await apply("check violation after a good update", { table: "books", updates: [{ key: { id: 1 }, set: { title: "Changed" } }, { key: { id: 2 }, set: { price: -5 } }] });
  await books();
  await apply("foreign key violation after a good insert", { table: "books", inserts: [{ title: "Fine" }, { title: "Lost", author_id: 999 }] });
  await books();
  await apply("delete blocked by a reference, after a good delete", { table: "authors", deletes: [{ key: { id: 3 } }, { key: { id: 1 } }] });
  await authors();
  await apply("not null violation", { table: "books", inserts: [{ title: "Fine too" }, { author_id: 1 }] });
  await books();
  await apply("update of a missing row rolls everything back", { table: "books", inserts: [{ title: "Ghost insert" }], updates: [{ key: { id: 999 }, set: { title: "x" } }] }, 409);
  await books();
  await apply("stale original value is refused", { table: "books", inserts: [{ title: "Stale insert" }], updates: [{ key: { id: 1 }, original: { title: "not the title" }, set: { title: "Stomped" } }] }, 409);
  await books();
  await apply("delete of a missing row", { table: "books", deletes: [{ key: { id: 4 } }, { key: { id: 999 } }] }, 409);
  await books();
  await apply("a bad value type", { table: "books", inserts: [{ title: "Fine three" }, { title: "Bad", price: "not a number" }] });
  await books();
  await apply("a value too long for its column", { table: "books", inserts: [{ title: "x".repeat(81) }] });
  await books();
  await apply("a failure on an unknown column in the second change", { table: "books", inserts: [{ title: "One" }], updates: [{ key: { id: 1 }, set: { nope: 1 } }] });
  await books();

  const after = await books();
  // SQLite accepts text in a number column and a title of any length, so those saves are not failures there.
  if (engine !== "sqlite") ctx.expectTs("failed saves left every book as it was", JSON.stringify(after) === JSON.stringify(before), "books changed: " + JSON.stringify(after));

  await apply("the same delete key twice is one delete", { table: "books", deletes: [{ key: { id: 4 } }, { key: { id: 4 } }] }, 200);
  await books();

  // Cascades: the preview names the referencing rows, and an unticked cascade is not run.
  await step("preview shows what a delete reaches", "POST", base + "/changeset/preview", { table: "books", deletes: [{ key: { id: 1 } }] }, { expect: 200 });
  // SQLite counts the rows a cascade removed too, so the one-row delete reports two changes and is refused.
  await apply("delete cascades inside the database", { table: "books", deletes: [{ key: { id: 3 } }] }, engine === "sqlite" ? 409 : 200);
  await ctx.dbCheck("book_tags after a cascading delete", "SELECT book_id, tag FROM book_tags ORDER BY book_id, tag");
  await apply("ticked cascade for a table the database does not cascade", { table: "authors", deletes: [{ key: { id: 2 } }], cascade: [{ table: "books" }] });
  await ctx.dbCheck("books after a ticked cascade", "SELECT id, author_id FROM books ORDER BY id");
  await ctx.dbCheck("authors after a ticked cascade", "SELECT id FROM authors ORDER BY id");

  // Batches: all rows or none.
  await step("bulk delete with one missing row", "POST", base + "/rows/delete", { table: "numbers", pkColumn: "n", pkValues: [10, 11, 999999] }, { expect: 409 });
  await ctx.dbCheck("numbers after the failed bulk delete", "SELECT count(*) AS n FROM numbers");
  await step("bulk delete of referenced rows", "POST", base + "/rows/delete", { table: "authors", pkColumn: "id", pkValues: [3, 1] });
  await authors();
  await step("legacy update to a duplicate", "PUT", base + "/cell", { table: "authors", pkColumn: "id", pkValue: 3, column: "name", value: "Ada Lovelace" });
  await authors();
  await step("legacy insert that violates a key", "POST", base + "/row", { table: "numbers", values: { n: 12, label: "dup" } });
  await ctx.dbCheck("numbers after the failed insert", "SELECT count(*) AS n FROM numbers");

  // Scripts run statement by statement on one session; what they leave depends on the transaction the script opens.
  await step("script: error stops the run, earlier writes stay (autocommit)", "POST", base + "/query/script",
    { runId: "rb-1", sql: "UPDATE numbers SET label = 'kept' WHERE n = 20; SELECT * FROM nope; UPDATE numbers SET label = 'never' WHERE n = 21" }, { expect: 200 });
  await ctx.dbCheck("numbers after the stopped script", "SELECT n, label FROM numbers WHERE n IN (20, 21) ORDER BY n");
  await step("script: explicit rollback", "POST", base + "/query/script",
    { runId: "rb-2", sql: "BEGIN; UPDATE numbers SET label = 'temp' WHERE n = 22; ROLLBACK; SELECT label FROM numbers WHERE n = 22" }, { expect: 200 });
  await ctx.dbCheck("numbers after the rollback", "SELECT n, label FROM numbers WHERE n = 22");
  await step("script: commit", "POST", base + "/query/script",
    { runId: "rb-3", sql: "BEGIN; UPDATE numbers SET label = 'committed' WHERE n = 23; COMMIT" }, { expect: 200 });
  await ctx.dbCheck("numbers after the commit", "SELECT n, label FROM numbers WHERE n = 23");
  await step("script: transaction left open is rolled back with a message", "POST", base + "/query/script",
    { runId: "rb-4", sql: "BEGIN; UPDATE numbers SET label = 'open' WHERE n = 24" }, { expect: 200 });
  await ctx.dbCheck("numbers after the open transaction", "SELECT n, label FROM numbers WHERE n = 24");
  await step("script: failed statement inside a transaction", "POST", base + "/query/script",
    { runId: "rb-5", continueOnError: true, sql: "BEGIN; UPDATE numbers SET label = 'half' WHERE n = 25; SELECT * FROM nope; COMMIT" }, { expect: 200 });
  await ctx.dbCheck("numbers after the failed transaction", "SELECT n, label FROM numbers WHERE n = 25");
  await step("script: a session setting does not leak into the next run", "POST", base + "/query/script",
    { runId: "rb-6", sql: pg ? "SET search_path TO extra; SELECT current_schema()" : "SET @leak = 5; SELECT @leak" }, { expect: 200 });
  await step("script: the next run starts clean", "POST", base + "/query/script",
    { runId: "rb-7", sql: pg ? "SELECT current_schema()" : "SELECT @leak" }, { expect: 200 });
  if (pg) {
    await step("script: DDL is transactional", "POST", base + "/query/script",
      { runId: "rb-8", sql: "BEGIN; CREATE TABLE temp_t (a int); ROLLBACK; SELECT to_regclass('temp_t') AS gone" }, { expect: 200 });
  } else {
    await step("script: DDL commits implicitly", "POST", base + "/query/script",
      { runId: "rb-8", sql: "START TRANSACTION; CREATE TABLE temp_t (a int); ROLLBACK; SELECT count(*) AS present FROM information_schema.tables WHERE table_schema = database() AND table_name = 'temp_t'" }, { expect: 200 });
  }

  // Refusals leave nothing behind and say so.
  await step("readonly refuses a changeset", "POST", "/api/db/connections/{ro}/changeset/apply", { table: "numbers", deletes: [{ key: { n: 30 } }] }, { expect: 403 });
  await step("readonly refuses a script write", "POST", "/api/db/connections/{ro}/query/script", { runId: "rb-ro", sql: "DELETE FROM numbers WHERE n = 30" }, { expect: 403 });
  await step("readonly refuses a row delete", "DELETE", "/api/db/connections/{ro}/row", { table: "numbers", pkColumn: "n", pkValue: 30 }, { expect: 403 });
  await step("write once with the wrong password", "POST", "/api/db/connections/{ro}/query/script", { runId: "rb-w1", sql: "UPDATE numbers SET label = 'once' WHERE n = 30", writeOnce: { password: "wrong" } });
  await ctx.dbCheck("numbers after the refused writes", "SELECT n, label FROM numbers WHERE n = 30");
  await step("write once with the right password", "POST", "/api/db/connections/{ro}/query/script", { runId: "rb-w2", sql: "UPDATE numbers SET label = 'once' WHERE n = 30", writeOnce: { password: "%TOKEN%" } }, { expect: 200 });
  await ctx.dbCheck("numbers after the write once", "SELECT n, label FROM numbers WHERE n = 30");
  await step("the connection is still readonly afterwards", "POST", "/api/db/connections/{ro}/query/script", { runId: "rb-w3", sql: "UPDATE numbers SET label = 'twice' WHERE n = 30" }, { expect: 403 });
  await step("a read-only transaction on the server side", "POST", base + "/query/script",
    { runId: "rb-9", sql: pg ? "BEGIN READ ONLY; UPDATE numbers SET label = 'ro' WHERE n = 31; ROLLBACK" : "START TRANSACTION READ ONLY; UPDATE numbers SET label = 'ro' WHERE n = 31; ROLLBACK" }, { expect: 200 });
  await ctx.dbCheck("numbers after the read-only transaction", "SELECT n, label FROM numbers WHERE n = 31");
}
