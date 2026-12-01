// Exports: the one-click CSV/JSON download and the grid export in every format, each fetched through its one-use ticket.
import { exportDigest } from "../export-digest.mjs";
import { inflateRawSync } from "node:zlib";

// An .xlsx is a zip, and two deflate implementations (the oracle's Bun and a Rust one) write different bytes for the same
// content, so the compressed size says nothing: the files inside are compared instead, by name, size, CRC and text.
export function unzip(bytes) {
  const buffer = Buffer.from(bytes);
  let end = buffer.length - 22;
  while (end >= 0 && buffer.readUInt32LE(end) !== 0x06054b50) end--;
  if (end < 0) return { error: "no end of central directory" };
  const count = buffer.readUInt16LE(end + 10);
  let at = buffer.readUInt32LE(end + 16);
  const files = {};
  for (let i = 0; i < count; i++) {
    const method = buffer.readUInt16LE(at + 10);
    const crc = buffer.readUInt32LE(at + 16);
    const compressed = buffer.readUInt32LE(at + 20);
    const size = buffer.readUInt32LE(at + 24);
    const nameLength = buffer.readUInt16LE(at + 28);
    const extraLength = buffer.readUInt16LE(at + 30);
    const commentLength = buffer.readUInt16LE(at + 32);
    const local = buffer.readUInt32LE(at + 42);
    const name = buffer.toString("utf8", at + 46, at + 46 + nameLength);
    const start = local + 30 + buffer.readUInt16LE(local + 26) + buffer.readUInt16LE(local + 28);
    const data = buffer.subarray(start, start + compressed);
    const text = (method === 8 ? inflateRawSync(data) : data).toString("utf8");
    files[name] = { method, crc, size, text };
    at += 46 + nameLength + extraLength + commentLength;
  }
  return { files };
}
export default async function (ctx) {
  const { engine, step, sides } = ctx;
  const base = "/api/db/connections/{main}";
  await ctx.connect("main", { name: "Exports", readonly: true });

  await step("export csv", "GET", base + "/export?table=books&format=csv", undefined, { expect: 200 });
  await step("export json", "GET", base + "/export?table=books&format=json", undefined, { expect: 200 });
  await step("export default format", "GET", base + "/export?table=authors", undefined, { expect: 200 });
  await step("export limit", "GET", base + "/export?table=numbers&format=csv&limit=3", undefined, { expect: 200 });
  await step("export limit above the cap", "GET", base + "/export?table=numbers&format=json&limit=99999", undefined, { expect: 200 });
  // The one-click export selects rowid beside the columns, which a SQLite view does not have.
  await step("export a view", "GET", base + "/export?table=book_titles&format=csv", undefined, { expect: engine === "sqlite" ? 500 : 200 });
  await step("export without table", "GET", base + "/export", undefined, { expect: 400 });
  await step("export a missing table", "GET", base + "/export?table=nope");
  await step("export on an unknown connection", "GET", "/api/db/connections/99999/export?table=books", undefined, { expect: 404 });
  if (engine === "postgres") {
    await step("export from a named schema", "GET", base + "/export?table=notes&schema=extra&format=csv", undefined, { expect: 200 });
    await ctx.dbCheck("seed nested JSON export", `CREATE VIEW extra.json_key_order AS SELECT '{"z":0,"a":{"b":1,"a":2},"10":3,"2":4}'::json AS document;`);
    await step("export nested JSON in JavaScript property order", "GET", base + "/export?table=json_key_order&schema=extra&format=json", undefined, { expect: 200 });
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

  // Save cell to file: one value read whole, fetched with a ticket like an export's. Bytes are compared as hex.
  const cell = (label, body, expect) => step(label, "POST", base + "/grid/cell", body, expect ? { expect } : undefined);
  const saved = await cell("save a binary cell", { table: "books", column: "cover", key: { id: 1 }, fileName: "cover.bin" }, 200);
  await download("download binary cell", saved, "hex");
  const savedText = await cell("save a text cell", { table: "books", column: "title", key: { id: 2 }, fileName: "title.txt" }, 200);
  await download("download text cell", savedText, "hex");
  const savedEmpty = await cell("save an empty binary cell", { table: "books", column: "cover", key: { id: 3 }, fileName: "empty.bin" }, 200);
  await download("download empty cell", savedEmpty, "hex");
  const savedOdd = await cell("save with an unsafe file name", { table: "books", column: "cover", key: { id: 1 }, fileName: "a/b:c*?.bin" }, 200);
  await download("download unsafe name", savedOdd, "hex");
  const savedBlank = await cell("save with a blank file name", { table: "books", column: "cover", key: { id: 1 }, fileName: "" }, 200);
  await download("download blank name", savedBlank, "hex");
  await again("cell ticket second use", savedBlank);
  await cell("save a number as text", { table: "books", column: "price", key: { id: 1 }, fileName: "price.txt" });
  await cell("save a cell holding NULL", { table: "books", column: "cover", key: { id: 2 }, fileName: "x.bin" }, 409);
  await cell("save a cell holding a boolean", { table: "books", column: "in_print", key: { id: 1 }, fileName: "x.bin" }, 409);
  await cell("save a cell of a row that is gone", { table: "books", column: "cover", key: { id: 424242 }, fileName: "x.bin" }, 404);
  await cell("save a cell whose key names two rows", { table: "no_key", column: "b", key: { a: 1 }, fileName: "x.bin" }, 409);
  await cell("save a cell with a key on a null value", { table: "no_key", column: "a", key: { b: null }, fileName: "x.bin" });
  await cell("save an unknown column", { table: "books", column: "nope", key: { id: 1 }, fileName: "x.bin" }, 400);
  await cell("save with an unknown key column", { table: "books", column: "cover", key: { nope: 1 }, fileName: "x.bin" }, 400);
  await cell("save without a key", { table: "books", column: "cover", key: {}, fileName: "x.bin" }, 400);
  await cell("save with a key that is a list", { table: "books", column: "cover", key: [1], fileName: "x.bin" }, 400);
  await cell("save without a column", { table: "books", key: { id: 1 }, fileName: "x.bin" }, 400);
  await cell("save without a table", { column: "cover", key: { id: 1 }, fileName: "x.bin" }, 400);
  await cell("save without a file name", { table: "books", column: "cover", key: { id: 1 } }, 400);
  await cell("save with a file name too long", { table: "books", column: "cover", key: { id: 1 }, fileName: "x".repeat(256) }, 400);
  await cell("save with a schema that is not text", { table: "books", column: "cover", key: { id: 1 }, fileName: "x.bin", schema: 5 }, 400);
  await cell("save from a missing table", { table: "nope", column: "cover", key: { id: 1 }, fileName: "x.bin" }, 404);
  await cell("save on a body that is a list", [1, 2], 400);
  await step("save on an unknown connection", "POST", "/api/db/connections/99999/grid/cell", { table: "books", column: "cover", key: { id: 1 }, fileName: "x.bin" }, { expect: 404 });

  // The exported file is fetched with the ticket each server gave, so the path differs per side.
  async function fetchTicket(label, made, binary) {
    const results = await Promise.all(sides.map(async (side, index) => {
      const ticket = [made.ts, made.rs][index]?.ticket;
      if (!ticket) return { status: 0, error: "no ticket" };
      const response = await fetch("http://127.0.0.1:" + side.port + "/api/db/grid-export/" + ticket, { headers: { Authorization: "Bearer " + side.token } });
      const bytes = new Uint8Array(await response.arrayBuffer());
      const out = { status: response.status, type: (response.headers.get("content-type") ?? "").split(";")[0], disposition: response.headers.get("content-disposition") };
      if (binary === "hex") return { ...out, hex: Buffer.from(bytes).toString("hex") };
      if (binary) return { ...out, magic: Buffer.from(bytes.slice(0, 2)).toString("hex"), zip: unzip(bytes) };
      return { ...out, sha256: exportDigest(bytes, side.database), text: new TextDecoder().decode(bytes).replaceAll(side.database, "<db>") };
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
