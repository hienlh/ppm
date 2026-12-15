/** Pure grid-template builder for the process table. No React, so the visibility
 *  rules (which optional columns exist, which one survives below `@lg`) and the
 *  user-resized widths are unit-testable without mounting a component.
 *
 *  Two responsive templates are computed up front and switched via CSS custom
 *  properties + a `@lg:` Tailwind class (see `PROCESS_ROW_GRID_CLASS` below) —
 *  Tailwind's arbitrary-value scan only needs the class NAME to be a static
 *  string; the var() value itself can vary at runtime. */
import type { CSSProperties } from "react";
import type { ProcessColumnAvailability, SortKey } from "../../../types/system-metrics";

export type OptionalColumnKey = "swap" | "disk" | "gpu" | "net";
/** Every column whose width the user can drag. The name column takes the rest. */
export type ResizableColumnKey = "cpu" | "ram" | OptionalColumnKey;

/** Alias kept local so call sites don't need to know the exact server-contract
 *  type name — this module only cares about the three boolean flags. */
export type ProcessColumnsFlags = ProcessColumnAvailability;

/** px overrides from a drag; missing keys fall back to `DEFAULT_COLUMN_WIDTH`. */
export type ColumnWidths = Partial<Record<ResizableColumnKey, number>>;

/** Mission Center's own order on both its tables: Memory, Swap, then the rest. */
const OPTIONAL_COLUMN_ORDER: OptionalColumnKey[] = ["swap", "disk", "gpu", "net"];

/** Disk/Net cells show two values ("↓ read ↑ write"); GPU shows one composite
 *  ("12% · 1.1 GB") and fits narrower. */
export const DEFAULT_COLUMN_WIDTH: Record<ResizableColumnKey, number> = {
  cpu: 64,
  ram: 80,
  swap: 80,
  disk: 120,
  gpu: 90,
  net: 120,
};
/** Drag bounds: below 48px a "1.2 MB/s" no longer fits; above 400px the name
 *  column starves in a default-size window. */
export const MIN_COLUMN_WIDTH = 48;
export const MAX_COLUMN_WIDTH = 400;

const NAME_TRACK = "minmax(0,1fr)";
const KILL_TRACK = "44px";

export interface ProcessGridResult {
  /** Grid template for `@lg` and up: Name/CPU/RAM + every enabled optional column
   *  in a fixed order + kill button. */
  wideTemplate: string;
  /** Grid template below `@lg`: Name/CPU/RAM + AT MOST the one optional column
   *  currently sorted by (if enabled) + kill button. */
  narrowTemplate: string;
  /** Which optional columns are enabled at all (host can measure them). */
  columns: ProcessColumnsFlags;
  /** The single optional column visible below `@lg`, or null when the current
   *  sort isn't on an optional column (or that column isn't enabled). */
  narrowExtra: OptionalColumnKey | null;
}

function isOptionalColumnKey(key: SortKey): key is OptionalColumnKey {
  return key === "swap" || key === "disk" || key === "gpu" || key === "net";
}

export function clampColumnWidth(px: number): number {
  return Math.round(Math.min(MAX_COLUMN_WIDTH, Math.max(MIN_COLUMN_WIDTH, px)));
}

export function columnWidthPx(key: ResizableColumnKey, widths: ColumnWidths): number {
  const w = widths[key];
  return typeof w === "number" && Number.isFinite(w) ? clampColumnWidth(w) : DEFAULT_COLUMN_WIDTH[key];
}

export function buildProcessGrid(
  columns: ProcessColumnsFlags,
  sortKey: SortKey,
  widths: ColumnWidths = {},
): ProcessGridResult {
  const enabled = OPTIONAL_COLUMN_ORDER.filter((k) => columns[k]);
  const narrowExtra = isOptionalColumnKey(sortKey) && columns[sortKey] ? sortKey : null;
  const track = (k: ResizableColumnKey) => `${columnWidthPx(k, widths)}px`;
  const base = [NAME_TRACK, track("cpu"), track("ram")];

  const wideTemplate = [...base, ...enabled.map(track), KILL_TRACK].join(" ");
  const narrowTemplate = [...base, ...(narrowExtra ? [track(narrowExtra)] : []), KILL_TRACK].join(" ");

  return { wideTemplate, narrowTemplate, columns, narrowExtra };
}

/** Static class names (Tailwind can see both arbitrary-value strings at build
 *  time); the actual template text is supplied per-render via the two CSS
 *  custom properties in `gridCssVars`. */
export const PROCESS_ROW_GRID_CLASS = "grid-cols-[var(--sysmon-grid-n)] @lg:grid-cols-[var(--sysmon-grid-w)]";

/** The scrolling body reserves a scrollbar gutter on its right; the header and the
 *  Total row do not scroll, so without the same reservation their columns sit one
 *  scrollbar-width to the right of the rows'. `overflow-hidden` makes them scroll
 *  containers, which is what lets `scrollbar-gutter` apply to them. */
export const PROCESS_TABLE_GUTTER_CLASS = "[scrollbar-gutter:stable]";
export const PROCESS_TABLE_FIXED_ROW_CLASS = "overflow-hidden [scrollbar-gutter:stable]";

export function gridCssVars(grid: ProcessGridResult): CSSProperties {
  return {
    "--sysmon-grid-n": grid.narrowTemplate,
    "--sysmon-grid-w": grid.wideTemplate,
  } as CSSProperties;
}

/** Visibility className for an optional column's cell: always visible when it is
 *  the narrow-mode survivor, otherwise hidden below `@lg` and shown at `@lg`+.
 *  Caller must only render the cell at all when `columns[key]` is true — when
 *  disabled, the column has no track in either template. */
export function optionalCellClassName(grid: ProcessGridResult, key: OptionalColumnKey): string {
  return grid.narrowExtra === key ? "block" : "hidden @lg:block";
}
