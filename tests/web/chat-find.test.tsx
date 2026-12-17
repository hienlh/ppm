/**
 * Find in chat (ppm/152, Claude Code 2.1.346's "Find in session"): matches in the rendered
 * transcript, stepped with Enter, opened by the shortcut only for the chat that owns the keyboard.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { installDom, installGlobal, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
// The bar searches again when the transcript changes.
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/chat-find");
const { ChatFindBar } = await import("../../src/web/components/chat/chat-find-bar");
const { usePanelStore } = await import("../../src/web/stores/panel-store");

function transcript(): HTMLElement {
  const wrap = document.createElement("div");
  wrap.setAttribute("data-tab-pool-id", "t1");
  wrap.innerHTML = `<div data-onboarding="chat"><div id="scroll">
    <p>Alpha beta ALPHA</p><p>gamma <b>alpha</b></p><textarea>alpha typed</textarea>
  </div></div>`;
  document.body.appendChild(wrap);
  return wrap.querySelector<HTMLElement>("#scroll")!;
}

describe("findRanges", () => {
  afterEach(() => { document.body.innerHTML = ""; });
  it("finds every match, case-insensitive, outside text fields, newest first (ppm/204)", () => {
    const root = transcript();
    const r = lib.findRanges(root, "alpha");
    expect(r.map((x) => x.toString())).toEqual(["alpha", "ALPHA", "Alpha"]);
  });
  it("finds nothing for a blank query, and stops at the cap", () => {
    const root = transcript();
    expect(lib.findRanges(root, "  ")).toEqual([]);
    expect(lib.findRanges(root, "a", 2)).toHaveLength(2);
  });
});

describe("stepIndex and findCountLabel", () => {
  it("stops at both ends instead of wrapping (ppm/204)", () => {
    expect(lib.stepIndex(2, 3, 1)).toBe(2);
    expect(lib.stepIndex(0, 3, -1)).toBe(0);
    expect(lib.stepIndex(1, 3, 1)).toBe(2);
    expect(lib.stepIndex(1, 3, -1)).toBe(0);
    expect(lib.stepIndex(-1, 3, 1)).toBe(0);
    expect(lib.stepIndex(0, 0, 1)).toBe(-1);
  });
  it("says where it is", () => {
    expect(lib.findCountLabel(2, 12, false)).toBe("3 of 12");
    expect(lib.findCountLabel(0, 0, false)).toBe("No results");
    expect(lib.findCountLabel(0, 2000, true)).toBe("1 of 2,000+");
  });
});

describe("<ChatFindBar>", () => {
  let view: Mounted | null = null;
  let root: HTMLElement;
  const painted: Array<{ name: string; size: number }> = [];
  beforeEach(async () => {
    painted.length = 0;
    // A stand-in for the CSS Custom Highlight API, which happy-dom does not have.
    (globalThis as { Highlight?: unknown }).Highlight = class { size: number; constructor(...r: Range[]) { this.size = r.length; } };
    (globalThis as { CSS?: unknown }).CSS = { highlights: {
      set: (name: string, h: { size: number }) => painted.push({ name, size: h.size }),
      delete: () => {},
    } };
    usePanelStore.setState({ panels: { p1: { activeTabId: "t1", tabs: [] } } as never, focusedPanelId: "p1" } as never);
    root = transcript();
    view = await mount(<ChatFindBar root={root} />);
  });
  afterEach(async () => {
    await view?.unmount();
    view = null;
    document.body.innerHTML = "";
    delete (globalThis as { Highlight?: unknown }).Highlight;
    delete (globalThis as { CSS?: unknown }).CSS;
  });

  async function settle() {
    await act(async () => { await new Promise((r) => setTimeout(r, 160)); });
  }

  it("opens on Ctrl+F from the page, counts and steps through matches, and Escape closes it", async () => {
    const e = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true });
    await act(async () => { document.dispatchEvent(e); });
    expect(e.defaultPrevented).toBe(true);
    const input = document.querySelector<HTMLInputElement>("[data-chat-find-bar] input")!;
    expect(input).not.toBeNull();
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(input, "alpha");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await settle();
    const count = () => document.querySelector("[data-chat-find-count]")!.textContent;
    expect(count()).toBe("1 of 3");
    expect(painted.at(-1)).toEqual({ name: lib.FIND_CURRENT_HIGHLIGHT, size: 1 });
    await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
    expect(count()).toBe("2 of 3");
    await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true })); });
    expect(count()).toBe("1 of 3");
    // No wrap-around at the newest match (ppm/204).
    await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true, bubbles: true })); });
    expect(count()).toBe("1 of 3");
    await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(document.querySelector("[data-chat-find-bar]")).toBeNull();
  });

  it("leaves Ctrl+F alone when focus is outside the chat, or another tab owns the keyboard", async () => {
    const other = document.createElement("input");
    document.body.appendChild(other);
    other.focus();
    const e = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true });
    await act(async () => { other.dispatchEvent(e); });
    expect(e.defaultPrevented).toBe(false);
    other.blur();
    usePanelStore.setState({ panels: { p1: { activeTabId: "other", tabs: [] } } as never, focusedPanelId: "p1" } as never);
    const e2 = new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true, cancelable: true });
    await act(async () => { document.dispatchEvent(e2); });
    expect(e2.defaultPrevented).toBe(false);
    expect(document.querySelector("[data-chat-find-bar]")).toBeNull();
  });

  it("opens from the ··· menu's signal and offers older messages when there are some", async () => {
    let loads = 0;
    // A browser can run a frame callback before React has put the bar on screen; run them at once.
    const raf = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => { cb(0); return 0; }) as typeof raf;
    try {
      await view!.rerender(<ChatFindBar root={root} openSignal={1} hasOlder onLoadOlder={() => { loads += 1; }} />);
    } finally {
      globalThis.requestAnimationFrame = raf;
    }
    const bar = document.querySelector("[data-chat-find-bar]")!;
    // Typing goes straight into the box: the phone opens it from the menu, with no shortcut.
    expect(document.activeElement).toBe(bar.querySelector("input"));
    expect(bar.textContent).toContain("Searches the messages loaded here.");
    await click([...bar.querySelectorAll("button")].find((b) => b.textContent === "Load earlier messages")!);
    expect(loads).toBe(1);
  });
});
