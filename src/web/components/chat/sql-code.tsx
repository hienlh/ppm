import { Fragment } from "react";
import { useTokenLines } from "@/components/session-review/review-tokens";
import { readableColor } from "@/theme/adapters/shiki-adapter";
import { sqlPieces } from "@/lib/sql-highlight-pieces";
import { revealHiddenCharacters } from "../../../shared/reveal-hidden-characters";

/**
 * One piece's text, with a character that draws nothing or reorders its neighbours shown as a `⟨U+XXXX⟩` marker (as the
 * chat's other approval cards do), so what is on screen is what runs. The "\r" of a "\r\n" line end is left as it is.
 */
function PieceText({ text, endsLine }: { text: string; endsLine: boolean }) {
  return (
    <>
      {revealHiddenCharacters(text).map((part, i, all) => {
        if ("text" in part) return part.text;
        if (part.hidden === "\r" && endsLine && i === all.length - 1) return part.hidden;
        return <span key={i} className="rounded bg-warning/20 px-0.5 font-mono text-warning" data-hidden-character>{part.marker}</span>;
      })}
    </>
  );
}

/**
 * SQL with syntax colours, from the same shiki highlighter and theme as the chat's code blocks
 * (colours darkened or lightened where the chat card does, so they read on light and dark themes).
 * Highlighting only wraps slices of the exact text in spans (`sqlPieces`): what is drawn is
 * character for character the SQL that will run, except that a hidden character is marked. Plain until the highlighter has loaded. Put it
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
            <span key={j} style={piece.color || piece.italic ? { color: piece.color, fontStyle: piece.italic ? "italic" : undefined } : undefined}>
              <PieceText text={piece.text} endsLine={i < rows.length - 1 && j === row.length - 1} />
            </span>
          ))}
        </Fragment>
      ))}
    </code>
  );
}
