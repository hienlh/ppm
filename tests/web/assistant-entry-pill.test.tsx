/**
 * The one Assistant entry: the pill's face (glyph, name, total and dot as siblings in one row), the
 * breakdown behind it (header and rows are links, one button, nothing that clears a decision) and
 * the phone pill that opens it as a sheet.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { AssistantEntryFace, assistantPillClass, assistantCellClass } = await import("../../src/web/components/assistant/assistant-entry-face");
const { AssistantEntryBreakdown } = await import("../../src/web/components/assistant/assistant-entry-breakdown");
const { AssistantMobilePill } = await import("../../src/web/components/assistant/assistant-mobile-pill");
const { summarizeAssistantEntry } = await import("../../src/web/lib/assistant-entry-summary");
const { useAssistantWaitingStore } = await import("../../src/web/stores/assistant-waiting-store");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

afterAll(uninstallDom);

const card = (id: string, kind: string, createdAt = 1): Card =>
  ({ id, kind, status: "open", createdAt, updatedAt: createdAt, projectName: "ppm", title: id, body: "", payload: {} }) as unknown as Card;
const summaryOf = (total: number, decisions: number, reports: number, replies = 0, urgent = 0, unseen = false) =>
  summarizeAssistantEntry({ total, byProject: {}, decisions, reports, replies },
    Array.from({ length: urgent }, (_, i) => card(`u${i}`, "urgent")), unseen);
const click = (el: Element) => act(async () => { el.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });
const tags = (el: Element) => Array.from(el.children).map((c) => c.tagName.toLowerCase());

describe("AssistantEntryFace", () => {
  it("lays the glyph, name, total and dot out as siblings of one row, and caps the total at 99+", async () => {
    const view = await mount(<span data-row><AssistantEntryFace summary={summaryOf(120, 40, 62, 18, 4)} /></span>);
    try {
      const row = view.container.querySelector("[data-row]")!;
      expect(tags(row)).toEqual(["svg", "span", "span", "span", "i"]);
      expect(row.textContent).toBe("Assistant·" + "99+");
      expect(row.querySelector("[data-assistant-entry-total]")?.getAttribute("data-assistant-entry-total")).toBe("120");
      expect(row.querySelector("[data-assistant-entry-dot]")?.getAttribute("data-assistant-entry-dot")).toBe("red");
    } finally { await view.unmount(); }
  });

  it("reads just 'Assistant' at 0, and has no dot when only reports and replies wait", async () => {
    const empty = await mount(<span data-row><AssistantEntryFace summary={summaryOf(0, 0, 0)} /></span>);
    try { expect(empty.container.textContent).toBe("Assistant"); expect(tags(empty.container.querySelector("[data-row]")!)).toEqual(["svg", "span"]); }
    finally { await empty.unmount(); }
    const reports = await mount(<span data-row><AssistantEntryFace summary={summaryOf(5, 0, 3, 2)} /></span>);
    try { expect(reports.container.querySelector("[data-assistant-entry-dot]")).toBeNull(); expect(reports.container.textContent).toBe("Assistant·5"); }
    finally { await reports.unmount(); }
  });

  it("is the glyph with the total and the dot stacked under it on a phone, with no name", async () => {
    const view = await mount(<span data-row><AssistantEntryFace summary={summaryOf(3, 2, 1)} compact /></span>);
    try {
      const row = view.container.querySelector("[data-row]")!;
      expect(tags(row)).toEqual(["svg", "span"]);
      expect(tags(row.querySelector("[data-assistant-entry-stack]")!)).toEqual(["span", "i"]);
      expect(view.container.textContent).toBe("3");
      expect(view.container.querySelector("[data-assistant-entry-dot]")?.getAttribute("data-assistant-entry-dot")).toBe("amber");
    } finally { await view.unmount(); }
  });

  it("shows only the glyph in the phone cell at 0, and caps the stacked total at 99+", async () => {
    const empty = await mount(<span data-row><AssistantEntryFace summary={summaryOf(0, 0, 0)} compact /></span>);
    try { expect(tags(empty.container.querySelector("[data-row]")!)).toEqual(["svg"]); expect(empty.container.textContent).toBe(""); }
    finally { await empty.unmount(); }
    const big = await mount(<span data-row><AssistantEntryFace summary={summaryOf(120, 40, 62, 18, 4)} compact /></span>);
    try { expect(big.container.textContent).toBe("99+"); } finally { await big.unmount(); }
  });

  it("sizes the desktop chip 22px and the phone cell as tall as the nav and 36px wide, never wrapping", () => {
    expect(assistantPillClass("none", false)).toContain("h-[22px]");
    expect(assistantPillClass("red", true)).toContain("whitespace-nowrap");
    const cell = assistantCellClass(false);
    expect(cell).toContain("h-12");
    expect(cell).toContain("w-9");
  });
});

describe("AssistantEntryBreakdown", () => {
  const opened: Array<string | null> = [];
  const render = (summary: ReturnType<typeof summaryOf>, sheet = false) => {
    opened.length = 0;
    let assistant = 0;
    const node = <AssistantEntryBreakdown summary={summary} sheet={sheet} onOpenWaiting={(k) => opened.push(k)} onOpenAssistant={() => { assistant += 1; }} />;
    return { node, assistantOpened: () => assistant };
  };

  it("shows the exact total, the three rows and the urgent tag", async () => {
    const { node } = render(summaryOf(120, 40, 62, 18, 4, true));
    const view = await mount(node);
    try {
      const c = view.container;
      expect(c.querySelector("[data-assistant-entry-header]")?.textContent).toContain("Waiting on you");
      expect(c.querySelector("[data-assistant-entry-open-total]")?.textContent).toBe("120 open");
      const rows = Array.from(c.querySelectorAll("[data-assistant-entry-row]"));
      expect(rows.map((r) => r.getAttribute("data-assistant-entry-row"))).toEqual(["decisions", "replies", "reports"]);
      expect(rows.map((r) => r.textContent)).toEqual(["Needs decision4 urgent40", "Waiting for result18", "Unread reports62"]);
      expect(c.querySelector("[data-assistant-entry-new]")?.textContent).toBe("New since you last looked");
    } finally { await view.unmount(); }
  });

  it("opens the Waiting window unfiltered from the header and on a filter from each row", async () => {
    const { node } = render(summaryOf(10, 4, 5, 1));
    const view = await mount(node);
    try {
      await click(view.container.querySelector("[data-assistant-entry-header]")!);
      for (const kind of ["decisions", "replies", "reports"]) await click(view.container.querySelector(`[data-assistant-entry-row="${kind}"]`)!);
      expect(opened).toEqual([null, "decisions", "replies", "reports"]);
    } finally { await view.unmount(); }
  });

  it("has an Assistant button and a Waiting button, and nothing that marks seen or clears a decision", async () => {
    const r = render(summaryOf(3, 2, 1, 0, 0, true));
    const view = await mount(r.node);
    try {
      const c = view.container;
      const buttons = Array.from(c.querySelectorAll("button")).filter((b) => b.hasAttribute("data-assistant-entry-open-assistant"));
      expect(buttons.map((b) => b.textContent)).toEqual(["Open PPM Assistant"]);
      const waitingButtons = Array.from(c.querySelectorAll("button")).filter((b) => b.hasAttribute("data-assistant-entry-open-waiting"));
      expect(waitingButtons.map((b) => b.textContent)).toEqual(["Open Waiting on you"]);
      expect(c.textContent).not.toMatch(/mark all|seen all|dismiss|clear|answer all/i);
      expect(c.textContent).toContain("A decision stays until you answer it.");
      await click(buttons[0]!);
      expect(r.assistantOpened()).toBe(1);
      expect(opened).toEqual([]);
      await click(waitingButtons[0]!);
      expect(opened).toEqual([null]);
      expect(r.assistantOpened()).toBe(1);
    } finally { await view.unmount(); }
  });

  it("leaves the new-since line out when nothing arrived, and says All clear at 0", async () => {
    const { node } = render(summaryOf(0, 0, 0));
    const view = await mount(node);
    try {
      expect(view.container.querySelector("[data-assistant-entry-new]")).toBeNull();
      expect(view.container.querySelector("[data-assistant-entry-open-total]")?.textContent).toBe("All clear");
      expect(view.container.querySelector("[data-assistant-entry-row='decisions']")?.className).toContain("opacity-60");
    } finally { await view.unmount(); }
  });

  it("makes popover rows 30px and phone sheet rows 36px", async () => {
    const popover = await mount(render(summaryOf(3, 2, 1)).node);
    try { expect(popover.container.querySelector("[data-assistant-entry-row]")?.className).toContain("h-[30px]"); }
    finally { await popover.unmount(); }
    const sheet = await mount(render(summaryOf(3, 2, 1), true).node);
    try {
      expect(sheet.container.querySelector("[data-assistant-entry-row]")?.className).toContain("h-9");
      expect(sheet.container.querySelector("[data-assistant-entry-breakdown]")?.getAttribute("data-assistant-entry-breakdown")).toBe("sheet");
    } finally { await sheet.unmount(); }
  });
});

describe("AssistantMobilePill", () => {
  const serve = (waiting: object, cards: Card[]) =>
    installGlobal("fetch", async (input: unknown) => {
      const url = String(input);
      const data = url.includes("/cards/open") ? { cards } : waiting;
      return new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
    });

  it("is the glyph, the total and the dot; a tap opens the breakdown as a sheet", async () => {
    const counts = { total: 120, byProject: {}, decisions: 40, reports: 62, replies: 18 };
    const cards = [card("u", "urgent", Date.now() + 5000), card("d", "needs_decision", Date.now() + 5000)];
    serve(counts, cards);
    useAssistantWaitingStore.setState({ ...counts, loaded: true });
    useOpenCardsStore.setState({ cards });
    const view = await mount(<AssistantMobilePill />);
    try {
      await settle();
      const pill = view.container.querySelector("[data-assistant-entry-mobile]")!;
      expect(pill.textContent).toBe("99+");
      expect(pill.getAttribute("data-level")).toBe("red");
      expect(pill.getAttribute("aria-label")).toContain("40 to decide");
      expect(document.querySelector("[data-assistant-entry-sheet]")).toBeNull();
      await click(pill);
      const sheet = document.querySelector("[data-assistant-entry-sheet]")!;
      expect(sheet.querySelector("[data-assistant-entry-open-total]")?.textContent).toBe("120 open");
      expect(sheet.querySelectorAll("[data-assistant-entry-row]").length).toBe(3);
    } finally {
      await view.unmount();
      // The stores outlive the test file in one process: leave them as a fresh page has them.
      useAssistantWaitingStore.setState({ total: 0, byProject: {}, decisions: undefined, reports: undefined, replies: 0, loaded: false });
      useOpenCardsStore.setState({ cards: null });
    }
  });

  it("draws nothing where it is turned off (minimal mode)", async () => {
    const view = await mount(<AssistantMobilePill enabled={false} />);
    try { expect(view.container.querySelector("[data-assistant-entry-mobile]")).toBeNull(); }
    finally { await view.unmount(); }
  });
});
