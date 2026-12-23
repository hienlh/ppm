/**
 * The blocks of an AI's answer in the chat (ppm/289, part a): a table knows its columns and, on a
 * phone, each cell carries its column's name; a cell's whole content stays one box, so text mixed
 * with code cannot be split between the name and the value; views that are not a chat keep the
 * plain table.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { MarkdownRenderer } = await import("../../src/web/components/shared/markdown-renderer");
const { hexColor, themedSource } = await import("../../src/web/lib/mermaid-chat-theme");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const WIDE = [
  "| File | Line | Before | Note |",
  "| --- | ---: | ---: | --- |",
  "| `a.ts` | 12 | 184 | less repainting through `useDeferredValue` and [docs](https://x.test) |",
  "|  | 18 |  | plain |",
].join("\n");

async function draw(content: string, props: { chat?: boolean; rawHtml?: boolean; assistantContent?: boolean } = { chat: true }) {
  view = await mount(<MarkdownRenderer content={content} {...props} />);
  return view.container;
}

/** The four plugin chains a chat answer can go through. */
const CHAINS = [
  { name: "plain", rawHtml: true, assistantContent: false },
  { name: "plain, no raw HTML", rawHtml: false, assistantContent: false },
  { name: "assistant", rawHtml: true, assistantContent: true },
  { name: "assistant, no raw HTML", rawHtml: false, assistantContent: true },
];

describe("a chat table", () => {
  for (const chain of CHAINS) {
    it(`names every cell and keeps its content in one box (${chain.name})`, async () => {
      const root = await draw(WIDE, { chat: true, ...chain });
      const box = root.querySelector(".md-table")!;
      expect(box.getAttribute("data-cols")).toBe("4");
      expect(box.hasAttribute("data-stack")).toBe(true);
      const cells = [...root.querySelectorAll("tbody tr:first-child td")];
      expect(cells.map((c) => c.getAttribute("data-label"))).toEqual(["File", "Line", "Before", "Note"]);
      for (const cell of cells) {
        expect(cell.children.length).toBe(1);
        expect(cell.firstElementChild!.classList.contains("cell")).toBe(true);
        expect(cell.childNodes.length).toBe(1);
      }
      expect(cells[3]!.textContent).toBe("less repainting through useDeferredValue and docs");
    });
  }

  it("keeps the table's meaning for a screen reader once it is drawn as blocks", async () => {
    const root = await draw(WIDE);
    expect(root.querySelector("table")!.getAttribute("role")).toBe("table");
    expect(root.querySelector("thead")!.getAttribute("role")).toBe("rowgroup");
    expect(root.querySelector("th")!.getAttribute("role")).toBe("columnheader");
    expect(root.querySelector("tbody tr")!.getAttribute("role")).toBe("row");
    expect(root.querySelector("td")!.getAttribute("role")).toBe("cell");
  });

  it("leaves an empty cell empty and numbers its row, for the first column's title", async () => {
    const root = await draw(WIDE);
    const second = [...root.querySelectorAll("tbody tr:nth-child(2) td .cell")];
    expect(second[0]!.childNodes.length).toBe(0);
    expect(second[0]!.getAttribute("data-row")).toBe("2");
    expect(second[2]!.childNodes.length).toBe(0);
  });

  it("stays a table with two or three columns", async () => {
    const root = await draw("| a | b | c |\n| - | - | - |\n| 1 | 2 | 3 |");
    expect(root.querySelector(".md-table")!.getAttribute("data-cols")).toBe("3");
    expect(root.querySelector(".md-table")!.hasAttribute("data-stack")).toBe(false);
    expect(root.querySelector("td .cell")).toBeNull();
  });

  it("is not stacked without column names, or with merged cells", async () => {
    let root = await draw("|  |  |  |  |\n| - | - | - | - |\n| 1 | 2 | 3 | 4 |");
    expect(root.querySelector(".md-table")!.hasAttribute("data-stack")).toBe(false);
    await view!.unmount();
    root = await draw('<table><thead><tr><th>a</th><th>b</th><th>c</th><th>d</th></tr></thead><tbody><tr><td colspan="2">x</td><td>y</td><td>z</td></tr></tbody></table>');
    expect(root.querySelector(".md-table")!.hasAttribute("data-stack")).toBe(false);
  });

  it("names a column by what a reader sees, not twice for a formula", async () => {
    const root = await draw("| $$x$$ | b | c | d |\n| - | - | - | - |\n| 1 | 2 | 3 | 4 |");
    const label = root.querySelector("tbody td")!.getAttribute("data-label")!;
    expect(label.replace(/\s|\u200b/g, "")).toBe("x");
  });

  it("leaves views that are not a chat as they were", async () => {
    const root = await draw(WIDE, {});
    expect(root.querySelector(".md-table")).toBeNull();
    expect(root.querySelector(".table-scroll-wrapper")).not.toBeNull();
    expect(root.querySelector("td[data-label]")).toBeNull();
    expect(root.querySelector(".markdown-content")!.classList.contains("md-chat")).toBe(false);
  });
});

describe("a chat diagram's colours", () => {
  it("reads a computed colour, mixed or plain", () => {
    expect(hexColor("rgb(15, 26, 51)")).toBe("#0f1a33");
    expect(hexColor("rgba(20, 30, 60, 0.5)")).toBe("#141e3c80");
    expect(hexColor("color(srgb 1 0.5 0)")).toBe("#ff8000");
    expect(hexColor("oklch(0.5 0.1 20)")).toBeNull();
    expect(hexColor("")).toBeNull();
  });

  it("leaves a diagram that picks its own theme alone", () => {
    for (const source of ["%%{init: {'theme':'forest'}}%%\ngraph TD; a-->b", "---\nconfig:\n  theme: forest\n---\ngraph TD; a-->b"]) {
      expect(themedSource(source)).toEqual({ source, themed: false });
    }
  });
});
