import { Fragment } from "react";
import { useTokenLines } from "@/components/session-review/review-tokens";
import { readableColor } from "@/theme/adapters/shiki-adapter";
import { sqlPieces } from "@/lib/sql-highlight-pieces";

/**
 * SQL with syntax colours, from the same shiki highlighter and theme as the chat's code blocks
 * (colours darkened or lightened where the chat card does, so they read on light and dark themes).
 * Highlighting only wraps slices of the exact text in spans (`sqlPieces`): what is drawn is
 * character for character the SQL that will run. Plain until the highlighter has loaded. Put it
 * in a box that wraps (`whitespace-pre-wrap break-all`) so a long line never overflows a phone.
 */
export function SqlCode({ sql }: { sql: string }) {
  const [tokens] = useTokenLines([sql], "sql");
  const rows = sqlPieces(sql, tokens ?? null, readableColor);
  return (
    <code data-sql-code="">
      {rows.map((row, i) => (
        <Fragment key={i}>
          {i > 0 && "\n"}
          {row.map((piece, j) => (
            <span key={j} style={piece.color || piece.italic ? { color: piece.color, fontStyle: piece.italic ? "italic" : undefined } : undefined}>{piece.text}</span>
          ))}
        </Fragment>
      ))}
    </code>
  );
}
