/**
 * Where the editor's viewers fetch a file (`preview-file-urls.ts`): a project file, a file outside
 * any project, or a report card's file by id — the one place each URL is built, so every viewer
 * reads a card file through `/api/card-files/<id>` and never through a path.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { installDom, uninstallDom } from "../../helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { isPreviewFileChange, previewDocxHtmlUrl, previewRawUrl, previewXlsxSheetUrl, withTokenQuery } =
  await import("../../../src/web/lib/preview-file-urls");

const ID = "c".repeat(32);
beforeAll(() => localStorage.setItem("ppm-auth-token", "tok"));

describe("preview file URLs", () => {
  it("reads a card file by its id, whatever its name says", () => {
    const card = { filePath: "../../secret/budget.xlsx", cardFileId: ID };
    expect(previewRawUrl(card)).toBe(`/api/card-files/${ID}`);
    expect(previewXlsxSheetUrl(card, 2)).toBe(`/api/card-files/${ID}/xlsx-sheet?sheet=2`);
    expect(previewDocxHtmlUrl(card)).toBe(`/api/card-files/${ID}/docx-html`);
  });

  it("keeps a project file and a file outside any project on their own routes", () => {
    const proj = { filePath: "docs/a b.docx", projectName: "alpha" };
    expect(previewRawUrl(proj)).toEndWith("/files/raw?path=docs%2Fa%20b.docx");
    expect(previewDocxHtmlUrl(proj)).toEndWith("/files/docx-html?path=docs%2Fa%20b.docx");
    expect(previewXlsxSheetUrl(proj, 0)).toEndWith("/files/xlsx-sheet?path=docs%2Fa%20b.docx&sheet=0");
    expect(previewRawUrl({ filePath: "C:\\data\\x.pdf" })).toBe("/api/fs/raw?path=C%3A%5Cdata%5Cx.pdf");
    expect(previewXlsxSheetUrl({ filePath: "/srv/x.xlsx" }, 1)).toBe("/api/fs/xlsx-sheet?path=%2Fsrv%2Fx.xlsx&sheet=1");
  });

  it("adds the token to a URL for a frame or an image", () => {
    expect(withTokenQuery(`/api/card-files/${ID}`)).toBe(`/api/card-files/${ID}?token=tok`);
    expect(withTokenQuery("/api/fs/raw?path=x")).toBe("/api/fs/raw?path=x&token=tok");
  });

  it("matches a change event to a project file only: a card file never changes", () => {
    const detail = { projectName: "alpha", path: "a.docx" };
    expect(isPreviewFileChange({ filePath: "a.docx", projectName: "alpha" }, detail)).toBe(true);
    expect(isPreviewFileChange({ filePath: "b.docx", projectName: "alpha" }, detail)).toBe(false);
    expect(isPreviewFileChange({ filePath: "a.docx", cardFileId: ID }, { path: "a.docx" })).toBe(false);
  });
});
