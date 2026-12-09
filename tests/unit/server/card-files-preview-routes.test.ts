/**
 * The two routes that let a card file's tab use the editor's own viewers on PPM's copy:
 * `GET /api/card-files/<id>/xlsx-sheet` (the workbook reader `xlsx-preview.tsx` asks) and
 * `GET /api/card-files/<id>/docx-html` (mammoth, for `docx-preview.tsx`). Same reader and limits as
 * a project file's routes; an unknown id is a 404 and a file that is no workbook or document says
 * so rather than failing the page. (Both are behind the login: `card-files-auth.test.ts`.)
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cardFileRoutes } from "../../../src/server/routes/card-files.ts";
import { removeCardFile, storeCardFile, type StoredCardFile } from "../../../src/services/assistant-cards/card-files-store.ts";
import { makeZip } from "../../helpers/make-zip.ts";

const REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/** A workbook with one inline-string cell per sheet. */
function workbook(sheets: Record<string, string>): Uint8Array {
  const names = Object.keys(sheets);
  const files: Record<string, string> = {
    "_rels/.rels": `<Relationships><Relationship Id="rId1" Type="${REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>`,
    "xl/workbook.xml": `<workbook xmlns:r="${REL}"><sheets>${names.map((n, i) => `<sheet name="${n}" sheetId="${i + 1}" r:id="rId${i + 1}"/>`).join("")}</sheets></workbook>`,
    "xl/_rels/workbook.xml.rels": `<Relationships>${names.map((_, i) => `<Relationship Id="rId${i + 1}" Type="${REL}/worksheet" Target="worksheets/sheet${i + 1}.xml"/>`).join("")}</Relationships>`,
  };
  names.forEach((n, i) => {
    files[`xl/worksheets/sheet${i + 1}.xml`] = `<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>${sheets[n]}</t></is></c></row></sheetData></worksheet>`;
  });
  return makeZip(files);
}

/** The smallest .docx mammoth reads: one paragraph. */
function docx(text: string): Uint8Array {
  return makeZip({
    "[Content_Types].xml": `<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`,
    "_rels/.rels": `<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="${REL}/officeDocument" Target="word/document.xml"/></Relationships>`,
    "word/document.xml": `<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>${text}</w:t></w:r></w:p></w:body></w:document>`,
  });
}

let dir: string;
let book: StoredCardFile;
let doc: StoredCardFile;
let notes: StoredCardFile;

beforeAll(async () => {
  dir = mkdtempSync(join(tmpdir(), "card-files-preview-"));
  writeFileSync(join(dir, "budget.xlsx"), workbook({ "Tổng hợp": "first", Detail: "second" }));
  writeFileSync(join(dir, "brief.docx"), docx("Login as brief"));
  writeFileSync(join(dir, "notes.md"), "# not a workbook\n");
  book = await storeCardFile(join(dir, "budget.xlsx"), "budget.xlsx", dir);
  doc = await storeCardFile(join(dir, "brief.docx"), "brief.docx", dir);
  notes = await storeCardFile(join(dir, "notes.md"), "notes.md", dir);
});
afterAll(async () => {
  for (const f of [book, doc, notes]) await removeCardFile(f.id);
  rmSync(dir, { recursive: true, force: true });
});

type Body<T> = { ok: boolean; data: T; error?: string };

describe("GET /api/card-files/<id>/xlsx-sheet", () => {
  it("answers one sheet of the card's workbook, the first unless asked", async () => {
    const first = await cardFileRoutes.request(`/${book.id}/xlsx-sheet`);
    expect(first.status).toBe(200);
    const a = await first.json() as Body<{ sheets: string[]; sheet: number; rows: (string | null)[][] }>;
    expect(a.data.sheets).toEqual(["Tổng hợp", "Detail"]);
    expect(a.data.sheet).toBe(0);
    expect(a.data.rows[0]).toEqual(["first"]);
    const second = await (await cardFileRoutes.request(`/${book.id}/xlsx-sheet?sheet=1`)).json() as Body<{ rows: (string | null)[][] }>;
    expect(second.data.rows[0]).toEqual(["second"]);
  });

  it("refuses a file that is no workbook, an unknown id and a bad sheet", async () => {
    const res = await cardFileRoutes.request(`/${notes.id}/xlsx-sheet`);
    expect(res.status).toBeGreaterThanOrEqual(400);
    expect(((await res.json()) as Body<unknown>).ok).toBe(false);
    expect((await cardFileRoutes.request(`/${"f".repeat(32)}/xlsx-sheet`)).status).toBe(404);
    expect((await cardFileRoutes.request(`/${book.id}/xlsx-sheet?sheet=-1`)).status).toBeGreaterThanOrEqual(400);
  });
});

describe("GET /api/card-files/<id>/docx-html", () => {
  it("converts the card's .docx to HTML", async () => {
    const res = await cardFileRoutes.request(`/${doc.id}/docx-html`);
    expect(res.status).toBe(200);
    const body = await res.json() as Body<{ html: string }>;
    expect(body.data.html).toContain("Login as brief");
  });

  it("refuses an unknown id and a file mammoth cannot read", async () => {
    expect((await cardFileRoutes.request(`/${"f".repeat(32)}/docx-html`)).status).toBe(404);
    const res = await cardFileRoutes.request(`/${notes.id}/docx-html`);
    expect(res.status).toBe(422);
    expect(((await res.json()) as Body<unknown>).ok).toBe(false);
  });
});
