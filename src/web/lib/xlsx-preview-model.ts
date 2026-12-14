/**
 * The decisions behind the Excel preview, kept out of the component so they can be tested
 * without a DOM or the stores it pulls in.
 */

/**
 * Which sheet to load after loading `requested` failed with HTTP `status`, or `null` to keep
 * showing the sheet already on screen. Only a 404 — the sheet is gone, e.g. the workbook lost a
 * sheet since the last load — moves to the first sheet. Anything else (a workbook caught half
 * written, a network error) keeps the sheet, and the next change of the file tries again.
 */
export function sheetAfterError(status: number | undefined, requested: number): number | null {
  return status === 404 && requested !== 0 ? 0 : null;
}

export const XLSX_MIN_COL_WIDTH = 64;
export const XLSX_MAX_COL_WIDTH = 320;
/** Rows looked at to size the columns. */
export const XLSX_WIDTH_SAMPLE_ROWS = 200;
/** A generous character of the grid's 13 px proportional font, and a cell's padding and border. */
const CHAR_PX = 7.2;
const CELL_PADDING_PX = 18;

/**
 * Each column's width in pixels: wide enough for its longest value in the first rows (and its
 * letter heading), held between 64 and 320 px. Longer values are shown in full by the value popover.
 */
export function columnWidths(rows: readonly (readonly (string | null)[])[], columns: number): number[] {
  const longest = new Array<number>(columns).fill(0);
  const sample = Math.min(rows.length, XLSX_WIDTH_SAMPLE_ROWS);
  for (let r = 0; r < sample; r++) {
    const row = rows[r]!;
    for (let c = 0; c < Math.min(row.length, columns); c++) {
      const v = row[c];
      if (!v) continue;
      // A value with line breaks is as wide as its widest line.
      let len = 0;
      for (const line of v.split("\n")) len = Math.max(len, line.length);
      if (len > longest[c]!) longest[c] = len;
    }
  }
  return longest.map((len) =>
    Math.round(Math.min(XLSX_MAX_COL_WIDTH, Math.max(XLSX_MIN_COL_WIDTH, len * CHAR_PX + CELL_PADDING_PX))),
  );
}

/** `A`, `B` … `Z`, `AA` …: the letters of the 0-based `index`-th column. */
export function columnLetters(index: number): string {
  let n = index + 1;
  let out = "";
  while (n > 0) {
    const r = (n - 1) % 26;
    out = String.fromCharCode(65 + r) + out;
    n = Math.floor((n - 1) / 26);
  }
  return out;
}

/** One cell style as the server sends it (`styles[i]`; index 0 is the empty style). */
export interface XlsxCellStyle {
  bold?: boolean;
  italic?: boolean;
  underline?: boolean;
  strike?: boolean;
  color?: string;
  fill?: string;
  /** Points; absent when it is the workbook's own size. */
  fontSize?: number;
  align?: "left" | "center" | "right" | "justify";
  valign?: "top" | "center";
  wrap?: boolean;
  indent?: number;
  borderTop?: string;
  borderRight?: string;
  borderBottom?: string;
  borderLeft?: string;
}

/** What `GET …/xlsx-sheet` answers: one sheet, cut to the server's limits. The fields after
 * `truncatedColumns` describe how the sheet looks; an older server sends none of them. */
export interface XlsxSheet {
  sheets: string[];
  sheet: number;
  rows: (string | null)[][];
  columns: number;
  truncatedRows: boolean;
  truncatedColumns: boolean;
  /** The text the cell's number format shows, where it differs from `rows`. */
  display?: ((string | null)[] | null)[];
  styles?: XlsxCellStyle[];
  cellStyles?: (number[] | null)[];
  baseFontSize?: number;
  /** Pixels at 100%; null where the file sets no width. 0 is a hidden column. */
  colWidths?: (number | null)[];
  defaultColWidth?: number;
  /** Row index → pixels at 100%, for rows whose height is not the default. 0 is a hidden row. */
  rowHeights?: Record<string, number>;
  defaultRowHeight?: number;
  /** `[firstRow, firstCol, lastRow, lastCol]`, inclusive. */
  merges?: [number, number, number, number][];
  gridlines?: boolean;
}

/** The font size of an unstyled cell at 100%: a little under Excel's 11pt, as Slack draws it. */
export const XLSX_BASE_FONT_PX = 13;
export const XLSX_ZOOMS = [0.5, 0.75, 0.9, 1, 1.25, 1.5, 2] as const;

/** The text a cell shows: its formatted text if the format changed it, else its value. */
export function cellText(data: XlsxSheet, row: number, col: number): string {
  return data.display?.[row]?.[col] ?? data.rows[row]?.[col] ?? "";
}

export function cellStyle(data: XlsxSheet, row: number, col: number): XlsxCellStyle {
  const id = data.cellStyles?.[row]?.[col] ?? 0;
  return data.styles?.[id] ?? {};
}

/** Where cells sit, in pixels at `zoom`: column lefts and widths, row tops and heights. */
export interface SheetGeometry {
  widths: number[];
  lefts: number[];
  heights: number[];
  tops: number[];
  totalWidth: number;
  totalHeight: number;
}

/**
 * The sheet's geometry. A column keeps the width the file gives it; one the file leaves unset is sized
 * to its content like before (an export with no widths would otherwise cut every header to 64 px).
 * Rows take the file's heights, else its default.
 */
export function sheetGeometry(data: XlsxSheet, zoom: number): SheetGeometry {
  // Sized on the text shown, leaving out what spans several columns (a merged title).
  const wide = new Set((data.merges ?? []).filter((m) => m[3] > m[1]).map((m) => cellKey(m[0], m[1])));
  const sample = data.rows.slice(0, XLSX_WIDTH_SAMPLE_ROWS).map((row, r) =>
    row.map((v, c) => (wide.has(cellKey(r, c)) ? null : data.display?.[r]?.[c] ?? v)),
  );
  const auto = columnWidths(sample, data.columns);
  const fileWidths = data.colWidths;
  const widths: number[] = [];
  for (let c = 0; c < data.columns; c++) {
    const set = fileWidths?.[c];
    const px = set ?? (fileWidths ? Math.max(data.defaultColWidth ?? XLSX_MIN_COL_WIDTH, Math.min(auto[c]!, XLSX_MAX_COL_WIDTH)) : auto[c]!);
    widths.push(Math.round(px * zoom));
  }
  const lefts: number[] = [];
  let x = 0;
  for (const w of widths) { lefts.push(x); x += w; }
  const base = data.defaultRowHeight ?? 28;
  const heights: number[] = new Array(data.rows.length);
  const tops: number[] = new Array(data.rows.length);
  let y = 0;
  for (let r = 0; r < data.rows.length; r++) {
    const h = Math.round((data.rowHeights?.[r] ?? base) * zoom);
    heights[r] = h;
    tops[r] = y;
    y += h;
  }
  return { widths, lefts, heights, tops, totalWidth: x, totalHeight: y };
}

/** Merged areas by their top-left cell, and every other cell they cover. */
export interface MergeIndex {
  anchors: Map<string, { lastRow: number; lastCol: number }>;
  covered: Set<string>;
}

/** The key of a cell in a `MergeIndex`. */
export function cellKey(row: number, col: number): string {
  return row + "," + col;
}

export function mergeIndex(merges: XlsxSheet["merges"]): MergeIndex {
  const anchors = new Map<string, { lastRow: number; lastCol: number }>();
  const covered = new Set<string>();
  for (const [r0, c0, r1, c1] of merges ?? []) {
    anchors.set(cellKey(r0, c0), { lastRow: r1, lastCol: c1 });
    for (let r = r0; r <= r1; r++) {
      for (let c = c0; c <= c1; c++) if (r !== r0 || c !== c0) covered.add(cellKey(r, c));
    }
  }
  return { anchors, covered };
}

/** Rows a merged area starts on above `start` that still reach row `start`: they must be rendered
 * even when scrolled out, or the area's text disappears while the rest of it is on screen. */
export function mergeAnchorsAbove(merges: XlsxSheet["merges"], start: number): number[] {
  const out = new Set<number>();
  for (const [r0, , r1] of merges ?? []) if (r0 < start && r1 >= start) out.add(r0);
  return [...out];
}

/**
 * How many columns to the right a cell's text may spill into, as Excel lets unwrapped left-aligned text
 * run over empty neighbours: the following cells that are empty, not merged and visible, at most 8.
 */
export function spillColumns(data: XlsxSheet, row: number, col: number, merges: MergeIndex, widths: number[]): number {
  const style = cellStyle(data, row, col);
  if (style.wrap || (style.align && style.align !== "left" && style.align !== "justify")) return 0;
  let n = 0;
  for (let c = col + 1; c < data.columns && n < 8; c++) {
    if (cellText(data, row, c) !== "" || merges.covered.has(cellKey(row, c)) || merges.anchors.has(cellKey(row, c))) break;
    if (widths[c] === 0) break;
    n++;
  }
  return n;
}

/** Which of a cell's border sides it draws: a top or left border is left to the neighbour that already
 * draws the same line as its bottom or right one, so shared edges are drawn once. */
export function ownBorders(data: XlsxSheet, row: number, col: number): Pick<XlsxCellStyle, "borderTop" | "borderRight" | "borderBottom" | "borderLeft"> {
  const s = cellStyle(data, row, col);
  return {
    borderTop: s.borderTop && !(row > 0 && cellStyle(data, row - 1, col).borderBottom) ? s.borderTop : undefined,
    borderLeft: s.borderLeft && !(col > 0 && cellStyle(data, row, col - 1).borderRight) ? s.borderLeft : undefined,
    borderRight: s.borderRight,
    borderBottom: s.borderBottom,
  };
}

/** A cell's font size in pixels at `zoom`. */
export function fontPx(style: XlsxCellStyle, baseFontSize: number | undefined, zoom: number): number {
  const scale = style.fontSize && baseFontSize ? style.fontSize / baseFontSize : 1;
  return Math.round(XLSX_BASE_FONT_PX * scale * zoom * 10) / 10;
}

/**
 * Where the value popover goes in the grid's own coordinates: under the cell, kept inside the part of
 * the grid on screen (`viewLeft`…`viewLeft + viewWidth`) with an 8 px margin.
 */
export function popoverPlacement(
  cell: { left: number; top: number; width: number; height: number },
  view: { left: number; width: number },
  popWidth: number,
): { left: number; top: number; width: number } {
  const width = Math.max(160, Math.min(popWidth, view.width - 16));
  const min = view.left + 8;
  const max = view.left + view.width - width - 8;
  return { left: Math.round(Math.max(min, Math.min(cell.left, max))), top: cell.top + cell.height + 4, width };
}

/** A next zoom step from `zoom` in `direction` (+1 or -1), held to the steps offered. */
export function stepZoom(zoom: number, direction: 1 | -1): number {
  const i = XLSX_ZOOMS.findIndex((z) => z >= zoom - 1e-9);
  const at = i === -1 ? XLSX_ZOOMS.length - 1 : i;
  const next = XLSX_ZOOMS[Math.max(0, Math.min(XLSX_ZOOMS.length - 1, at + direction))]!;
  return next;
}
