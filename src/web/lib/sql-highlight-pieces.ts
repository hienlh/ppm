/**
 * Lays syntax tokens over a SQL text without touching the text. The SQL an approval shows is the SQL
 * that will run, so highlighting may only wrap exact slices of it in coloured spans: no trimming,
 * no re-indenting, no changed quotes. Lines are cut at "\n" only, and a line whose tokens do not add
 * up to it character for character (a "\r", an astral character the highlighter split differently, a
 * highlighter that has not loaded) is drawn plain rather than wrong.
 */
import type { ThemedToken } from "shiki";

export interface SqlPiece {
  text: string;
  color?: string;
  italic?: boolean;
}

/**
 * Text a highlighter would colour differently from how the database reads it, so it is drawn plain: MySQL and MariaDB run
 * a comment that opens with `/*!` or `/*M!` as code though it looks like a comment, and a lone "\r" ends a line comment
 * for Postgres while the highlighter keeps colouring the rest of the line as that comment.
 */
const MISLEADING_COLOURS = /\/\*M?!|\r(?!\n)/;

/**
 * `sql` as lines of pieces. Joining every piece's text, with "\n" between lines, gives `sql` back
 * exactly. `tokenLines` is the highlighter's tokens line by line (null while it has none);
 * `mapColor` adjusts a token's colour for the card it is drawn on.
 */
export function sqlPieces(
  sql: string,
  tokenLines: readonly (readonly ThemedToken[])[] | null,
  mapColor: (color: string | undefined) => string | undefined = (c) => c,
): SqlPiece[][] {
  const lines = sql.split("\n");
  // A line whose tokens do not add up to it is drawn plain below; so is all of a text whose colours could mislead.
  const usable = tokenLines !== null && tokenLines.length === lines.length && !MISLEADING_COLOURS.test(sql);
  return lines.map((line, i) => {
    const tokens = usable ? tokenLines[i] : undefined;
    if (!tokens || tokens.map((t) => t.content).join("") !== line) {
      return [{ text: line }];
    }
    return tokens
      .filter((t) => t.content.length > 0)
      .map((t) => {
        const color = mapColor(t.color);
        const italic = t.fontStyle !== undefined && (t.fontStyle & 1) === 1;
        return { text: t.content, ...(color ? { color } : {}), ...(italic ? { italic: true } : {}) };
      });
  });
}

/** What `sqlPieces` draws, as one string: always the SQL itself. */
export function sqlPiecesText(rows: readonly (readonly SqlPiece[])[]): string {
  return rows.map((row) => row.map((p) => p.text).join("")).join("\n");
}
