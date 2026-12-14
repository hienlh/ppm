/**
 * The CSV preview sizes each column to its content (within limits) and right-aligns number columns,
 * instead of one fixed 150 px for every column.
 */
import { describe, expect, it } from "bun:test";
import {
  CSV_MAX_COL_WIDTH,
  CSV_MIN_COL_WIDTH,
  csvColumnWidths,
  estimateTextWidth,
  looksNumeric,
  numericColumns,
} from "../../src/web/lib/csv-preview-model";

const measure = (text: string) => text.length * 7;

describe("csvColumnWidths", () => {
  it("fits the widest header or value, plus padding, held between the limits", () => {
    const widths = csvColumnWidths(
      ["Id", "Customer name", "Notes"],
      [["1", "Acme Widgets Ltd", "x".repeat(200)], ["2", "Bo", "short"]],
      measure,
    );
    expect(widths[0]).toBe(CSV_MIN_COL_WIDTH);
    expect(widths[1]).toBe("Acme Widgets Ltd".length * 7 + 18);
    expect(widths[2]).toBe(CSV_MAX_COL_WIDTH);
  });

  it("counts the header's sort arrow, the widest line of a multi-line value, and names blank headers", () => {
    expect(csvColumnWidths(["Total amount"], [["1"]], measure)[0]).toBe(12 * 7 + 16 + 18);
    expect(csvColumnWidths(["A"], [["line one\nmuch longer line two"]], measure)[0]).toBe("much longer line two".length * 7 + 18);
    expect(csvColumnWidths([""], [], measure)[0]).toBe("Column 1".length * 7 + 16 + 18);
  });

  it("guesses proportional widths without a canvas", () => {
    expect(estimateTextWidth("iiii")).toBeLessThan(estimateTextWidth("MMMM"));
    expect(estimateTextWidth("1234")).toBe(28);
  });
});

describe("numericColumns", () => {
  it("marks a column numeric only when every non-empty value reads as a number", () => {
    const rows = [
      ["INV-1", "1,234.50", "12%", "", "(12.00)"],
      ["INV-2", "-26.6", "5%", "", "£26.60"],
      ["INV-3", "", "n/a", "", "1.2e5"],
    ];
    expect(numericColumns(5, rows)).toEqual([false, true, false, false, true]);
  });

  it("reads common number shapes and refuses look-alikes", () => {
    for (const v of ["0", "-1", "+3.5", "1,234,567", ".5", "50%", "$1,000.00", "(1,234)", "1e-3"]) expect(looksNumeric(v)).toBe(true);
    for (const v of ["2026-08-05", "12:30", "1.2.3", "abc", "-", "1,23", "INV-1"]) expect(looksNumeric(v)).toBe(false);
  });
});
