// SQLite's catalog reads: databases, objects, columns, structure and object-sql, on a saved connection and on the file door.
export default async function (ctx) {
  const { step } = ctx;
  const base = "/api/db/connections/{rw}";
  const file = "/api/db/connections/file";
  const at = "path=%FILE%";
  await ctx.connect("rw", { name: "Catalog", readonly: false });
  await ctx.connect("ro", { name: "Catalog read only", readonly: true });
  const ddl = (label, sql) => step(label, "POST", base + "/query", { sql }, { expect: 200 });

  // Shapes the seed has no table for: generated columns, STRICT, WITHOUT ROWID, a collation, AUTOINCREMENT, partial and expression indexes.
  await ddl("create strict table", "CREATE TABLE strict_t (id INTEGER PRIMARY KEY AUTOINCREMENT, n INT NOT NULL, label TEXT COLLATE NOCASE DEFAULT 'x') STRICT");
  await ddl("create without rowid", "CREATE TABLE wr (a TEXT, b INTEGER, PRIMARY KEY (a, b)) WITHOUT ROWID");
  await ddl("create generated", "CREATE TABLE gen (a INTEGER, b INTEGER, c INTEGER GENERATED ALWAYS AS (a + b) VIRTUAL, d AS (a * 2) STORED, CONSTRAINT positive CHECK (a > 0), CHECK (b >= 0))");
  await ddl("create shadowed rowid", "CREATE TABLE shadow (rowid TEXT, v INTEGER)");
  await ddl("create indexes", "CREATE UNIQUE INDEX gen_ab ON gen (a, b DESC); CREATE INDEX gen_expr ON gen (lower(a), b) WHERE a > 1");
  await ddl("create a child with an implicit parent key", "CREATE TABLE child (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors, book_id INTEGER, FOREIGN KEY (book_id) REFERENCES Books(id) ON DELETE SET NULL ON UPDATE CASCADE)");
  await ddl("create a trigger", "CREATE TRIGGER child_ins AFTER INSERT ON child BEGIN SELECT 1; END");
  await ddl("create a view of a view", "CREATE VIEW titles_only AS SELECT title FROM book_titles");

  await step("databases", "GET", base + "/databases", undefined, { expect: 200 });
  await step("databases of a file", "GET", file + "/databases?" + at, undefined, { expect: 200 });
  await step("objects", "GET", base + "/objects", undefined, { expect: 200 });
  await step("objects of a file", "GET", file + "/objects?" + at, undefined, { expect: 200 });
  await step("objects on a read only connection", "GET", "/api/db/connections/{ro}/objects", undefined, { expect: 200 });
  await step("columns", "GET", base + "/columns", undefined, { expect: 200 });
  await step("columns of a file", "GET", file + "/columns?" + at, undefined, { expect: 200 });

  for (const table of ["authors", "books", "book_tags", "numbers", "no_key", "book_titles", "strict_t", "wr", "gen", "shadow", "child", "titles_only", "BOOKS"]) {
    await step("structure " + table, "GET", base + "/structure?table=" + table, undefined, { expect: 200 });
  }
  await step("structure of a file", "GET", file + "/structure?" + at + "&table=books", undefined, { expect: 200 });
  await step("structure without a table", "GET", base + "/structure", undefined, { expect: 400 });
  await step("structure of a missing table", "GET", base + "/structure?table=nope", undefined, { expect: 404 });
  await step("structure of a missing table with a schema", "GET", base + "/structure?table=nope&schema=main", undefined, { expect: 404 });
  await step("structure of a sqlite internal table", "GET", base + "/structure?table=sqlite_sequence");

  for (const [kind, name] of [["table", "books"], ["table", "gen"], ["view", "book_titles"], ["table", "book_titles"], ["view", "books"], ["matview", "books"], ["trigger", "books_touch"], ["trigger", "child_ins"], ["table", "no_key"], ["table", "strict_t"]]) {
    await step("object-sql " + kind + " " + name, "GET", base + "/object-sql?kind=" + kind + "&name=" + name, undefined, { expect: 200 });
  }
  await step("object-sql of a file", "GET", file + "/object-sql?" + at + "&kind=table&name=books", undefined, { expect: 200 });
  await step("object-sql of a missing table", "GET", base + "/object-sql?kind=table&name=nope", undefined, { expect: 404 });
  await step("object-sql of a missing table with a schema", "GET", base + "/object-sql?kind=table&name=nope&schema=main", undefined, { expect: 404 });
  await step("object-sql of a function", "GET", base + "/object-sql?kind=function&name=f", undefined, { expect: 404 });
  await step("object-sql without a kind", "GET", base + "/object-sql?name=books", undefined, { expect: 400 });
  await step("object-sql with an unknown kind", "GET", base + "/object-sql?kind=thing&name=books", undefined, { expect: 400 });
  await step("object-sql without a name", "GET", base + "/object-sql?kind=table", undefined, { expect: 400 });
  await step("catalog on an unknown connection", "GET", "/api/db/connections/99999/objects", undefined, { expect: 404 });
}
