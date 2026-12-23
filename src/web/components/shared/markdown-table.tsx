/**
 * A chat's table (ppm/289): a frame that scrolls sideways, keeps its first column in view and says
 * how many columns are still out of sight. On a phone a wide one is drawn as a block per row, by
 * the styles under `.md-table[data-stack]` in `globals.css`.
 */
import { useEffect, useRef, type CSSProperties, type ReactNode } from "react";
import { ArrowRight } from "@/lib/icons";
import { watchSize } from "@/lib/watch-size";

export function ChatTable({ cols, children, tableProps }: {
  cols: number;
  children: ReactNode;
  tableProps: Record<string, unknown>;
}) {
  const rootRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const countRef = useRef<HTMLSpanElement>(null);

  // Written to the DOM, not to React state: a long chat holds many tables, and a scroll should
  // not draw one again.
  const measure = () => {
    const root = rootRef.current;
    const scroller = scrollRef.current;
    const table = scroller?.querySelector("table");
    if (!root || !scroller || !table) return;
    const hidden = scroller.scrollWidth - scroller.clientWidth;
    const over = hidden > 1;
    root.toggleAttribute("data-over", over);
    root.toggleAttribute("data-more", over && hidden - scroller.scrollLeft > 2);
    // Pinned only while the first column leaves room to see the others go past.
    const first = table.rows[0]?.cells[0];
    root.toggleAttribute("data-pin", over && !!first && first.offsetWidth <= scroller.clientWidth * 0.45);
    if (!over || !countRef.current) return;
    const right = scroller.getBoundingClientRect().right;
    const n = [...(table.rows[0]?.cells ?? [])].filter((c) => c.getBoundingClientRect().right > right + 2).length;
    if (n > 0) countRef.current.textContent = n + (n === 1 ? " more column" : " more columns");
  };

  useEffect(() => {
    const scroller = scrollRef.current;
    const table = scroller?.querySelector("table");
    if (!scroller || !table) return;
    const stopScroller = watchSize(scroller, measure);
    const stopTable = watchSize(table, measure);
    return () => { stopScroller(); stopTable(); };
    // `measure` reads only refs.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div ref={rootRef} className="md-table" data-cols={cols} data-stack={"data-stack" in tableProps ? "" : undefined}
      style={{ "--cols": cols } as CSSProperties}>
      <div className="md-table-in">
        <div ref={scrollRef} className="md-table-scroll" tabIndex={0} onScroll={measure}>
          <table {...tableProps}>{children}</table>
        </div>
      </div>
      <div className="md-table-note" aria-hidden="true">
        <span ref={countRef} />
        <ArrowRight className="size-3.5" />
      </div>
    </div>
  );
}
