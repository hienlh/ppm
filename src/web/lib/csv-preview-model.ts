/**
 * The CSV preview's column decisions, kept out of the component so they can be tested without a DOM:
 * how wide each column starts, and which columns hold numbers (drawn right-aligned).
 */

export const CSV_MIN_COL_WIDTH = 64;
export const CSV_MAX_COL_WIDTH = 360;
/** Rows looked at to size the columns and to tell number columns. */
export const CSV_SAMPLE_ROWS = 200;
/** A cell's horizontal padding and border (`px-2` + 1 px). */
const CELL_PADDING_PX = 18;
/** The header also holds the sort arrow. */
const SORT_ICON_PX = 16;

/** The width in pixels a text takes in the grid's font. */
export type MeasureText = (text: string) => number;

/**
 * A text's width in the grid's 12 px proportional font, guessed per character, for when no canvas can
 * measure it (tests, and browsers that refuse one).
 */
export function estimateTextWidth(text: string): number {
  let w = 0;
  for (const ch of text) {
    if ("il.,:;'|!`ijtf ".includes(ch)) w += 3.6;
    else if ("mwMW@%".includes(ch)) w += 10.5;
    else if (ch >= "0" && ch <= "9") w += 7;
    else if (ch >= "A" && ch <= "Z") w += 8;
    else if (ch.charCodeAt(0) > 0x2e7f) w += 12; // CJK and other wide scripts
    else w += 6.6;
  }
  return w;
}

/**
 * Each column's starting width: its widest header or value in the first rows (a value with line
 * breaks counts its widest line), held between 64 and 360 px. Longer values are cut with an ellipsis;
 * the column can still be dragged wider.
 */
export function csvColumnWidths(headers: readonly string[], rows: readonly (readonly string[])[], measure: MeasureText = estimateTextWidth): number[] {
  const sample = Math.min(rows.length, CSV_SAMPLE_ROWS);
  return headers.map((header, c) => {
    let widest = measure(header || `Column ${c + 1}`) + SORT_ICON_PX;
    for (let r = 0; r < sample; r++) {
      const v = rows[r]?.[c];
      if (!v) continue;
      for (const line of v.split("\n")) widest = Math.max(widest, measure(line));
    }
    return Math.round(Math.min(CSV_MAX_COL_WIDTH, Math.max(CSV_MIN_COL_WIDTH, widest + CELL_PADDING_PX)));
  });
}

/** A value that reads as a number: `1234`, `-1,234.50`, `(12.00)`, `£26.60`, `12%`, `1.2e5`. */
const NUMBER = /^\(?[-+]?[$£€¥]?\s?(?:\d{1,3}(?:,\d{3})+|\d+)?(?:\.\d+)?%?\)?$|^[-+]?\d+(?:\.\d+)?e[-+]?\d+$/i;

export function looksNumeric(value: string): boolean {
  const v = value.trim();
  return /\d/.test(v) && NUMBER.test(v);
}

/** Columns whose every non-empty sampled value is a number (and that have at least one). */
export function numericColumns(columnCount: number, rows: readonly (readonly string[])[]): boolean[] {
  const sample = Math.min(rows.length, CSV_SAMPLE_ROWS);
  const out: boolean[] = [];
  for (let c = 0; c < columnCount; c++) {
    let seen = false;
    let numeric = true;
    for (let r = 0; r < sample && numeric; r++) {
      const v = rows[r]?.[c]?.trim();
      if (!v) continue;
      seen = true;
      numeric = looksNumeric(v);
    }
    out.push(seen && numeric);
  }
  return out;
}
