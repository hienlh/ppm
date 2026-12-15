/**
 * Quote selected text (ppm/152): a selection inside one message quotes that message's excerpt as a
 * Reply; Ask on the side drafts a `/btw` about it.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/selection-quote");
const { SelectionQuoteToolbar } = await import("../../src/web/components/chat/selection-quote-toolbar");
const { resolveReplyMessage } = await import("../../src/web/components/chat/message-reply-reference");

function transcript(): HTMLElement {
  const root = document.createElement("div");
  root.innerHTML = `
    <div data-msg-id="m1"><p id="a">First answer, with a <b>bold</b> word.</p></div>
    <div data-msg-id="m2"><p id="b">Second answer.</p><textarea id="t">typed</textarea></div>`;
  document.body.appendChild(root);
  return root;
}

function select(node: Node, start: number, endNode: Node, end: number) {
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(endNode, end);
  const sel = document.getSelection()!;
  sel.removeAllRanges();
  sel.addRange(range);
  return sel;
}

afterEach(() => {
  document.getSelection()?.removeAllRanges();
  document.body.innerHTML = "";
});

describe("quoteTargetOf", () => {
  it("quotes text inside one message", () => {
    const root = transcript();
    const text = root.querySelector("#a")!.firstChild!;
    const t = lib.quoteTargetOf(select(text, 0, text, 12), root);
    expect(t).toMatchObject({ messageId: "m1", text: "First answer" });
  });
  it("quotes nothing across two messages, in a text field, or outside the transcript", () => {
    const root = transcript();
    const a = root.querySelector("#a")!.firstChild!;
    const b = root.querySelector("#b")!.firstChild!;
    expect(lib.quoteTargetOf(select(a, 0, b, 3), root)).toBeNull();
    const t = root.querySelector("#t")!;
    expect(lib.quoteTargetOf(select(t, 0, t, 0), root)).toBeNull();
    const other = document.createElement("p");
    other.textContent = "elsewhere";
    document.body.appendChild(other);
    expect(lib.quoteTargetOf(select(other.firstChild!, 0, other.firstChild!, 4), root)).toBeNull();
  });
});

describe("excerptReply and sideQuestionDraft", () => {
  const base = { version: 1 as const, sessionId: "s", providerId: "claude", messageId: "m1", role: "assistant" as const,
    timestamp: "2026-12-15T03:00:00.000Z", quote: "First answer, with a **bold** word.", truncated: false };
  it("keeps the message and replaces only the quote", () => {
    expect(lib.excerptReply(base, "bold word")).toEqual({ ...base, quote: "bold word", truncated: false });
  });
  it("still finds the message an excerpt came from, Markdown marks and all", () => {
    const message = { id: "m1", role: "assistant", content: base.quote, timestamp: base.timestamp } as never;
    expect(resolveReplyMessage([message], lib.excerptReply(base, "with a bold word"), "s", "claude")).toBe(message);
    expect(resolveReplyMessage([message], lib.excerptReply(base, "not in it"), "s", "claude")).toBeNull();
  });
  it("drafts a /btw that quotes every line", () => {
    expect(lib.sideQuestionDraft("one\n\ntwo")).toBe("/btw About this part of your answer:\n> one\n>\n> two\n\n");
  });
});

describe("toolbarPosition", () => {
  const view = { width: 400, height: 800 };
  const rect = { top: 300, bottom: 320, left: 100, right: 200 };
  it("sits above on a desktop and below on a phone", () => {
    expect(lib.toolbarPosition(rect, view, false, { width: 100, height: 30 }).top).toBe(262);
    expect(lib.toolbarPosition(rect, view, true, { width: 100, height: 30 }).top).toBe(328);
  });
  it("stays on screen", () => {
    const p = lib.toolbarPosition({ top: 2, bottom: 20, left: 390, right: 399 }, view, false, { width: 100, height: 30 });
    expect(p.top).toBe(28);
    expect(p.left).toBe(292);
  });
});

describe("<SelectionQuoteToolbar>", () => {
  let view: Mounted | null = null;
  afterEach(async () => { await view?.unmount(); view = null; });

  async function settle() {
    await act(async () => { await new Promise((r) => setTimeout(r, 30)); });
  }

  it("Quote hands over the message and the excerpt; Ask on the side the excerpt", async () => {
    const root = transcript();
    const quotes: string[] = [];
    const sides: string[] = [];
    view = await mount(<SelectionQuoteToolbar root={root} onQuote={(id, t) => quotes.push(`${id}:${t}`)} onAskSide={(t) => sides.push(t)} />);
    const text = root.querySelector("#a")!.firstChild!;
    select(text, 0, text, 12);
    document.dispatchEvent(new Event("selectionchange"));
    await settle();
    const bar = document.querySelector("[data-selection-quote]");
    expect(bar).not.toBeNull();
    await click([...bar!.querySelectorAll("button")].find((b) => b.textContent?.includes("Quote"))!);
    expect(quotes).toEqual(["m1:First answer"]);
    select(text, 0, text, 5);
    document.dispatchEvent(new Event("selectionchange"));
    await settle();
    await click([...document.querySelectorAll("[data-selection-quote] button")].find((b) => b.textContent?.includes("Ask on the side"))!);
    expect(sides).toEqual(["First"]);
  });

  it("has no Ask on the side where a side question cannot run", async () => {
    const root = transcript();
    view = await mount(<SelectionQuoteToolbar root={root} onQuote={() => {}} />);
    const text = root.querySelector("#a")!.firstChild!;
    select(text, 0, text, 12);
    document.dispatchEvent(new Event("selectionchange"));
    await settle();
    expect(document.querySelector("[data-selection-quote]")?.textContent).not.toContain("Ask on the side");
  });
});
