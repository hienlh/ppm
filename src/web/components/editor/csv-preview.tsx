import { useState, useMemo, useRef, useCallback, useEffect } from "react";
import {
  useReactTable,
  getCoreRowModel,
  getSortedRowModel,
  flexRender,
  type ColumnDef,
  type SortingState,
} from "@tanstack/react-table";
import { useVirtualizer, type VirtualItem } from "@tanstack/react-virtual";
import { getView, setView } from "@/lib/tab-view-memory";
import { parseCsv, serializeCsv } from "@/lib/csv-parser";
import { ArrowUp, ArrowDown } from "@/lib/icons";
import { csvColumnWidths, estimateTextWidth, numericColumns, type MeasureText } from "@/lib/csv-preview-model";

/** Measures text in the grid's font with a canvas, or guesses when there is none (tests). */
function canvasMeasure(): MeasureText {
  const ctx = typeof document === "undefined" ? null : document.createElement("canvas").getContext?.("2d");
  if (!ctx) return estimateTextWidth;
  const family = getComputedStyle(document.body).getPropertyValue("--font-sans").trim() || "system-ui, sans-serif";
  ctx.font = "12px " + family;
  // 12% over the canvas: the web font may not be loaded yet when this runs, and cells draw digits
  // tabular (wider than the canvas's proportional ones). Never under the per-character guess.
  return (text) => Math.max(ctx.measureText(text).width * 1.12, estimateTextWidth(text));
}

interface CsvPreviewProps {
  content: string;
  onContentChange: (csv: string) => void;
  wordWrap?: boolean;
  /** Where to keep the measured row heights: without them a kept scroll offset lands rows away. */
  view?: { tabId: string; key: string };
}

export function CsvPreview({ content, onContentChange, wordWrap, view }: CsvPreviewProps) {
  const parsed = useMemo(() => parseCsv(content), [content]);
  const [rows, setRows] = useState<string[][]>(() => parsed.rows);
  const [sorting, setSorting] = useState<SortingState>([]);
  const scrollRef = useRef<HTMLDivElement>(null);
  const internalEditRef = useRef(false);

  // Sync when content changes externally (e.g. file reload) — skip if we triggered it
  useEffect(() => {
    if (internalEditRef.current) {
      internalEditRef.current = false;
      return;
    }
    setRows(parsed.rows);
  }, [parsed.rows]);

  const headers = parsed.headers;
  // Sized and typed from the file as loaded; an edit does not reflow the columns under the cursor.
  const widths = useMemo(() => csvColumnWidths(parsed.headers, parsed.rows, canvasMeasure()), [parsed]);
  const numeric = useMemo(() => numericColumns(parsed.headers.length, parsed.rows), [parsed]);

  const updateCell = useCallback(
    (rowIndex: number, colIndex: number, value: string) => {
      setRows((prev) => {
        const next = prev.map((r, i) => (i === rowIndex ? [...r] : r));
        next[rowIndex]![colIndex] = value;
        internalEditRef.current = true;
        onContentChange(serializeCsv(headers, next));
        return next;
      });
    },
    [headers, onContentChange],
  );

  const columns = useMemo<ColumnDef<string[], string>[]>(
    () =>
      headers.map((h, i) => ({
        id: `col-${i}`,
        header: h || `Column ${i + 1}`,
        accessorFn: (row: string[]) => row[i] ?? "",
        cell: ({ row, getValue }) => (
          <CsvCell
            value={getValue()}
            onSave={(v) => updateCell(row.index, i, v)}
            wordWrap={wordWrap}
          />
        ),
        size: widths[i] ?? 150,
        minSize: 48,
        meta: { numeric: numeric[i] ?? false },
      })),
    [headers, updateCell, wordWrap, widths, numeric],
  );

  const table = useReactTable({
    data: rows,
    columns,
    state: { sorting },
    onSortingChange: setSorting,
    getCoreRowModel: getCoreRowModel(),
    getSortedRowModel: getSortedRowModel(),
    enableColumnResizing: true,
    columnResizeMode: "onChange",
  });

  const { rows: tableRows } = table.getRowModel();

  const [keptSizes] = useState(() => view && getView<VirtualItem[]>(view.tabId, view.key));
  const virtualizer = useVirtualizer({
    initialMeasurementsCache: keptSizes ?? [],
    count: tableRows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 32,
    overscan: 20,
  });
  useEffect(() => {
    if (!view) return;
    return () => setView(view.tabId, view.key, virtualizer.takeSnapshot());
  }, [view?.tabId, view?.key, virtualizer]);

  if (headers.length === 0) {
    return (
      <div className="flex items-center justify-center h-full text-muted-foreground text-sm">
        Empty CSV file
      </div>
    );
  }

  return (
    <div ref={scrollRef} className="flex-1 overflow-auto" data-kept-scroller>
      <table className="w-full text-xs font-sans border-collapse">
        <thead className="sticky top-0 bg-background z-10 border-b border-border block">
          {table.getHeaderGroups().map((hg) => (
            <tr key={hg.id} className="flex w-full">
              {hg.headers.map((header) => (
                <th
                  key={header.id}
                  className={`relative px-2 py-1.5 font-semibold text-foreground/80 bg-muted/40 select-none cursor-pointer hover:bg-muted/60 border-r border-border last:border-r-0 ${
                    isNumericColumn(header.column.columnDef) ? "text-right" : "text-left"
                  }`}
                  style={{ width: header.getSize(), minWidth: header.getSize() }}
                  onClick={header.column.getToggleSortingHandler()}
                >
                  <div className={`flex items-center gap-1 ${isNumericColumn(header.column.columnDef) ? "flex-row-reverse" : ""}`}>
                    <span className="truncate">
                      {flexRender(header.column.columnDef.header, header.getContext())}
                    </span>
                    {header.column.getIsSorted() === "asc" && <ArrowUp className="size-3 shrink-0" />}
                    {header.column.getIsSorted() === "desc" && <ArrowDown className="size-3 shrink-0" />}
                  </div>
                  {/* Resize handle */}
                  <div
                    onMouseDown={header.getResizeHandler()}
                    onTouchStart={header.getResizeHandler()}
                    onClick={(e) => e.stopPropagation()}
                    className="absolute right-0 top-0 h-full w-1 cursor-col-resize hover:bg-primary/50 active:bg-primary"
                  />
                </th>
              ))}
            </tr>
          ))}
        </thead>
        <tbody style={{ height: virtualizer.getTotalSize(), position: "relative", display: "block" }}>
          {virtualizer.getVirtualItems().map((vRow) => {
            const row = tableRows[vRow.index]!;
            return (
              <tr
                key={row.id}
                data-index={vRow.index}
                ref={(node) => virtualizer.measureElement(node)}
                style={{
                  position: "absolute",
                  top: 0,
                  left: 0,
                  width: "100%",
                  transform: `translateY(${vRow.start}px)`,
                  display: "flex",
                }}
              >
                {row.getVisibleCells().map((cell) => (
                  <td
                    key={cell.id}
                    className={`px-2 py-1 border-b border-border/50 border-r border-r-border/30 last:border-r-0 ${wordWrap ? "whitespace-pre-wrap break-words" : "truncate"} ${
                      isNumericColumn(cell.column.columnDef) ? "text-right tabular-nums" : ""
                    }`}
                    style={{ width: cell.column.getSize(), minWidth: cell.column.getSize() }}
                  >
                    {flexRender(cell.column.columnDef.cell, cell.getContext())}
                  </td>
                ))}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

function isNumericColumn(def: ColumnDef<string[], string>): boolean {
  return (def.meta as { numeric?: boolean } | undefined)?.numeric === true;
}

function CsvCell({ value, onSave, wordWrap }: { value: string; onSave: (v: string) => void; wordWrap?: boolean }) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(value);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  // Auto-resize textarea to fit content
  const autoResize = useCallback((el: HTMLTextAreaElement | null) => {
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${el.scrollHeight}px`;
  }, []);

  useEffect(() => {
    if (editing && textareaRef.current) {
      textareaRef.current.focus();
      autoResize(textareaRef.current);
    }
  }, [editing, autoResize]);

  if (!editing) {
    return (
      <span
        className={`block cursor-text ${wordWrap ? "whitespace-pre-wrap break-words" : "truncate"}`}
        onClick={() => {
          setDraft(value);
          setEditing(true);
        }}
      >
        {value || "\u00A0"}
      </span>
    );
  }

  const isMultiline = draft.includes("\n");

  return (
    <textarea
      ref={textareaRef}
      className="w-full bg-transparent outline-none border border-primary/50 rounded text-xs font-sans resize-none p-0.5 [text-align:inherit]"
      style={{ minHeight: isMultiline ? 48 : 20 }}
      rows={1}
      value={draft}
      onChange={(e) => {
        setDraft(e.target.value);
        autoResize(e.target);
      }}
      onBlur={() => {
        setEditing(false);
        if (draft !== value) onSave(draft);
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter" && !e.shiftKey) {
          // Enter = save, Shift+Enter = newline
          e.preventDefault();
          setEditing(false);
          if (draft !== value) onSave(draft);
        } else if (e.key === "Escape") {
          setEditing(false);
          setDraft(value);
        }
      }}
    />
  );
}
