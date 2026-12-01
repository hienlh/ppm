// SQLite doors at their edges: a file inside a project, ~ paths, where ?database= is judged, a saved connection's
// query timeout, and values of every shape reaching the driver.
export default async function (ctx) {
  const { step } = ctx;
  const root = "/api/db/connections/file";
  const cte = (n) => "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < " + n + ") SELECT x FROM c";
  await ctx.connect("rw", { name: "Library", readonly: false });
  await ctx.connect("ro", { name: "Library read only", readonly: true });
  await step("add the fixture folder as a project", "POST", "/api/projects", { path: "%DATA%", name: "fixtures" }, { expect: 201 });

  // A file named relative to a project: inside it, no row cap; outside a project, a 1000-row cap.
  const inside = (route, extra = "") => root + route + "?project=fixtures&path=library.sqlite" + extra;
  await step("project file tables", "GET", inside("/tables"), undefined, { expect: 200 });
  await step("project file data", "GET", inside("/data", "&table=numbers&limit=2&orderBy=n"), undefined, { expect: 200 });
  await step("project file query is not capped", "POST", inside("/query"), { sql: cte(1500) }, { expect: 200 });
  await step("absolute file query is capped", "POST", root + "/query?path=%FILE%", { sql: cte(1500) }, { expect: 200 });
  await step("saved query is not capped", "POST", "/api/db/connections/{rw}/query", { sql: cte(1500) }, { expect: 200 });
  await step("project file script is not capped", "POST", inside("/query/script"), { runId: "p-1", sql: cte(1500), maxRows: 5000 }, { expect: 200 });
  await step("absolute file script is capped", "POST", root + "/query/script?path=%FILE%", { runId: "p-2", sql: cte(1500), maxRows: 5000 }, { expect: 200 });
  await step("project file write", "POST", inside("/changeset/apply"), { table: "numbers", inserts: [{ n: 9700, label: "project" }] }, { expect: 200 });
  await step("project with a path inside it written absolute", "GET", root + "/tables?project=fixtures&path=%FILE%", undefined, { expect: 200 });
  await step("project file in a subfolder that is missing", "GET", root + "/tables?project=fixtures&path=sub/library.sqlite");
  await step("project file that is missing", "GET", root + "/tables?project=fixtures&path=nope.sqlite");
  await step("project file that is a folder", "GET", root + "/tables?project=fixtures&path=.");
  await step("project file leaving the project", "GET", root + "/tables?project=fixtures&path=../x.sqlite", undefined, { expect: 403 });
  await step("project file with an absolute path elsewhere", "GET", root + "/tables?project=fixtures&path=/etc/hostname", undefined, { expect: 403 });
  await step("unknown project", "GET", root + "/tables?project=nobody&path=library.sqlite", undefined, { expect: 404 });
  await step("project named by spaces", "GET", root + "/tables?project=%20%20&path=library.sqlite");
  await step("project without a path", "GET", root + "/tables?project=fixtures");
  await step("project with a blank path", "GET", root + "/tables?project=fixtures&path=%20");
  await step("project with the PPM folder", "GET", root + "/tables?project=fixtures&path=%STORE%");
  await step("relative path without a project", "GET", root + "/tables?path=library.sqlite", undefined, { expect: 400 });
  await step("dot path without a project", "GET", root + "/tables?path=./library.sqlite", undefined, { expect: 400 });

  // ~ paths: only ~ itself and ~/ or ~\ are the home folder.
  await step("tilde alone is a folder", "GET", root + "/tables?path=~", undefined, { expect: 400 });
  await step("tilde slash file that is missing", "GET", root + "/tables?path=~/library.sqlite");
  await step("tilde backslash file", "GET", root + "/tables?path=~%5Clibrary.sqlite");
  await step("tilde with a user name", "GET", root + "/tables?path=~root/library.sqlite", undefined, { expect: 400 });
  await step("tilde in the middle", "GET", root + "/tables?path=%DATA%/~/library.sqlite");
  await step("tilde leaving home", "GET", root + "/tables?path=~/../library.sqlite");
  await step("tilde to the PPM database", "GET", root + "/tables?path=~/.ppm/ppm.db");
  await step("absolute path with dots", "GET", root + "/tables?path=%DATA%/sub/../library.sqlite");
  await step("absolute path with doubled slashes", "GET", root + "/tables?path=%DATA%//library.sqlite");
  await step("absolute path with spaces around it", "GET", root + "/tables?path=%20%FILE%%20");
  await step("path that is a directory", "GET", root + "/tables?path=%DATA%", undefined, { expect: 400 });
  await step("path of the PPM store", "GET", root + "/tables?path=%STORE%");
  await step("path of the PPM store written with a dot", "GET", root + "/tables?path=%STORE%/.");
  await step("UNC path", "GET", root + "/tables?path=%5C%5Chost%5Cshare%5Ca.db");
  await step("path with a null byte", "GET", root + "/tables?path=%FILE%%00");
  await step("saved connection to a tilde path", "POST", "/api/db/connections", { type: "sqlite", name: "Tilde", connectionConfig: { path: "~/library.sqlite" }, readonly: 0 });
  await step("test an unsaved tilde path", "POST", "/api/db/test", { type: "sqlite", connectionConfig: { path: "~/library.sqlite" } });

  // ?database= is judged before the path on a file, and before everything but the connection on a saved id.
  await step("file with a database, path missing", "GET", root + "/tables?database=x", undefined, { expect: 400 });
  await step("file with an empty database", "GET", root + "/tables?path=%FILE%&database=", undefined, { expect: 400 });
  await step("file with a database, folder path", "GET", root + "/tables?path=%DATA%&database=x", undefined, { expect: 400 });
  await step("file with a database, bad project", "GET", root + "/tables?project=nobody&path=a&database=x", undefined, { expect: 400 });
  for (const [label, method, route, body] of [
    ["tables", "GET", "/tables"],
    ["schema", "GET", "/schema?table=books"],
    ["data", "GET", "/data?table=books"],
    ["export", "GET", "/export?table=books"],
    ["databases", "GET", "/databases"],
    ["objects", "GET", "/objects"],
    ["columns", "GET", "/columns?table=books"],
    ["structure", "GET", "/structure?table=books"],
    ["object sql", "GET", "/object-sql?kind=table&name=books"],
    ["query", "POST", "/query", { sql: "SELECT 1" }],
    ["script", "POST", "/query/script", { sql: "SELECT 1", runId: "d-1" }],
    ["grid", "POST", "/grid", { table: "books" }],
    ["grid count", "POST", "/grid/count", { table: "books" }],
    ["grid values", "POST", "/grid/values", { table: "books", column: "id" }],
    ["changeset preview", "POST", "/changeset/preview", { table: "numbers", inserts: [{ n: 9800, label: "x" }] }],
    ["changeset apply", "POST", "/changeset/apply", { table: "numbers", inserts: [{ n: 9801, label: "x" }] }],
    ["row insert", "POST", "/row", { table: "numbers", values: { n: 9802, label: "x" } }],
    ["grid export", "POST", "/grid/export", { table: "books", columns: ["id"], format: "csv" }],
    ["grid cell", "POST", "/grid/cell", { table: "books", column: "title", key: { id: 1 }, fileName: "t" }],
    ["history", "GET", "/history"],
    ["config", "GET", "/config"],
    ["test", "POST", "/test", {}],
    ["disconnect", "POST", "/disconnect", {}],
  ]) {
    await step("saved " + label + " with a database", method, "/api/db/connections/{rw}" + route + (route.includes("?") ? "&" : "?") + "database=other", body);
    await step("saved " + label + " with an empty database", method, "/api/db/connections/{rw}" + route + (route.includes("?") ? "&" : "?") + "database=", body);
  }
  await step("saved with a database that is the file's name", "GET", "/api/db/connections/{rw}/tables?database=main");
  await step("saved with a bad database name", "GET", "/api/db/connections/{rw}/tables?database=a%00b");
  await step("unknown saved id with a database", "GET", "/api/db/connections/99999/tables?database=x");
  await step("cached tables skip the database check", "GET", "/api/db/connections/{rw}/tables?cached=1&database=x");
  await ctx.dbCheck("rows after the database edge cases", "SELECT count(*) AS n FROM numbers WHERE n >= 9700");

  // A saved SQLite connection keeps no query timeout, whatever the form sends.
  await ctx.connect("timed", { name: "Timed", readonly: false, extra: { queryTimeoutSec: 1 } });
  await step("config of a connection saved with a timeout", "GET", "/api/db/connections/{timed}/config", undefined, { expect: 200 });
  await ctx.connect("badtimed", { name: "Bad timeout", readonly: false, extra: { queryTimeoutSec: "soon" } });
  await step("config of a connection saved with a bad timeout", "GET", "/api/db/connections/{badtimed}/config");
  await step("edit the timeout", "PUT", "/api/db/connections/{timed}", { connectionConfig: { path: "%FILE%", queryTimeoutSec: 2 } });
  await step("config after the edit", "GET", "/api/db/connections/{timed}/config");
  await step("a script that outlasts the timeout", "POST", "/api/db/connections/{timed}/query/script", { runId: "t-1", sql: cte(9000000).replace("SELECT x FROM c", "SELECT count(*) AS n FROM c") }, { expect: 200 });
  await step("a plain query that outlasts the timeout", "POST", "/api/db/connections/{timed}/query", { sql: cte(9000000).replace("SELECT x FROM c", "SELECT count(*) AS n FROM c") }, { expect: 200 });
  await step("the timeout in the file door's query string", "POST", root + "/query/script?path=%FILE%&queryTimeoutSec=1", { runId: "t-2", sql: cte(9000000).replace("SELECT x FROM c", "SELECT count(*) AS n FROM c") }, { expect: 200 });

  // Values of every shape, as filters and as changeset fields.
  const grid = (label, filter) => step(label, "POST", "/api/db/connections/{rw}/grid", { table: "books", filters: [{ column: "title", anyOf: [[filter]] }] });
  await grid("filter eq object", { op: "eq", value: { a: 1 } });
  await grid("filter eq array", { op: "eq", value: [1, 2] });
  await grid("filter eq boolean", { op: "eq", value: true });
  await grid("filter eq nested null", { op: "eq", value: null });
  await grid("filter eq big number", { op: "eq", value: 9007199254740993 });
  await grid("filter eq float", { op: "eq", value: 0.1 });
  await grid("filter eq string that looks like a number", { op: "eq", value: "1" });
  await grid("filter eq binary marker", { op: "eq", value: { $binary: "/wCr", size: 3 } });
  await grid("filter in with objects", { op: "in", values: [{ a: 1 }, "x"] });
  await grid("filter in with booleans", { op: "in", values: [true, false] });
  await grid("filter in with an empty list", { op: "in", values: [] });
  await grid("filter gt with an object", { op: "gt", value: { a: 1 } });
  await grid("filter contains a number", { op: "contains", value: 5 });
  await grid("filter contains an object", { op: "contains", value: { a: 1 } });
  await grid("filter between", { op: "between", from: 1, to: 5 });
  await step("count with an object filter", "POST", "/api/db/connections/{rw}/grid/count", { table: "books", filters: [{ column: "id", anyOf: [[{ op: "eq", value: { a: 1 } }]] }] });
  await step("values with an object filter", "POST", "/api/db/connections/{rw}/grid/values", { table: "books", column: "id", search: { a: 1 } });
  await step("grid export with an object filter", "POST", "/api/db/connections/{rw}/grid/export", { table: "books", columns: ["id"], format: "csv", filters: [{ column: "id", anyOf: [[{ op: "eq", value: [1] }]] }] });
  const apply = (label, inserts) => step(label, "POST", "/api/db/connections/{rw}/changeset/apply", { table: "numbers", inserts });
  await apply("changeset object value", [{ n: 9900, label: { a: [1, { b: null }] } }]);
  await apply("changeset array value", [{ n: 9901, label: [1, "two", null] }]);
  await apply("changeset boolean values", [{ n: 9902, label: true }, { n: 9903, label: false }]);
  await apply("changeset number as text", [{ n: "9904", label: 12 }]);
  await apply("changeset float key", [{ n: 9905.5, label: "f" }]);
  await apply("changeset big number", [{ n: 9007199254740993, label: "big" }]);
  await apply("changeset negative zero", [{ n: -0, label: "z" }]);
  await apply("changeset binary value", [{ n: 9906, label: { $binary: "/wCr", size: 3 } }]);
  await apply("changeset truncated binary", [{ n: 9907, label: { $binary: "/wCr", size: 3, truncated: true } }]);
  await apply("changeset date-looking text", [{ n: 9908, label: "2020-01-02T03:04:05Z" }]);
  await apply("changeset a nested binary marker", [{ n: 9909, label: { x: { $binary: "AA==", size: 1 } } }]);
  await ctx.dbCheck("what the values became", "SELECT n, label, typeof(n) AS tn, typeof(label) AS tl FROM numbers WHERE n >= 9900 OR n = 9007199254740993 OR n = 0 ORDER BY n");
  await step("update with an object key", "POST", "/api/db/connections/{rw}/changeset/apply", { table: "numbers", updates: [{ key: { n: { a: 1 } }, set: { label: "x" } }] });
  await step("update with an object original", "POST", "/api/db/connections/{rw}/changeset/apply", { table: "numbers", updates: [{ key: { n: 9900 }, original: { label: { a: [1, { b: null }] } }, set: { label: "y" } }] });
  await step("legacy cell with an object value", "PUT", "/api/db/connections/{rw}/cell", { table: "numbers", pkColumn: "n", pkValue: 9901, column: "label", value: { z: 1 } });
  await step("legacy cell with an object key", "PUT", "/api/db/connections/{rw}/cell", { table: "numbers", pkColumn: "n", pkValue: { z: 1 }, column: "label", value: "x" });
  await step("legacy row with an object value", "POST", "/api/db/connections/{rw}/row", { table: "numbers", values: { n: 9910, label: { k: "v" } } });
  await step("legacy delete with an array key", "DELETE", "/api/db/connections/{rw}/row", { table: "numbers", pkColumn: "n", pkValue: [1] });
  await step("legacy bulk delete with objects", "POST", "/api/db/connections/{rw}/rows/delete", { table: "numbers", pkColumn: "n", pkValues: [{ a: 1 }, 9910] });
  await ctx.dbCheck("rows after the object values", "SELECT n, label FROM numbers WHERE n >= 9900 ORDER BY n");
  await step("history of the value cases", "GET", "/api/db/connections/{rw}/history?limit=500", undefined, { expect: 200 });
}
