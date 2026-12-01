// Introspection: databases, objects, columns, structure, object SQL, schema, paged data, table cache, search.
export default async function (ctx) {
  const { engine, step } = ctx;
  const pg = engine === "postgres";
  const base = "/api/db/connections/{main}";
  await ctx.connect("main", { name: "Introspect", readonly: true });

  await step("databases", "GET", base + "/databases", undefined, { expect: 200 });
  await step("objects", "GET", base + "/objects", undefined, { expect: 200 });
  await step("columns", "GET", base + "/columns", undefined, { expect: 200 });
  await step("tables live", "GET", base + "/tables", undefined, { expect: 200 });
  await step("tables cached", "GET", base + "/tables?cached=1", undefined, { expect: 200 });
  await step("search finds a table", "GET", "/api/db/search?q=book", undefined, { expect: 200 });
  await step("search finds nothing", "GET", "/api/db/search?q=zzzzzz", undefined, { expect: 200 });
  await step("search empty", "GET", "/api/db/search", undefined, { expect: 200 });

  for (const table of ["authors", "books", "book_tags", "numbers", "no_key", "book_titles"]) {
    await step("structure " + table, "GET", base + "/structure?table=" + table, undefined, { expect: 200 });
    await step("schema " + table, "GET", base + "/schema?table=" + table, undefined, { expect: 200 });
  }
  await step("structure of a missing table", "GET", base + "/structure?table=nope", undefined, { expect: 404 });
  await step("structure without table", "GET", base + "/structure", undefined, { expect: 400 });
  await step("schema of a missing table", "GET", base + "/schema?table=nope");
  await step("schema without table", "GET", base + "/schema", undefined, { expect: 400 });
  if (pg) {
    await step("structure in another schema", "GET", base + "/structure?table=notes&schema=extra", undefined, { expect: 200 });
    await step("schema in another schema", "GET", base + "/schema?table=notes&schema=extra", undefined, { expect: 200 });
    await step("data in another schema", "GET", base + "/data?table=notes&schema=extra", undefined, { expect: 200 });
    await step("structure in a missing schema", "GET", base + "/structure?table=notes&schema=nope");
    await step("structure of a materialised view", "GET", base + "/structure?table=author_counts", undefined);
  }

  await step("data first page", "GET", base + "/data?table=books&page=1&limit=2&orderBy=id&orderDir=ASC", undefined, { expect: 200 });
  await step("data second page", "GET", base + "/data?table=books&page=2&limit=2&orderBy=id&orderDir=ASC", undefined, { expect: 200 });
  await step("data descending", "GET", base + "/data?table=books&limit=3&orderBy=id&orderDir=DESC", undefined, { expect: 200 });
  await step("data every type", "GET", base + "/data?table=authors&orderBy=id", undefined, { expect: 200 });
  await step("data limit is raised to one", "GET", base + "/data?table=numbers&limit=0", undefined, { expect: 200 });
  await step("data limit is capped", "GET", base + "/data?table=numbers&limit=100000", undefined, { expect: 200 });
  await step("data of a view", "GET", base + "/data?table=book_titles&orderBy=id", undefined, { expect: 200 });
  await step("data of a table with no key", "GET", base + "/data?table=no_key", undefined, { expect: 200 });
  await step("data order by an unknown column", "GET", base + "/data?table=books&orderBy=nope");
  await step("data order by an injection", "GET", base + "/data?table=books&orderBy=id%3B%20DROP%20TABLE%20books");
  await step("data of a missing table", "GET", base + "/data?table=nope");
  await step("data without table", "GET", base + "/data", undefined, { expect: 400 });
  await step("data of an unknown connection", "GET", "/api/db/connections/99999/data?table=books", undefined, { expect: 404 });
  await step("unsafe table name", "GET", base + "/data?table=" + encodeURIComponent('books"; select 1; --'));

  const sql = (label, query) => step(label, "GET", base + "/object-sql?" + query);
  await sql("object-sql table", "kind=table&name=books");
  await sql("object-sql table with composite key", "kind=table&name=book_tags");
  await sql("object-sql view", "kind=view&name=book_titles");
  await sql("object-sql table asked as a view", "kind=view&name=books");
  await sql("object-sql function", "kind=function&name=add_one" + (pg ? "&args=integer" : ""));
  await sql("object-sql trigger", "kind=trigger&name=books_touch&table=books");
  await sql("object-sql missing", "kind=table&name=nope");
  await sql("object-sql bad kind", "kind=index&name=books");
  await sql("object-sql without name", "kind=table");
  if (pg) {
    await sql("object-sql matview", "kind=matview&name=author_counts");
    await sql("object-sql sequence", "kind=sequence&name=order_seq");
    await sql("object-sql function without args", "kind=function&name=add_one");
  } else {
    await sql("object-sql procedure", "kind=procedure&name=list_authors");
  }

  await step("databases of an unknown connection", "GET", "/api/db/connections/99999/databases", undefined, { expect: 404 });
  await step("objects in another database", "GET", base + "/objects?database=" + (pg ? "postgres" : "mysql"));
  await step("objects in a missing database", "GET", base + "/objects?database=nope_nope");
  await step("columns again", "GET", base + "/columns", undefined, { expect: 200 });

  // A server connection (no database in the URL, several databases allowed) reaches other databases by ?database=.
  await ctx.connect("server", { name: "Server", readonly: true, url: "%URLSERVER%", extra: { singleDatabase: false, allowedDatabases: ["%DB%"] } });
  const srv = "/api/db/connections/{server}";
  await step("server: databases listed", "GET", srv + "/databases");
  await step("server: objects of the allowed database", "GET", srv + "/objects?database=%DB%");
  await step("server: objects of a database not on the list", "GET", srv + "/objects?database=" + (pg ? "postgres" : "mysql"));
  await step("server: tables of the allowed database", "GET", srv + "/tables?database=%DB%");
  await step("server: structure in the allowed database", "GET", srv + "/structure?table=books&database=%DB%");
  await step("server: data in the allowed database", "GET", srv + "/data?table=authors&database=%DB%");
  await step("server: query in the allowed database", "POST", srv + "/query?database=%DB%", { sql: "SELECT count(*) AS n FROM authors" });
  await step("server: grid in the allowed database", "POST", srv + "/grid?database=%DB%", { table: "authors" });
  await step("server: query without a database", "POST", srv + "/query", { sql: "SELECT 1 AS one" });
  await step("server: a database name with a quote", "GET", srv + "/objects?database=" + encodeURIComponent('x"y'));
}
