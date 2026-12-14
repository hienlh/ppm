import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { defaultRangeExtractor, useVirtualizer, type Range } from "@tanstack/react-virtual";
import { Loader2, FileWarning, X } from "@/lib/icons";
import { api, ApiError, projectUrl } from "@/lib/api-client";
import {
  XLSX_ZOOMS,
  cellKey,
  cellStyle,
  cellText,
  columnLetters,
  fontPx,
  mergeAnchorsAbove,
  mergeIndex,
  ownBorders,
  popoverPlacement,
  sheetAfterError,
  sheetGeometry,
  spillColumns,
  stepZoom,
  type XlsxSheet,
} from "@/lib/xlsx-preview-model";

interface XlsxPreviewProps {
  filePath: string;
  projectName?: string;
}

const HEADER_HEIGHT = 22;
const ROW_NUMBER_WIDTH = 44;
const POPOVER_WIDTH = 320;
/** The sheet is drawn on white paper whatever the theme, as Excel and Slack do: the file's own colours
 * assume it. Calibri first, which the file's column widths are measured in. */
const GRID_FONT = 'Calibri, Carlito, "Segoe UI", Roboto, Arial, var(--font-sans), sans-serif';
const PAPER = "#ffffff";
const INK = "#1f1f1f";
const GRID_LINE = "#e3e3e3";
const HEADER_BG = "#f3f3f3";
const HEADER_LINE = "#d0d0d0";
const HEADER_INK = "#616161";
const HEADER_PICKED = "#dde7f6";
const PICK = "#1a73e8";

function sheetUrl(filePath: string, projectName: string | undefined, sheet: number): string {
  const isExternal = /^(\/|[A-Za-z]:[/\\])/.test(filePath);
  const base = isExternal ? "/api/fs/xlsx-sheet" : `${projectUrl(projectName!)}/files/xlsx-sheet`;
  return `${base}?path=${encodeURIComponent(filePath)}&sheet=${sheet}`;
}

/** The picked cell and where its value popover sits, in the grid body's coordinates. */
interface Picked {
  row: number;
  col: number;
  left: number;
  top: number;
  width: number;
  above: boolean;
}

/** Read-only preview of an .xlsx/.xlsm: one sheet at a time, read and cut to size by the server, drawn
 * with the file's own widths, heights, styles, number formats and merged cells. */
export function XlsxPreview({ filePath, projectName }: XlsxPreviewProps) {
  const [data, setData] = useState<XlsxSheet | null>(null);
  /** The sheet being loaded after a tab was picked; lit until it loads or fails. */
  const [pending, setPending] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [picked, setPicked] = useState<Picked | null>(null);
  const [zoom, setZoom] = useState(1);
  const scrollRef = useRef<HTMLDivElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  /** Only the latest request's answer is applied. */
  const requestRef = useRef(0);
  const shownRef = useRef<number>(0);
  shownRef.current = data?.sheet ?? 0;
  const pendingRef = useRef<number | null>(null);
  pendingRef.current = pending;

  const fetchSheet = useCallback(
    (target: number, quiet: boolean) => {
      const id = ++requestRef.current;
      if (!quiet) setPending(target);
      setLoading(true);
      api
        .get<XlsxSheet>(sheetUrl(filePath, projectName, target))
        .then((d) => {
          if (id !== requestRef.current) return;
          if (d.sheet !== shownRef.current) setPicked(null);
          setData(d);
          setError(null);
          setPending(null);
          setLoading(false);
        })
        .catch((err) => {
          if (id !== requestRef.current) return;
          const instead = sheetAfterError(err instanceof ApiError ? err.status : undefined, target);
          if (instead !== null) { fetchSheet(instead, quiet); return; }
          // Keep the sheet on screen (and its tab lit); the next change of the file tries again.
          setError(err instanceof Error ? err.message : "Failed to read workbook");
          setPending(null);
          setLoading(false);
        });
    },
    [filePath, projectName],
  );

  useEffect(() => {
    setData(null);
    setPicked(null);
    setError(null);
    fetchSheet(0, false);
    return () => { requestRef.current++; };
  }, [fetchSheet]);

  // Reload on change of this file, keeping the sheet on screen.
  useEffect(() => {
    const handler = (e: Event) => {
      const detail = (e as CustomEvent).detail;
      if (detail.projectName !== projectName || detail.path !== filePath) return;
      // A tab picked but not loaded yet is still the one wanted.
      const wanted = pendingRef.current;
      fetchSheet(wanted ?? shownRef.current, wanted === null);
    };
    window.addEventListener("file:changed", handler);
    return () => window.removeEventListener("file:changed", handler);
  }, [filePath, projectName, fetchSheet]);

  const rows = data?.rows ?? [];
  const geo = useMemo(
    () => sheetGeometry(data ?? { sheets: [], sheet: 0, rows: [], columns: 0, truncatedRows: false, truncatedColumns: false }, zoom),
    [data, zoom],
  );
  const merges = useMemo(() => mergeIndex(data?.merges), [data]);
  const width = ROW_NUMBER_WIDTH + geo.totalWidth;
  const gridlines = data?.gridlines !== false;

  const rangeExtractor = useCallback(
    (range: Range) => {
      const base = defaultRangeExtractor(range);
      const extra = mergeAnchorsAbove(data?.merges, range.startIndex);
      return extra.length === 0 ? base : [...new Set([...extra, ...base])].sort((a, b) => a - b);
    },
    [data],
  );
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (i) => geo.heights[i] ?? 20,
    rangeExtractor,
    overscan: 20,
  });
  // New heights (another sheet, another zoom) replace every cached row size.
  useEffect(() => { virtualizer.measure(); }, [geo, virtualizer]);

  // A different sheet starts at its top-left corner.
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0, left: 0 });
  }, [data?.sheet]);

  // The popover takes focus when it opens and closes on Escape; while it is open, that Escape is
  // its own and goes no further (a surrounding window or dialog must not close with it).
  useEffect(() => {
    if (!picked) return;
    popoverRef.current?.focus({ preventScroll: true });
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      setPicked(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [picked]);

  // Ctrl/Cmd + wheel (a trackpad pinch) zooms the sheet rather than the page.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    let pending = 0;
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      pending += e.deltaY;
      if (Math.abs(pending) < 40) return;
      const dir = pending > 0 ? -1 : 1;
      pending = 0;
      setPicked(null);
      setZoom((z) => stepZoom(z, dir));
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [data !== null]);

  const pick = useCallback(
    (row: number, col: number, box: { left: number; top: number; width: number; height: number }) => {
      if (picked && picked.row === row && picked.col === col) { setPicked(null); return; }
      const el = scrollRef.current;
      const viewLeft = el?.scrollLeft ?? 0;
      const viewWidth = el?.clientWidth ?? POPOVER_WIDTH + 16;
      const place = popoverPlacement(box, { left: viewLeft, width: viewWidth }, POPOVER_WIDTH);
      // A cell low on screen gets its popover above it, so it never opens out of sight.
      const bottomOnScreen = box.top + box.height + HEADER_HEIGHT - (el?.scrollTop ?? 0);
      const above = !!el && bottomOnScreen > el.clientHeight * 0.6 && box.top > 0;
      setPicked({ row, col, left: place.left, top: above ? box.top - 4 : place.top, width: place.width, above });
    },
    [picked],
  );

  if (!data && loading) {
    return (
      <div className="flex items-center justify-center h-full gap-2 text-text-secondary">
        <Loader2 className="size-5 animate-spin" />
        <span className="text-sm">Reading workbook...</span>
      </div>
    );
  }

  if (!data) {
    return (
      <div className="flex flex-col items-center justify-center h-full gap-3 text-text-secondary px-6 text-center">
        <FileWarning className="size-10 text-text-subtle" />
        <p className="text-sm">Failed to load workbook.</p>
        <p className="text-xs text-text-subtle">{error}</p>
      </div>
    );
  }

  const litSheet = pending ?? data.sheet;
  const columns = data.columns;
  const notices = [
    data.truncatedRows && `Showing the first ${rows.length.toLocaleString()} rows`,
    data.truncatedColumns && `Showing the first ${columns} columns`,
  ].filter(Boolean);
  const pickedRaw = picked ? rows[picked.row]?.[picked.col] ?? "" : "";
  const pickedShown = picked ? cellText(data, picked.row, picked.col) : "";

  const renderCell = (r: number, c: number, rowHeight: number) => {
    const key = cellKey(r, c);
    if (geo.widths[c] === 0 || merges.covered.has(key)) return null;
    const anchor = merges.anchors.get(key);
    let w = geo.widths[c]!;
    let h = rowHeight;
    if (anchor) {
      w = geo.lefts[anchor.lastCol]! + geo.widths[anchor.lastCol]! - geo.lefts[c]!;
      h = geo.tops[anchor.lastRow]! + geo.heights[anchor.lastRow]! - geo.tops[r]!;
    }
    const text = cellText(data, r, c);
    const s = cellStyle(data, r, c);
    const borders = ownBorders(data, r, c);
    const spill = text && !anchor ? spillColumns(data, r, c, merges, geo.widths) : 0;
    let textWidth = w;
    for (let k = 1; k <= spill; k++) textWidth += geo.widths[c + k]!;
    const pad = Math.max(2, Math.round(3 * zoom));
    const isPicked = picked?.row === r && picked.col === c;
    const box: CSSProperties = {
      left: ROW_NUMBER_WIDTH + geo.lefts[c]!,
      width: w,
      height: h,
      background: s.fill,
      boxShadow: gridlines && !s.fill ? `inset -1px -1px 0 ${GRID_LINE}` : undefined,
      zIndex: anchor || spill ? 1 : undefined,
      alignItems: s.valign === "top" ? "flex-start" : s.valign === "center" ? "center" : "flex-end",
      justifyContent: s.align === "center" ? "center" : s.align === "right" ? "flex-end" : "flex-start",
      paddingLeft: pad + (s.indent ?? 0) * Math.round(9 * zoom),
      paddingRight: pad,
      color: s.color,
      fontSize: fontPx(s, data.baseFontSize, zoom),
      fontWeight: s.bold ? 700 : undefined,
      fontStyle: s.italic ? "italic" : undefined,
      textDecoration: [s.underline && "underline", s.strike && "line-through"].filter(Boolean).join(" ") || undefined,
      overflow: spill ? "visible" : "hidden",
    };
    const hasBorder = borders.borderTop || borders.borderRight || borders.borderBottom || borders.borderLeft;
    return (
      <div
        key={c}
        data-cell={`${columnLetters(c)}${r + 1}`}
        onClick={(e) => {
          e.stopPropagation();
          pick(r, c, { left: ROW_NUMBER_WIDTH + geo.lefts[c]!, top: geo.tops[r]!, width: w, height: h });
        }}
        className="absolute top-0 flex cursor-cell"
        style={box}
      >
        {text && (
          <span
            className={s.wrap ? "block w-full max-h-full overflow-hidden whitespace-pre-wrap break-words" : "block overflow-hidden text-ellipsis whitespace-pre"}
            style={{
              lineHeight: 1.25,
              textAlign: s.align === "center" ? "center" : s.align === "right" ? "right" : "left",
              ...(s.wrap ? {} : { maxWidth: textWidth - pad * 2, flexShrink: spill ? 0 : 1 }),
            }}
          >
            {text}
          </span>
        )}
        {hasBorder && <span aria-hidden className="pointer-events-none absolute inset-0" style={borders} />}
        {isPicked && <span aria-hidden className="pointer-events-none absolute inset-0 z-[2]" style={{ outline: `2px solid ${PICK}`, outlineOffset: -1 }} />}
      </div>
    );
  };

  return (
    <div className="flex flex-col h-full min-h-0">
      {error && (
        <div role="alert" data-testid="xlsx-error" className="shrink-0 px-3 py-1.5 text-xs text-error bg-background border-b border-border">
          {error}
        </div>
      )}
      {notices.length > 0 && (
        <div className="shrink-0 px-3 py-1.5 text-xs text-text-secondary bg-muted/50 border-b border-border">
          {notices.join(" · ")}
        </div>
      )}

      <div
        ref={scrollRef}
        data-testid="xlsx-grid"
        className="relative flex-1 min-h-0 overflow-auto"
        style={{ background: PAPER, color: INK, fontFamily: GRID_FONT }}
        onClick={() => setPicked(null)}
      >
        {rows.length === 0 ? (
          <div className="flex items-center justify-center h-full text-sm" style={{ color: HEADER_INK }}>Empty sheet</div>
        ) : (
          <div style={{ width, minWidth: "100%" }}>
            <div className="sticky top-0 z-[3]" style={{ height: HEADER_HEIGHT, width, background: HEADER_BG }}>
              <div
                className="sticky left-0 z-[4] h-full"
                style={{ width: ROW_NUMBER_WIDTH, background: HEADER_BG, boxShadow: `inset -1px -1px 0 ${HEADER_LINE}` }}
              />
              {geo.widths.map((w, c) =>
                w === 0 ? null : (
                  <div
                    key={c}
                    className="absolute top-0 flex items-center justify-center select-none text-[11px]"
                    style={{
                      left: ROW_NUMBER_WIDTH + geo.lefts[c]!,
                      width: w,
                      height: HEADER_HEIGHT,
                      color: HEADER_INK,
                      background: picked?.col === c ? HEADER_PICKED : undefined,
                      boxShadow: `inset -1px -1px 0 ${HEADER_LINE}`,
                    }}
                  >
                    {columnLetters(c)}
                  </div>
                ),
              )}
            </div>
            <div style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
              {virtualizer.getVirtualItems().map((v) => {
                const r = v.index;
                const h = geo.heights[r]!;
                if (h === 0) return null;
                return (
                  <div key={r} className="absolute left-0" style={{ top: 0, height: h, width, transform: `translateY(${v.start}px)` }}>
                    <div
                      className="sticky left-0 z-[2] flex items-center justify-end pr-1.5 select-none text-[11px]"
                      style={{
                        width: ROW_NUMBER_WIDTH,
                        height: h,
                        color: HEADER_INK,
                        background: picked?.row === r ? HEADER_PICKED : HEADER_BG,
                        boxShadow: `inset -1px -1px 0 ${HEADER_LINE}`,
                      }}
                    >
                      {r + 1}
                    </div>
                    {Array.from({ length: columns }, (_, c) => renderCell(r, c, h))}
                  </div>
                );
              })}
              {picked && (
                <div
                  role="dialog"
                  aria-label={`Cell ${columnLetters(picked.col)}${picked.row + 1}`}
                  data-testid="xlsx-cell-popover"
                  ref={popoverRef}
                  tabIndex={-1}
                  onClick={(e) => e.stopPropagation()}
                  className="absolute z-30 outline-none rounded-md border border-border bg-popover text-popover-foreground shadow-lg font-sans"
                  style={{ left: picked.left, top: picked.top, width: picked.width, transform: picked.above ? "translateY(-100%)" : undefined }}
                >
                  <div className="flex items-center gap-2 pl-2.5 border-b border-border">
                    <span data-testid="xlsx-cell-ref" className="font-mono text-xs text-text-secondary">
                      {columnLetters(picked.col)}{picked.row + 1}
                    </span>
                    <span className="flex-1" />
                    <button
                      type="button"
                      aria-label="Close"
                      onClick={() => setPicked(null)}
                      className="flex items-center justify-center size-7 pointer-coarse:size-11 text-text-secondary hover:text-foreground"
                    >
                      <X className="size-3.5" />
                    </button>
                  </div>
                  <div
                    data-testid="xlsx-cell-value"
                    className="px-2.5 py-2 max-h-48 overflow-auto whitespace-pre-wrap break-words select-text text-sm"
                  >
                    {pickedShown || <span className="text-text-subtle select-none">Empty cell</span>}
                  </div>
                  {pickedRaw && pickedRaw !== pickedShown && (
                    <div data-testid="xlsx-cell-raw" className="px-2.5 pb-2 -mt-1 text-xs text-text-secondary">
                      Value <span className="font-mono select-text">{pickedRaw}</span>
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
        )}
      </div>

      <div className="shrink-0 flex border-t border-border bg-muted/30">
        <label className="shrink-0 flex items-center border-r border-border">
          <span className="sr-only">Zoom</span>
          <select
            data-testid="xlsx-zoom"
            value={zoom}
            onChange={(e) => { setPicked(null); setZoom(Number(e.target.value)); }}
            className="min-h-8 pointer-coarse:min-h-11 px-2 text-xs bg-transparent text-text-secondary cursor-pointer"
          >
            {XLSX_ZOOMS.map((z) => (
              <option key={z} value={z}>{Math.round(z * 100)}%</option>
            ))}
          </select>
        </label>
        {data.sheets.length > 0 && (
          <div className="flex-1 min-w-0 flex overflow-x-auto" role="tablist" aria-label="Sheets">
            {data.sheets.map((name, i) => (
              <button
                key={i}
                type="button"
                role="tab"
                aria-selected={i === litSheet}
                onClick={() => { if (i !== litSheet) fetchSheet(i, false); }}
                className={`shrink-0 min-h-8 pointer-coarse:min-h-11 px-4 text-xs whitespace-nowrap border-r border-border ${
                  i === litSheet ? "bg-background text-foreground font-semibold" : "text-text-secondary hover:bg-muted/50"
                }`}
              >
                {name || `Sheet ${i + 1}`}
              </button>
            ))}
            {loading && <Loader2 className="size-4 animate-spin self-center mx-3 text-text-secondary" />}
          </div>
        )}
      </div>
    </div>
  );
}
