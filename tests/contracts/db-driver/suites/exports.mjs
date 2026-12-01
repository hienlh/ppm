// Exports: the one-click CSV/JSON download and the grid export in every format, each fetched through its one-use ticket.
export default async function (ctx) {
  const { engine, step, sides } = ctx;
  const base = "/api/db/connections/{main}";
  await ctx.connect("main", { name: "Exports", readonly: true });

  await step("export csv", "GET", base + "/export?table=books&format=csv", undefined, { expect: 200 });
  await step("export json", "GET", base + "/export?table=books&format=json", undefined, { expect: 200 });
  await step("export default format", "GET", base + "/export?table=authors", undefined, { expect: 200 });
  await step("export limit", "GET", base + "/export?table=numbers&format=csv&limit=3", undefined, { expect: 200 });
  await step("export limit above the cap", "GET", base + "/export?table=numbers&format=json&limit=99999", undefined, { expect: 200 });
  await step("export a view", "GET", base + "/export?table=book_titles&format=csv", undefined, { expect: 200 });
  await step("export without table", "GET", base + "/export", undefined, { expect: 400 });
  await step("export a missing table", "GET", base + "/export?table=nope");
  await step("export on an unknown connection", "GET", "/api/db/connections/99999/export?table=books", undefined, { expect: 404 });
  if (engine === "postgres") {
    await step("export from a named schema", "GET", base + "/export?table=notes&schema=extra&format=csv", undefined, { expect: 200 });
  }

  const columns = ["id", "title", "price", "published", "in_print", "cover", "big", "rating"];
  const formats = ["json", "jsonl", "sql", "csv", "csvSemicolon", "csvExcel", "tsv", "xlsx", "xml"];
  for (const format of formats) {
    const made = await step("grid export " + format, "POST", base + "/grid/export", { table: "books", columns, format, sort: [{ column: "id", dir: "ASC" }] }, { expect: 200 });
    await download("download " + format, made, format === "xlsx");
  }
  const made = await step("grid export filtered and sorted", "POST", base + "/grid/export", {
    table: "books", columns: ["title", "id"], format: "csv",
    filters: [{ column: "in_print", anyOf: [[{ op: "isTrue" }]] }], sort: [{ column: "title", dir: "DESC" }],
  }, { expect: 200 });
  await download("download filtered", made);
  const authors = await step("grid export unicode, json and enum values", "POST", base + "/grid/export", { table: "authors", columns: ["id", "name", "born", "meta", "mood"], format: "csv" }, { expect: 200 });
  await download("download authors", authors);
  const authorsSql = await step("grid export sql dialect", "POST", base + "/grid/export", { table: "authors", columns: ["id", "name", "born", "meta"], format: "sql" }, { expect: 200 });
  await download("download authors sql", authorsSql);
  const big = await step("grid export many rows", "POST", base + "/grid/export", { table: "numbers", columns: ["n", "label"], format: "jsonl" }, { expect: 200 });
  await download("download many rows", big);
  const used = await step("a ticket is spent once", "POST", base + "/grid/export", { table: "numbers", columns: ["n"], format: "csv" }, { expect: 200 });
  await download("first use", used);
  await again("second use", used);
  await step("grid export unknown format", "POST", base + "/grid/export", { table: "books", columns: ["id"], format: "pdf" }, { expect: 400 });
  await step("grid export no columns", "POST", base + "/grid/export", { table: "books", columns: [], format: "csv" }, { expect: 400 });
  await step("grid export a column twice", "POST", base + "/grid/export", { table: "books", columns: ["id", "id"], format: "csv" }, { expect: 400 });
  await step("grid export an unknown column", "POST", base + "/grid/export", { table: "books", columns: ["nope"], format: "csv" }, { expect: 400 });
  await step("grid export a missing table", "POST", base + "/grid/export", { table: "nope", columns: ["id"], format: "csv" }, { expect: 404 });
  await step("grid export on an unknown connection", "POST", "/api/db/connections/99999/grid/export", { table: "books", columns: ["id"], format: "csv" }, { expect: 404 });
  await step("download an unknown ticket", "GET", "/api/db/grid-export/not-a-ticket", undefined, { expect: 404 });

  // The exported file is fetched with the ticket each server gave, so the path differs per side.
  async function fetchTicket(label, made, binary) {
    const results = await Promise.all(sides.map(async (side, index) => {
      const ticket = [made.ts, made.rs][index]?.ticket;
      if (!ticket) return { status: 0, error: "no ticket" };
      const response = await fetch("http://127.0.0.1:" + side.port + "/api/db/grid-export/" + ticket, { headers: { Authorization: "Bearer " + side.token } });
      const bytes = new Uint8Array(await response.arrayBuffer());
      const out = { status: response.status, type: (response.headers.get("content-type") ?? "").split(";")[0], disposition: response.headers.get("content-disposition") };
      if (binary) return { ...out, size: bytes.length, magic: Buffer.from(bytes.slice(0, 2)).toString("hex") };
      return { ...out, text: new TextDecoder().decode(bytes).replaceAll(side.database, "<db>") };
    }));
    return results;
  }
  async function download(label, made, binary = false) {
    const [ts, rs] = await fetchTicket(label, made, binary);
    ctx.record(label, { download: made.ts?.body?.data?.fileName }, ts, rs);
    ctx.expectTs(label, ts.status === 200, JSON.stringify(ts).slice(0, 200));
  }
  async function again(label, made) {
    const [ts, rs] = await fetchTicket(label, made, false);
    ctx.record(label, { download: "again" }, ts, rs);
    ctx.expectTs(label, ts.status === 404, JSON.stringify(ts).slice(0, 200));
  }
}
