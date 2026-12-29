/**
 * The SQL an approval shows is the SQL that will run: highlighting only wraps exact slices of it in
 * spans. Checked on the pure layout with hostile text, on the real shiki tokens PPM's chat uses,
 * and on the drawn component's text.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { sqlPieces, sqlPiecesText } = await import("../../src/web/lib/sql-highlight-pieces");
const { highlightToTokens } = await import("../../src/web/theme/adapters/shiki-adapter");
const { SqlCode } = await import("../../src/web/components/chat/sql-code");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const SAMPLES: Record<string, string> = {
  plain: "UPDATE users SET active = 0 WHERE id = 7;",
  "leading and trailing space, tabs": "  \t\n  DELETE FROM t\n\tWHERE a = 'x'   \n\n  ",
  "blank lines and a trailing newline": "BEGIN;\n\n\nUPDATE a SET b = 1;\nCOMMIT;\n",
  "comments and quotes": "-- remove \"old\" rows\nDELETE FROM t WHERE name = 'O''Brien' /* keep\nthis */ AND x = \"y\";",
  "windows line ends": "UPDATE a SET b = 1;\r\nUPDATE c SET d = 2;\r\n",
  "lone carriage return": "SELECT 1;\rSELECT 2;",
  "unicode and emoji": "UPDATE t SET note = 'Zoë 🚀 — 日本語' WHERE id = 1;",
  "html lookalikes": "INSERT INTO t VALUES ('<script>alert(1)</script>', '&amp;', \"a<b\");",
  "bidi override": "SELECT 'a\u202Eb';",
  "zero width space": "SELECT 1\u200B;",
  "empty": "",
  "only spaces": "   ",
};

/**
 * What is on screen: the SQL itself, with a hidden character (one that draws nothing or reorders its neighbours) shown as
 * its marker, as the chat's other approval cards do. The "\r" of a "\r\n" line end is left as it is.
 */
const shown = (sql: string) => sql.replace(/\r(?!\n)/g, "⟨U+000D⟩").replace(/\u202E/g, "⟨U+202E⟩").replace(/\u200B/g, "⟨U+200B⟩");

describe("the SQL shown is the SQL that runs", () => {
  for (const [name, sql] of Object.entries(SAMPLES)) {
    it(`with real shiki tokens: ${name}`, async () => {
      const tokens = await highlightToTokens(sql, "sql");
      expect(sqlPiecesText(sqlPieces(sql, tokens))).toBe(sql);
    });

    it(`with no tokens yet: ${name}`, () => {
      expect(sqlPiecesText(sqlPieces(sql, null))).toBe(sql);
    });

    it(`drawn by the component: ${name}`, async () => {
      await highlightToTokens(sql, "sql");
      view = await mount(<SqlCode sql={sql} />);
      expect(view.container.textContent).toBe(shown(sql));
    });
  }

  it("colours keywords with real tokens, so the highlighting is not a no-op", async () => {
    const sql = "SELECT id FROM users WHERE id = 7;";
    const rows = sqlPieces(sql, await highlightToTokens(sql, "sql"));
    const coloured = rows.flat().filter((p) => p.color);
    expect(coloured.length).toBeGreaterThan(1);
    expect(new Set(rows.flat().map((p) => p.color)).size).toBeGreaterThan(1);
  });

  it("draws plain what a highlighter would colour differently from how the database reads it", async () => {
    // MySQL runs a /*! comment as code; a lone \r ends a line comment for Postgres.
    for (const sql of ["SELECT 1 /*! , 2 */;", "SELECT 1 /*M! , 2 */;", "UPDATE t SET a=1 -- check\r OR true"]) {
      const rows = sqlPieces(sql, await highlightToTokens(sql, "sql"));
      expect(rows.every((row) => row.length === 1 && row[0]!.color === undefined), sql).toBe(true);
      expect(sqlPiecesText(rows)).toBe(sql);
    }
    // An ordinary line comment and a Windows line end still get their colours.
    const ordinary = "-- note\r\nSELECT 1;";
    expect(sqlPieces(ordinary, await highlightToTokens(ordinary, "sql")).flat().some((p) => p.color)).toBe(true);
  });

  it("marks a hidden character where it sits and says nothing of an ordinary line end", async () => {
    view = await mount(<SqlCode sql={"SELECT 'a\u202Eb';\r\nSELECT 2;"} />);
    expect([...view.container.querySelectorAll("[data-hidden-character]")].map((e) => e.textContent)).toEqual(["⟨U+202E⟩"]);
  });

  it("draws a line plain when its tokens do not add up to it", () => {
    const tokens = [[{ content: "SELEC", offset: 0, color: "#f00" }, { content: "T 1", offset: 5 }]] as never;
    // "SELECT 1" vs "SELEC" + "T 1" adds up; a changed one does not.
    expect(sqlPieces("SELECT 1", tokens)[0]!.length).toBe(2);
    expect(sqlPieces("SELECT 2", tokens)).toEqual([[{ text: "SELECT 2" }]]);
  });

  it("draws every line plain when the highlighter cut lines differently", () => {
    const tokens = [[{ content: "a", offset: 0, color: "#f00" }]] as never;
    expect(sqlPieces("a\nb", tokens)).toEqual([[{ text: "a" }], [{ text: "b" }]]);
  });

  it("escapes markup instead of drawing it", async () => {
    const sql = "SELECT '<img src=x onerror=alert(1)>';";
    view = await mount(<SqlCode sql={sql} />);
    expect(view.container.querySelector("img")).toBeNull();
    expect(view.container.textContent).toBe(sql);
  });
});
