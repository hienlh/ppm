// A SQLite file named by the request (/connections/file/...?path=), served by the same data routes as a saved connection.
// Access is separate: there is no saved row, so no read-only flag, no write once and no saved id in the history.
export default async function (ctx) {
  const { step, sides } = ctx;
  const root = "/api/db/connections/file";
  const at = "path=%FILE%";
  const to = (route, extra = "") => root + route + "?" + at + extra;
  const post = (label, route, body, expect, extra = "") => step(label, "POST", to(route, extra), body, { expect });
  await ctx.connect("rw", { name: "Library", readonly: false });
  await ctx.connect("ro", { name: "Library read only", readonly: true });

  // Reads.
  await step("file tables", "GET", to("/tables"), undefined, { expect: 200 });
  await step("file schema", "GET", to("/schema", "&table=books"), undefined, { expect: 200 });
  await step("file data", "GET", to("/data", "&table=numbers&limit=3&orderBy=n"), undefined, { expect: 200 });
  await step("file databases", "GET", to("/databases"));
  await step("file objects", "GET", to("/objects"));
  await step("file columns", "GET", to("/columns", "&table=books"));
  await step("file structure", "GET", to("/structure", "&table=books"));
  await step("file object sql", "GET", to("/object-sql", "&kind=table&name=books"));
  await step("file with a database parameter", "GET", to("/tables", "&database=other"), undefined, { expect: 400 });
  await step("file without a path", "GET", root + "/tables", undefined);
  await step("file that is missing", "GET", root + "/tables?path=/nonexistent/none.db");

  // Typed grid.
  await post("file grid", "/grid", { table: "books", limit: 2, sort: [{ column: "id", dir: "DESC" }] }, 200);
  await post("file grid filtered", "/grid", { table: "books", filters: [{ column: "title", anyOf: [[{ op: "contains", value: "no" }]] }] }, 200);
  await post("file grid no key table", "/grid", { table: "no_key" }, 200);
  await post("file grid count", "/grid/count", { table: "numbers" }, 200);
  await post("file grid values", "/grid/values", { table: "books", column: "in_print" }, 200);
  await post("file grid missing table", "/grid", { table: "nope" }, 404);

  // Scripts.
  await post("file script", "/query/script", { runId: "f-1", sql: "SELECT 1 AS one; SELECT n FROM numbers WHERE n < 3 ORDER BY n; UPDATE numbers SET label = 'file' WHERE n = 1" }, 200);
  await post("file script error", "/query/script", { runId: "f-2", sql: "SELECT 1; SELECT * FROM nope" }, 200);
  await post("file script explain", "/query/script", { runId: "f-3", sql: "SELECT * FROM books WHERE id = 1", explain: true }, 200);
  await post("file script write once is not offered", "/query/script", { runId: "f-4", sql: "UPDATE numbers SET label = 'x' WHERE n = 2", writeOnce: { password: "%TOKEN%" } });
  await post("file script without a run id", "/query/script", { sql: "SELECT 1" }, 400);
  await post("file cancel", "/query/cancel", { runId: "f-1" }, 200);
  await post("file query", "/query", { sql: "SELECT count(*) AS n FROM numbers" }, 200);
  await post("file query attach is refused", "/query", { sql: "ATTACH DATABASE ':memory:' AS x" });

  // Writes.
  await post("file changeset preview", "/changeset/preview", { table: "numbers", inserts: [{ n: 9500, label: "p" }] }, 200);
  await post("file changeset apply", "/changeset/apply", { table: "numbers", inserts: [{ n: 9501, label: "a" }], updates: [{ key: { n: 1 }, set: { label: "u" } }] }, 200);
  await post("file changeset violates a key", "/changeset/apply", { table: "authors", inserts: [{ name: "Ada Lovelace" }] });
  await post("file changeset deletes", "/changeset/apply", { table: "numbers", deletes: [{ key: { n: 9501 } }] }, 200);
  await step("file legacy cell", "PUT", to("/cell"), { table: "authors", pkColumn: "id", pkValue: 1, column: "name", value: "Ada F." }, { expect: 200 });
  await post("file legacy insert", "/row", { table: "numbers", values: { n: 9502, label: "row" } }, 201);
  await step("file legacy delete", "DELETE", to("/row"), { table: "numbers", pkColumn: "n", pkValue: 9502 }, { expect: 200 });
  await post("file legacy bulk delete", "/rows/delete", { table: "numbers", pkColumn: "n", pkValues: [3, 4] }, 200);
  await ctx.dbCheck("numbers after the file writes", "SELECT count(*) AS n, min(n) AS lo FROM numbers");
  await ctx.dbCheck("authors after the file writes", "SELECT id, name FROM authors ORDER BY id");

  // Export, then the file with its ticket, and one cell.
  await step("file one-click export", "GET", to("/export", "&table=authors&format=csv"), undefined, { expect: 200 });
  const made = await post("file grid export", "/grid/export", { table: "authors", columns: ["id", "name"], format: "csv" }, 200);
  const downloads = await Promise.all(sides.map(async (side, index) => {
    const ticket = [made.ts, made.rs][index]?.ticket;
    if (!ticket) return { status: 0 };
    const response = await fetch("http://127.0.0.1:" + side.port + "/api/db/grid-export/" + ticket, { headers: { Authorization: "Bearer " + side.token } });
    return { status: response.status, text: (await response.text()).replaceAll(side.database, "<db>") };
  }));
  ctx.record("file export download", { download: "file" }, downloads[0], downloads[1]);
  await post("file grid export unknown column", "/grid/export", { table: "authors", columns: ["nope"], format: "csv" }, 400);
  await post("file grid cell", "/grid/cell", { table: "books", column: "title", key: { id: 2 }, fileName: "t.txt" }, 200);
  await post("file grid cell missing row", "/grid/cell", { table: "books", column: "title", key: { id: 4242 }, fileName: "t.txt" }, 404);

  // Access: the file door never inherits a saved connection's flag, and refuses stores that hold credentials.
  await step("history of a file door", "GET", to("/history"));
  await step("saved read-only still refuses writes", "POST", "/api/db/connections/{ro}/changeset/apply", { table: "numbers", inserts: [{ n: 9600, label: "x" }] }, { expect: 403 });
  await step("saved history holds no file door entries", "GET", "/api/db/connections/{rw}/history?limit=50", undefined, { expect: 200 });
  await step("file door on the PPM database", "GET", root + "/tables?path=~/.ppm/ppm.db");
  await step("file door on a credential store", "GET", root + "/tables?path=~/.cloudflared/cert.pem");
  await step("file door on a directory", "GET", root + "/tables?path=/tmp");
}
