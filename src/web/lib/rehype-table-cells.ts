/**
 * What a chat table needs before it can be drawn: how many columns it has, and, for one wide
 * enough to be drawn as one block per row on a phone, the column name on every cell. Runs after
 * the sanitiser, so none of what it adds has to be allowed there.
 */

/** Columns from which a phone draws a row as a block; fewer stay a table. */
const STACK_FROM = 4;

const elements = (node: any, tag?: string): any[] =>
  (node.children ?? []).filter((c: any) => c.type === "element" && (!tag || c.tagName === tag));

/** A table's rows with the section each sits in, without going into a nested table. */
function rowsOf(table: any): { row: any; section: any }[] {
  return elements(table).flatMap((child) =>
    child.tagName === "tr"
      ? [{ row: child, section: table }]
      : elements(child, "tr").map((row) => ({ row, section: child })),
  );
}

const hasTable = (node: any): boolean =>
  elements(node).some((c) => c.tagName === "table" || hasTable(c));

const merged = (cell: any): boolean =>
  Number(cell.properties?.colSpan ?? 1) !== 1 || Number(cell.properties?.rowSpan ?? 1) !== 1;

/** The text a reader sees. KaTeX also writes each formula as MathML, which would name it twice. */
function shownText(node: any): string {
  if (node.type === "text") return node.value ?? "";
  if (node.properties?.className?.includes?.("katex-mathml")) return "";
  return (node.children ?? []).map(shownText).join("");
}

const set = (node: any, props: Record<string, unknown>) => {
  node.properties = { ...node.properties, ...props };
};

function prepare(table: any) {
  const rows = rowsOf(table);
  const cells = (row: any) => elements(row).filter((c) => c.tagName === "td" || c.tagName === "th");
  const count = rows.length ? cells(rows[0]!.row).length : 0;
  set(table, { dataCols: String(count) });

  const head = rows.find((r) => r.section.tagName === "thead");
  const names = head ? cells(head.row).map((c) => shownText(c).replace(/\u200b/g, "").trim()) : [];
  // Without column names a block would be a list of bare values; merged cells have no one name.
  if (count < STACK_FROM || !names.some(Boolean)) return;
  if (hasTable(table) || rows.some((r) => cells(r.row).some(merged))) return;

  // Drawn as blocks, the elements stop being a table to the browser: the roles keep saying so.
  set(table, { dataStack: "", role: "table" });
  let body = 0;
  for (const { row, section } of rows) {
    if (section !== table) set(section, { role: "rowgroup" });
    set(row, { role: "row" });
    const inHead = section.tagName === "thead";
    if (!inHead) body += 1;
    cells(row).forEach((cell, i) => {
      if (inHead) return set(cell, { role: "columnheader" });
      set(cell, { role: cell.tagName === "th" ? "rowheader" : "cell", dataLabel: names[i] ?? "" });
      // One box for the whole content: beside the column name, loose text and `code` would each
      // become a box of their own.
      cell.children = [{
        type: "element",
        tagName: "span",
        properties: { className: ["cell"], ...(i === 0 ? { dataRow: String(body) } : {}) },
        children: cell.children,
      }];
    });
  }
}

export function rehypeTableCells() {
  const walk = (node: any) => {
    for (const child of elements(node)) {
      if (child.tagName === "table") prepare(child);
      walk(child);
    }
  };
  return walk;
}
