/**
 * The .xlsx preview draws a sheet the way the file says it looks: the server's number-format text,
 * fills, fonts, alignment, borders, column widths, row heights and merged cells, on a proportional font.
 * A tapped cell shows its full value in a popover instead of the old always-on "Tap a cell" bar.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom.tsx";
import {
  cellText,
  fontPx,
  mergeAnchorsAbove,
  mergeIndex,
  ownBorders,
  popoverPlacement,
  sheetGeometry,
  spillColumns,
  stepZoom,
  type XlsxSheet,
} from "../../src/web/lib/xlsx-preview-model";

installDom();
// happy-dom lays nothing out, so the row virtualizer would see a 0 px tall grid and draw no rows.
const proto = (globalThis as unknown as { HTMLElement: typeof HTMLElement }).HTMLElement.prototype;
const restore: [string, PropertyDescriptor | undefined][] = [];
for (const [name, px] of [["offsetHeight", 600], ["offsetWidth", 800]] as const) {
  const own = Object.getOwnPropertyDescriptor(proto, name);
  const inherited = own ?? Object.getOwnPropertyDescriptor(Object.getPrototypeOf(proto), name);
  restore.push([name, own]);
  Object.defineProperty(proto, name, {
    configurable: true,
    get(this: HTMLElement) { return this.dataset?.testid === "xlsx-grid" ? px : inherited?.get?.call(this) ?? 0; },
  });
}
afterAll(() => {
  for (const [name, own] of restore) {
    if (own) Object.defineProperty(proto, name, own);
    else delete (proto as unknown as Record<string, unknown>)[name];
  }
});
const { act } = await import("react");
const { XlsxPreview } = await import("../../src/web/components/editor/xlsx-preview");
afterAll(uninstallDom);

/** The shape `GET …/xlsx-sheet` answers for a small styled sheet. */
function sample(): XlsxSheet {
  return {
    sheets: ["Invoices", "Notes"],
    sheet: 0,
    rows: [
      ["Quarterly summary", null, null, null],
      ["Invoice No.", "Customer", "Net", "Hidden"],
      ["INV-1001", "Acme Widgets Ltd", "1234.5", "x"],
      ["INV-1002", null, "-12.5", "y"],
      ["A long note that spills", null, null, null],
    ],
    columns: 4,
    truncatedRows: false,
    truncatedColumns: false,
    display: [null, null, [null, null, "£1,234.50"], [null, null, "(12.50)"], null],
    styles: [
      {},
      { bold: true, color: "#FFFFFF", fill: "#1F4E79", align: "center", wrap: true, borderBottom: "1px solid #BFBFBF" },
      { align: "right" },
      { align: "right", color: "#FF0000" },
      { bold: true, fontSize: 16 },
      { borderTop: "1px solid #BFBFBF" },
    ],
    cellStyles: [[4], [1, 1, 1, 1], [0, 0, 2], [5, 0, 3], null],
    baseFontSize: 11,
    colWidths: [89, 196, 100, 0],
    defaultColWidth: 64,
    rowHeights: { "0": 37, "1": 48 },
    defaultRowHeight: 20,
    merges: [[0, 0, 0, 2]],
    gridlines: true,
  };
}

describe("xlsx preview model", () => {
  it("takes the file's widths and heights, scaled by zoom, and hides zero-width columns", () => {
    const g = sheetGeometry(sample(), 1);
    expect(g.widths).toEqual([89, 196, 100, 0]);
    expect(g.lefts).toEqual([0, 89, 285, 385]);
    expect(g.heights).toEqual([37, 48, 20, 20, 20]);
    expect(g.tops).toEqual([0, 37, 85, 105, 125]);
    const zoomed = sheetGeometry(sample(), 1.5);
    expect(zoomed.widths).toEqual([134, 294, 150, 0]);
    expect(zoomed.heights[1]).toBe(72);
  });

  it("sizes a column the file leaves unset to its shown text, not to a merged title", () => {
    const data = { ...sample(), colWidths: [null, 196, null, 0] };
    data.rows = data.rows.slice(0, 4);
    const g = sheetGeometry(data, 1);
    // "Quarterly summary" spans A1:C1 and must not widen A; "INV-1001" and "Invoice No." do.
    expect(g.widths[0]).toBeLessThan(120);
    expect(g.widths[0]).toBeGreaterThanOrEqual(64);
    // C is sized on "£1,234.50", the text the format shows, which is longer than "1234.5".
    expect(g.widths[2]).toBeGreaterThan(Math.round("1234.5".length * 7.2 + 18));
  });

  it("an older server's answer (no look fields) still lays out", () => {
    const old: XlsxSheet = { sheets: ["S"], sheet: 0, rows: [["a", "1"]], columns: 2, truncatedRows: false, truncatedColumns: false };
    const g = sheetGeometry(old, 1);
    expect(g.heights).toEqual([28]);
    expect(g.widths.every((w) => w >= 64)).toBe(true);
    expect(cellText(old, 0, 1)).toBe("1");
  });

  it("shows the format's text where there is one", () => {
    expect(cellText(sample(), 2, 2)).toBe("£1,234.50");
    expect(cellText(sample(), 2, 1)).toBe("Acme Widgets Ltd");
    expect(cellText(sample(), 3, 1)).toBe("");
  });

  it("indexes merges and keeps an anchor rendered while its area is on screen", () => {
    const m = mergeIndex([[0, 0, 1, 2]]);
    expect(m.anchors.get("0,0")).toEqual({ lastRow: 1, lastCol: 2 });
    expect(m.covered.has("1,2")).toBe(true);
    expect(m.covered.has("0,0")).toBe(false);
    expect(mergeAnchorsAbove([[0, 0, 5, 1], [7, 0, 9, 0]], 3)).toEqual([0]);
    expect(mergeAnchorsAbove([[0, 0, 5, 1]], 6)).toEqual([]);
  });

  it("lets unwrapped left text spill over empty neighbours only", () => {
    const d = sample();
    const m = mergeIndex(d.merges);
    const widths = sheetGeometry(d, 1).widths;
    expect(spillColumns(d, 4, 0, m, widths)).toBe(2); // stops at the hidden column D
    expect(spillColumns(d, 2, 0, m, widths)).toBe(0); // B2 holds text
    expect(spillColumns(d, 1, 0, m, widths)).toBe(0); // centred and wrapped
  });

  it("draws a shared edge once", () => {
    const d = sample();
    // A4's top border meets A3, which has no bottom border, so A4 draws it.
    expect(ownBorders(d, 3, 0).borderTop).toBe("1px solid #BFBFBF");
    const headerBelow = { ...d, cellStyles: [[4], [1, 1, 1, 1], [5, 0, 2], [5, 0, 3], null] };
    // A3's top border is A2's bottom border already.
    expect(ownBorders(headerBelow, 2, 0).borderTop).toBeUndefined();
  });

  it("scales fonts by the workbook's base size and zoom, and steps zoom within the offered stops", () => {
    expect(fontPx({}, 11, 1)).toBe(13);
    expect(fontPx({ fontSize: 16 }, 11, 1)).toBe(18.9);
    expect(fontPx({}, 11, 2)).toBe(26);
    expect(stepZoom(1, 1)).toBe(1.25);
    expect(stepZoom(1, -1)).toBe(0.9);
    expect(stepZoom(2, 1)).toBe(2);
    expect(stepZoom(0.5, -1)).toBe(0.5);
  });

  it("keeps the popover inside the visible part of the grid on a phone", () => {
    const p = popoverPlacement({ left: 300, top: 40, width: 100, height: 20 }, { left: 0, width: 390 }, 320);
    expect(p).toEqual({ left: 62, top: 64, width: 320 });
    const narrow = popoverPlacement({ left: 10, top: 0, width: 50, height: 20 }, { left: 0, width: 300 }, 320);
    expect(narrow.width).toBe(284);
    expect(narrow.left).toBe(8);
  });
});

describe("XlsxPreview", () => {
  let view: Mounted | null = null;
  afterEach(async () => { await view?.unmount(); view = null; });

  async function open(data = sample()) {
    installGlobal("fetch", () =>
      Promise.resolve(new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } })),
    );
    view = await mount(createElement(XlsxPreview, { filePath: "book.xlsx", projectName: "proj" }));
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    return view;
  }
  const cell = (ref: string) => view!.container.querySelector(`[data-cell="${ref}"]`) as HTMLElement | null;

  it("draws formatted text, fills, fonts and alignment, with no 'Tap a cell' bar", async () => {
    await open();
    expect(view!.container.textContent).not.toContain("Tap a cell");
    expect(cell("C3")!.textContent).toBe("£1,234.50");
    expect(cell("C3")!.style.justifyContent).toBe("flex-end");
    expect(cell("C4")!.style.color).toBe("#FF0000");
    const header = cell("A2")!;
    expect(header.style.background).toBe("#1F4E79");
    expect(header.style.fontWeight).toBe("700");
    expect(header.style.justifyContent).toBe("center");
    expect(header.querySelector("span")!.className).toContain("whitespace-pre-wrap");
    expect(header.style.height).toBe("48px");
    expect(cell("A1")!.style.fontSize).toBe("18.9px");
  });

  it("spans a merged area from its first cell and skips the cells it covers and hidden columns", async () => {
    await open();
    expect(cell("A1")!.style.width).toBe(89 + 196 + 100 + "px");
    expect(cell("B1")).toBeNull();
    expect(cell("D3")).toBeNull();
  });

  it("opens the full value in a popover on a tap, with the stored value beside the formatted one", async () => {
    await open();
    const popover = () => view!.container.querySelector('[data-testid="xlsx-cell-popover"]');
    expect(popover()).toBeNull();
    await act(async () => { cell("C3")!.click(); });
    expect(popover()).not.toBeNull();
    expect(view!.container.querySelector('[data-testid="xlsx-cell-ref"]')!.textContent).toBe("C3");
    expect(view!.container.querySelector('[data-testid="xlsx-cell-value"]')!.textContent).toBe("£1,234.50");
    expect(view!.container.querySelector('[data-testid="xlsx-cell-raw"]')!.textContent).toContain("1234.5");
    // Tapping the same cell again closes it; another cell moves it.
    await act(async () => { cell("C3")!.click(); });
    expect(popover()).toBeNull();
    await act(async () => { cell("B3")!.click(); });
    expect(view!.container.querySelector('[data-testid="xlsx-cell-value"]')!.textContent).toBe("Acme Widgets Ltd");
    expect(view!.container.querySelector('[data-testid="xlsx-cell-raw"]')).toBeNull();
    await act(async () => { (view!.container.querySelector('button[aria-label="Close"]') as HTMLButtonElement).click(); });
    expect(popover()).toBeNull();
    await act(async () => { cell("B3")!.click(); });
    // The open popover has focus, and its Escape reaches nothing behind it.
    expect(document.activeElement).toBe(popover());
    let reachedDocument = false;
    const behind = (e: KeyboardEvent) => { if (e.key === "Escape") reachedDocument = true; };
    document.addEventListener("keydown", behind);
    await act(async () => { popover()!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    document.removeEventListener("keydown", behind);
    expect(popover()).toBeNull();
    expect(reachedDocument).toBe(false);
    // With the popover closed, Escape goes on as usual.
    document.addEventListener("keydown", behind);
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    document.removeEventListener("keydown", behind);
    expect(reachedDocument).toBe(true);
  });

  it("zooms the grid from the zoom picker and keeps the sheet tabs", async () => {
    await open();
    const zoom = view!.container.querySelector('[data-testid="xlsx-zoom"]') as HTMLSelectElement;
    expect(zoom.value).toBe("1");
    await act(async () => {
      zoom.value = "2";
      zoom.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(cell("C3")!.style.width).toBe("200px");
    expect(cell("C3")!.style.fontSize).toBe("26px");
    const tabs = [...view!.container.querySelectorAll('[role="tab"]')].map((t) => t.textContent);
    expect(tabs).toEqual(["Invoices", "Notes"]);
  });
});
