/**
 * Which report-card files offer a view (`cardFileView`) and what the button says: media by the kind
 * sniffed from its bytes, Markdown, code and other text, workbooks and .docx files; everything else,
 * and anything too large, Download only.
 */
import { describe, expect, it } from "bun:test";
import {
  CARD_OFFICE_PREVIEW_MAX_BYTES, CARD_TEXT_PREVIEW_MAX_BYTES, cardFileOpenLabel, cardFileView,
} from "../../src/web/lib/card-file-view";

const other = (name: string, size = 18 * 1024) => ({ kind: "other" as const, name, size });

describe("cardFileView", () => {
  it("keeps pictures, videos, audio and PDFs on the kind their bytes gave them", () => {
    expect(cardFileView({ kind: "image", name: "a.png", size: 10 }).mode).toBe("image");
    expect(cardFileView({ kind: "video", name: "a.mp4", size: 10 }).mode).toBe("video");
    expect(cardFileView({ kind: "audio", name: "a.wav", size: 10 }).mode).toBe("audio");
    expect(cardFileView({ kind: "pdf", name: "a.pdf", size: 10 }).mode).toBe("pdf");
    // A name cannot turn a sniffed picture into text.
    expect(cardFileView({ kind: "image", name: "a.md", size: 10 }).mode).toBe("image");
  });

  it("renders Markdown", () => {
    expect(cardFileView(other("login-as-tickets-draft-261207.md"))).toEqual({ mode: "markdown" });
    expect(cardFileView(other("NOTES.MARKDOWN")).mode).toBe("markdown");
    expect(cardFileView(other("docs/page.mdx")).mode).toBe("markdown");
  });

  it("colours code by its extension, and plain text has no language", () => {
    expect(cardFileView(other("src/app.ts"))).toEqual({ mode: "code", lang: "typescript" });
    expect(cardFileView(other("view.tsx"))).toEqual({ mode: "code", lang: "tsx" });
    expect(cardFileView(other("main.py"))).toEqual({ mode: "code", lang: "python" });
    expect(cardFileView(other("data.json"))).toEqual({ mode: "code", lang: "json" });
    expect(cardFileView(other("run.log"))).toEqual({ mode: "code" });
    expect(cardFileView(other("Dockerfile"))).toEqual({ mode: "code", lang: "docker" });
    expect(cardFileView(other(".env.local"))).toEqual({ mode: "code", lang: "dotenv" });
    expect(cardFileView(other(".bashrc"))).toEqual({ mode: "code", lang: "bash" });
  });

  it("shows HTML and SVG as their source, never as a page", () => {
    expect(cardFileView(other("report.html"))).toEqual({ mode: "code", lang: "html" });
    expect(cardFileView(other("logo.svg"))).toEqual({ mode: "code", lang: "xml" });
  });

  it("reads workbooks and .docx through the server, as the editor does, up to 50 MB", () => {
    expect(cardFileView(other("budget.xlsx"))).toEqual({ mode: "sheet" });
    expect(cardFileView(other("macro.XLSM"))).toEqual({ mode: "sheet" });
    expect(cardFileView(other("brief.docx"))).toEqual({ mode: "document" });
    expect(cardFileView(other("a.xlsx", CARD_OFFICE_PREVIEW_MAX_BYTES)).mode).toBe("sheet");
    expect(cardFileView(other("a.xlsx", CARD_OFFICE_PREVIEW_MAX_BYTES + 1))).toEqual({ mode: "none", tooLarge: true });
    // A CSV is text: the editor shows it as its table.
    expect(cardFileView(other("orders.csv"))).toEqual({ mode: "code", lang: "csv" });
    // The legacy binary workbook has no reader in PPM.
    expect(cardFileView(other("old.xls"))).toEqual({ mode: "none" });
  });

  it("matches only names its tables hold, never what every object inherits", () => {
    expect(cardFileView(other("a.constructor"))).toEqual({ mode: "none" });
    expect(cardFileView(other("a.toString"))).toEqual({ mode: "none" });
    expect(cardFileView(other("__proto__"))).toEqual({ mode: "none" });
  });

  it("leaves archives and unknown files to Download", () => {
    expect(cardFileView(other("build.zip"))).toEqual({ mode: "none" });
    expect(cardFileView(other("photo.heic"))).toEqual({ mode: "none" });
    expect(cardFileView(other("noextension"))).toEqual({ mode: "none" });
  });

  it("does not read a text file too large for the page", () => {
    expect(cardFileView(other("a.md", CARD_TEXT_PREVIEW_MAX_BYTES)).mode).toBe("markdown");
    expect(cardFileView(other("a.md", CARD_TEXT_PREVIEW_MAX_BYTES + 1))).toEqual({ mode: "none", tooLarge: true });
    expect(cardFileView(other("a.ts", 50 * 1024 * 1024))).toEqual({ mode: "none", tooLarge: true });
  });

  it("names the button for what it does", () => {
    expect(["video", "pdf", "image", "markdown", "code", "sheet", "document"].map((m) => cardFileOpenLabel(m as never)))
      .toEqual(["Play", "View", "Open", "Read", "Read", "Read", "Read"]);
  });
});
