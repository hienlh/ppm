/**
 * ppm/298: Wrap on a code block read in the middle keeps that line in place. happy-dom lays nothing
 * out, so these tests lay the lines out themselves: rows of 20px, a 17px text box inside each.
 */
import { afterAll, afterEach, beforeAll, describe, expect, it } from "bun:test";
import { act } from "react";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { holdReadingLine, READER_HELD_EVENT } = await import("../../src/web/components/shared/code-block-keep-line");
const { MarkdownRenderer } = await import("../../src/web/components/shared/markdown-renderer");
const { ScrollAnchorPin } = await import("../../src/web/hooks/use-scroll-anchor-pin");

const ROW = 20, TEXT = 17, LEAD = (ROW - TEXT) / 2, BAR = 29, ABOVE = 100;

const box = (top: number, height: number) => ({ top, bottom: top + height, height, left: 0, right: 100, width: 100, x: 0, y: top }) as DOMRect;
const rects = (el: { getBoundingClientRect(): DOMRect }) => [el.getBoundingClientRect()] as unknown as DOMRectList;

/** `rows()` is how many rows each logical line takes now. */
interface Layout { scroller: HTMLElement; block: HTMLElement; rows: () => number[] }

const start = (l: Layout, line: number) => ABOVE + BAR + l.rows().slice(0, line).reduce((a, b) => a + b, 0) * ROW;
/** Line `i`'s text box as drawn now. */
const lineBox = (l: Layout, i: number) => box(start(l, i) + LEAD - l.scroller.scrollTop, (l.rows()[i]! - 1) * ROW + TEXT);
const rowTop = (l: Layout, i: number) => start(l, i) - l.scroller.scrollTop;
/** Scrolls so line `i`'s first row is `hidden` px above the bar's bottom. */
const readAt = (l: Layout, i: number, hidden: number) => { l.scroller.scrollTop = start(l, i) - BAR + hidden; };

/** A wrapped inline line answers one client rect per row, so the first is one row's text box. */
function fake(el: Element, rect: () => DOMRect) {
  const first = () => rects({ getBoundingClientRect: () => box(rect().top, Math.min(rect().height, TEXT)) });
  Object.assign(el, { getBoundingClientRect: rect, getClientRects: first });
}

/** A block in a scroller, its lines as `.line` spans, `.code-line` spans or one text node. */
function build(kind: "line" | "code-line" | "text", text: string[], rows: () => number[], clipped = false): Layout {
  const scroller = document.createElement("div");
  scroller.style.overflowY = "auto";
  const inner = kind === "text" ? text.join("\n") : text.map((t) => `<span class="${kind}">${t}</span>`).join("\n");
  scroller.innerHTML = `<div data-code-block><div class="code-block-bar"></div><div class="code-block-body"><pre style="line-height:${ROW}px"><code>${inner}</code></pre></div></div>`;
  document.body.appendChild(scroller);
  const block = scroller.querySelector<HTMLElement>("[data-code-block]")!;
  const l: Layout = { scroller, block, rows };
  fake(scroller, () => box(0, 600));
  fake(block, () => box(ABOVE - scroller.scrollTop, 100000));
  fake(block.querySelector(".code-block-bar")!, () => box(Math.max(0, ABOVE - scroller.scrollTop), BAR));
  fake(block.querySelector(".code-block-body")!, () => box(start(l, 0) - scroller.scrollTop, rows().reduce((a, b) => a + b, 0) * ROW));
  const pre = block.querySelector("pre")!;
  Object.defineProperties(pre, { scrollHeight: { value: clipped ? 900 : 0 }, clientHeight: { value: clipped ? 400 : 0 } });
  block.querySelectorAll(".line, .code-line").forEach((el, i) => fake(el, () => lineBox(l, i)));
  if (kind === "text") {
    const value = text.join("\n");
    // As a browser draws it: a range's box covers the rows of the characters inside it, so one that
    // stops short of its line's end covers only that line's first row here.
    const of = (r: Range) => {
      const line = value.slice(0, r.startOffset).split("\n").length - 1;
      const end = value.indexOf("\n", r.startOffset);
      const whole = r.endOffset >= (end < 0 ? value.length : end);
      return whole ? lineBox(l, line) : box(lineBox(l, line).top, TEXT);
    };
    document.createRange = () => {
      const range = new (window as unknown as { Range: new () => Range }).Range();
      fake(range as unknown as Element, () => of(range));
      return range;
    };
  }
  return l;
}

const createRange = () => document.createRange.bind(document);
let realCreateRange: ReturnType<typeof createRange>;
beforeAll(() => { realCreateRange = createRange(); });
afterEach(() => { document.createRange = realCreateRange; document.body.innerHTML = ""; });

/** Line 3 is empty; every other line takes `n` rows when wrapped. */
const TEXTS = Array.from({ length: 40 }, (_, i) => (i === 3 ? "" : `line ${i}`));
const wrapping = (n: number) => TEXTS.map((_, i) => (i === 3 ? 1 : n));

describe.each(["line", "code-line", "text"] as const)("holdReadingLine (%s)", (kind) => {
  function setup(first: number) {
    let wrapped = first;
    const l = build(kind, TEXTS, () => wrapping(wrapped));
    return { l, set: (n: number) => { wrapped = n; } };
  }

  it("puts an empty line at the bar's edge back where it was", () => {
    const { l, set } = setup(1);
    readAt(l, 3, 5);
    const before = rowTop(l, 3);
    const put = holdReadingLine(l.block)!;
    set(3);
    put();
    expect(rowTop(l, 3)).toBe(before);
  });

  it("starts a line with a row or more hidden just below the bar, and keeps one with less where it is", () => {
    for (const [hidden, after] of [[40, 0], [20, 0], [19, 0], [10, 10]] as const) {
      const { l, set } = setup(3);
      readAt(l, 10, hidden);
      const put = holdReadingLine(l.block)!;
      set(1);
      put();
      expect(BAR - rowTop(l, 10)).toBe(after);
      document.body.innerHTML = "";
    }
  });
});

describe("holdReadingLine", () => {
  const one = () => wrapping(1);

  it("leaves a block whose top is in view, or that is folded, alone", () => {
    const top = build("line", TEXTS, one);
    top.scroller.scrollTop = ABOVE;
    expect(holdReadingLine(top.block)).toBeNull();
    const folded = build("line", TEXTS, one, true);
    readAt(folded, 10, 5);
    expect(holdReadingLine(folded.block)).toBeNull();
  });

  it("keeps what follows the code in place when the bar is past the last line", () => {
    let n = 1;
    const l = build("line", TEXTS, () => wrapping(n));
    const body = l.block.querySelector(".code-block-body")!;
    l.scroller.scrollTop = ABOVE + 40 * ROW + 50;
    const before = body.getBoundingClientRect().bottom;
    const put = holdReadingLine(l.block)!;
    n = 2;
    put();
    expect(body.getBoundingClientRect().bottom).toBe(before);
  });

  it("tells the scroller it sits in, and nothing around that", () => {
    const l = build("line", TEXTS, one);
    const list = document.createElement("div");
    document.body.appendChild(list);
    list.appendChild(l.scroller);
    const heard: string[] = [];
    l.scroller.addEventListener(READER_HELD_EVENT, () => heard.push("scroller"));
    list.addEventListener(READER_HELD_EVENT, () => heard.push("list"));
    readAt(l, 10, 5);
    holdReadingLine(l.block)!();
    expect(heard).toEqual(["scroller"]);
  });

  it("says the view moved off the bottom only when the change added to what was below it", () => {
    let n = 1;
    let below = 112;
    const l = build("line", TEXTS, () => wrapping(n));
    Object.defineProperties(l.scroller, { clientHeight: { value: 600 }, scrollHeight: { get: () => l.scroller.scrollTop + 600 + below } });
    const told: boolean[] = [];
    l.scroller.addEventListener(READER_HELD_EVENT, (e) => told.push((e as CustomEvent<boolean>).detail));
    for (const added of [0, 300]) {
      n = 1;
      below = 112;
      readAt(l, 10, 5);
      const put = holdReadingLine(l.block)!;
      n = 2;
      below += added;
      put();
    }
    expect(told).toEqual([false, true]);
  });
});

describe("Wrap on the block", () => {
  let view: Mounted | null = null;
  const proto = () => HTMLElement.prototype as unknown as Record<string, unknown>;
  const PROPS = ["getBoundingClientRect", "getClientRects", "scrollWidth", "clientWidth"] as const;
  let saved: (PropertyDescriptor | undefined)[] = [];

  /** Every line takes one row, or three while its block is wrapped. */
  function layout() {
    saved = PROPS.map((p) => Object.getOwnPropertyDescriptor(proto(), p));
    const scroller = () => document.querySelector<HTMLElement>("[data-scroller]")!;
    const rowsNow = () => (document.querySelector("[data-code-block]")!.hasAttribute("data-wrap") ? 3 : 1);
    const rect = function (this: HTMLElement): DOMRect {
      const top = scroller()?.scrollTop ?? 0;
      if (this.matches("[data-code-block]")) return box(ABOVE - top, 100000);
      if (this.matches(".code-block-bar")) return box(Math.max(0, ABOVE - top), BAR);
      if (this.matches(".line, .code-line")) {
        const i = [...this.parentElement!.children].indexOf(this);
        return box(ABOVE + BAR + i * rowsNow() * ROW + LEAD - top, (rowsNow() - 1) * ROW + TEXT);
      }
      return box(0, 600);
    };
    Object.assign(proto(), {
      getBoundingClientRect: rect,
      getClientRects(this: HTMLElement) { const r = rect.call(this); return [box(r.top, Math.min(r.height, TEXT))]; },
    });
    Object.defineProperty(proto(), "scrollWidth", { configurable: true, get: () => 900 });
    Object.defineProperty(proto(), "clientWidth", { configurable: true, get: () => 300 });
  }

  afterEach(async () => {
    await view?.unmount();
    view = null;
    PROPS.forEach((p, i) => (saved[i] ? Object.defineProperty(proto(), p, saved[i]!) : delete proto()[p]));
  });

  const DIFF = Array.from({ length: 12 }, (_, i) => ` line ${i}`).join("\n");
  const block = (code: string) => (
    <div data-scroller="" style={{ overflowY: "auto" }}>
      <MarkdownRenderer content={["```diff", code, "```"].join("\n")} projectName="ppm" codeActions />
    </div>
  );

  /** The button shows once the block has measured a line wider than itself; a scroll measures it. */
  const measure = () => act(async () => { view!.container.querySelector("pre")!.dispatchEvent(new Event("scroll")); });

  it("keeps the line through two presses, and a block drawn again wrapped scrolls nothing", async () => {
    layout();
    view = await mount(block(DIFF));
    const scroller = view.container.querySelector<HTMLElement>("[data-scroller]")!;
    const wrap = () => view!.container.querySelector<HTMLButtonElement>('button[aria-label="Wrap long lines"]')!;
    scroller.scrollTop = ABOVE + 5 * ROW;
    await measure();
    await click(wrap());
    expect(scroller.scrollTop).toBe(ABOVE + 5 * 3 * ROW);
    await click(wrap());
    expect(scroller.scrollTop).toBe(ABOVE + 5 * ROW);

    await click(wrap());
    await view.unmount();
    view = await mount(block(DIFF));
    const again = view.container.querySelector<HTMLElement>("[data-scroller]")!;
    expect(view.container.querySelector("[data-code-block]")!.hasAttribute("data-wrap")).toBe(true);
    expect(again.scrollTop).toBe(0);
  });
});

describe("ScrollAnchorPin.keepHere", () => {
  it("keeps the place the caller just scrolled to from then on", () => {
    const scroller = document.createElement("div");
    scroller.innerHTML = `<div><div data-msg-id="a"></div><div data-msg-id="b"></div></div>`;
    document.body.appendChild(scroller);
    let aHeight = 500;
    Object.defineProperties(scroller, { clientHeight: { value: 400 }, scrollHeight: { get: () => aHeight + 2000 } });
    fake(scroller, () => box(0, 400));
    fake(scroller.querySelector('[data-msg-id="a"]')!, () => box(-scroller.scrollTop, aHeight));
    fake(scroller.querySelector('[data-msg-id="b"]')!, () => box(aHeight - scroller.scrollTop, 2000));
    let resize = () => {};
    const RO = globalThis.ResizeObserver;
    globalThis.ResizeObserver = class { constructor(cb: () => void) { resize = cb; } observe() {} unobserve() {} disconnect() {} } as unknown as typeof ResizeObserver;
    const pin = new ScrollAnchorPin(scroller, 16, undefined, undefined, { readingAnchor: true });
    globalThis.ResizeObserver = RO;

    scroller.scrollTop = 700;
    pin.keepHere();
    aHeight = 800;
    resize();
    expect(scroller.scrollTop).toBe(1000);
    pin.dispose();
  });
});
