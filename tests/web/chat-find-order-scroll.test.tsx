/**
 * Find in chat, Messenger/Telegram style (ppm/204): the first hit is the newest message, Enter steps to
 * older ones (loading earlier pages when the loaded ones run out), Shift+Enter back to newer ones, there
 * is no wrap-around at either end, and a transcript that changes under the bar (streaming, a new
 * message, a page landing) never pulls the reader's scroll back to the current hit — only typing or
 * stepping scrolls.
 *
 * `hasOlder` is "there is more history to open" (older pages *or* folded compact segments, `hasMore` in
 * message-list.tsx); `onLoadOlder` is the transcript's own `loadMore` (it holds the reader's place while
 * a page goes in above), and may resolve before the page is on screen; `loadError` is its failure text.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { act } from "react";
import { installDom, installGlobal, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
setDefaultTimeout(15000); // the older-history cases wait on paced loads
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/chat-find");
const realPageWait = lib.findTuning.pageWaitMs;
const { ChatFindBar } = await import("../../src/web/components/chat/chat-find-bar");
const { usePanelStore } = await import("../../src/web/stores/panel-store");

/** A scroll element holding one row per id, oldest first, each saying "needle". */
function transcript(ids: string[]): HTMLElement {
  const wrap = document.createElement("div");
  wrap.setAttribute("data-tab-pool-id", "t1");
  wrap.innerHTML = `<div data-onboarding="chat"><div id="scroll">${ids.map((id) => row(id, `${id} says needle here`)).join("")}</div></div>`;
  document.body.appendChild(wrap);
  return wrap.querySelector<HTMLElement>("#scroll")!;
}
const row = (id: string, text: string) => `<div data-msg-id="${id}"><p>${text}</p></div>`;
const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
async function until(cond: () => boolean, ms = 1500) {
  for (let t = 0; t < ms && !cond(); t += 25) await wait(25);
}

describe("findRanges order (ppm/204)", () => {
  afterEach(() => { document.body.innerHTML = ""; });
  it("lists the newest match first", () => {
    const root = transcript(["m1", "m2", "m3"]);
    const ids = lib.findRanges(root, "needle").map((r) => r.startContainer.parentElement!.closest("[data-msg-id]")!.getAttribute("data-msg-id"));
    expect(ids).toEqual(["m3", "m2", "m1"]);
  });
});

describe("<ChatFindBar> order and scroll (ppm/204)", () => {
  let view: Mounted | null = null;
  let root: HTMLElement;
  let painted: Array<{ name: string; ranges: Range[] }> = [];
  let scrolls: Element[] = [];
  const proto = () => (window as unknown as { HTMLElement: { prototype: { scrollIntoView?: unknown } } }).HTMLElement.prototype;

  beforeEach(() => {
    painted = [];
    scrolls = [];
    lib.findTuning.pageWaitMs = 30; // a loader that lands nothing is given up on quickly
    (globalThis as { Highlight?: unknown }).Highlight = class { ranges: Range[]; size: number; constructor(...r: Range[]) { this.ranges = r; this.size = r.length; } };
    (globalThis as { CSS?: unknown }).CSS = { highlights: {
      set: (name: string, h: { ranges: Range[] }) => painted.push({ name, ranges: h.ranges }),
      delete: () => {},
    } };
    // scrollIntoView puts the transcript where the hit is: a stand-in position the tests can compare.
    proto().scrollIntoView = function (this: Element) { scrolls.push(this); root.scrollTop = 123; };
    usePanelStore.setState({ panels: { p1: { activeTabId: "t1", tabs: [] } } as never, focusedPanelId: "p1" } as never);
  });
  afterEach(async () => {
    await view?.unmount();
    view = null;
    document.body.innerHTML = "";
    delete (globalThis as { Highlight?: unknown }).Highlight;
    delete (globalThis as { CSS?: unknown }).CSS;
    delete proto().scrollIntoView;
    lib.findTuning.pageWaitMs = realPageWait;
  });

  type Props = { hasOlder?: boolean; onLoadOlder?: () => unknown; loading?: boolean; loadError?: string | null };
  const element = (props: Props) => <ChatFindBar root={root} openSignal={1} {...(props as object)} />;

  async function open(ids: string[], props: Props = {}) {
    root = transcript(ids);
    view = await mount(element(props));
    const input = document.querySelector<HTMLInputElement>("[data-chat-find-bar] input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "needle");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await wait(160);
    return input;
  }
  const bar = () => document.querySelector("[data-chat-find-bar]")!.textContent ?? "";
  const count = () => document.querySelector("[data-chat-find-count]")!.textContent;
  const key = (input: HTMLInputElement, k = "Enter", shiftKey = false) =>
    act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: k, shiftKey, bubbles: true })); });
  /** The message the highlighted "current" match sits in. */
  const current = () => {
    const last = painted.filter((p) => p.name === lib.FIND_CURRENT_HIGHLIGHT).at(-1);
    return last?.ranges[0]?.startContainer.parentElement?.closest("[data-msg-id]")?.getAttribute("data-msg-id") ?? null;
  };
  const scrolledTo = () => scrolls.at(-1)?.closest("[data-msg-id]")?.getAttribute("data-msg-id") ?? null;

  it("starts on the newest match, Enter goes to older ones and Shift+Enter back", async () => {
    const input = await open(["m1", "m2", "m3"]);
    expect(count()).toBe("1 of 3");
    expect(current()).toBe("m3");
    expect(scrolledTo()).toBe("m3");
    await key(input);
    expect(count()).toBe("2 of 3");
    expect(current()).toBe("m2");
    expect(scrolledTo()).toBe("m2");
    await key(input, "Enter", true);
    expect(current()).toBe("m3");
  });

  it("does not wrap: at the oldest match Enter stays and says so, at the newest Shift+Enter stays", async () => {
    const input = await open(["m1", "m2", "m3"]);
    await key(input, "Enter", true);
    expect(count()).toBe("1 of 3");
    expect(current()).toBe("m3");
    expect(bar()).not.toContain("No more results");
    await key(input);
    await key(input);
    expect(count()).toBe("3 of 3");
    await key(input);
    expect(count()).toBe("3 of 3");
    expect(current()).toBe("m1");
    expect(bar()).toContain("No more results");
    await key(input, "Enter", true);
    expect(count()).toBe("2 of 3");
    expect(bar()).not.toContain("No more results");
  });

  it("does not scroll again when the transcript changes under the bar", async () => {
    await open(["m1", "m2", "m3"]);
    scrolls.length = 0;
    root.insertAdjacentHTML("beforeend", row("m4", "nothing to find in this one"));
    await wait(450);
    expect(count()).toBe("1 of 3");
    expect(scrolls).toHaveLength(0);
  });

  it("leaves a reader who scrolled away where they are while the last message streams", async () => {
    await open(["m1", "m2", "m3"]);
    expect(root.scrollTop).toBe(123); // the step put the view on the hit
    root.scrollTop = 777; // the reader scrolls on by hand
    scrolls.length = 0;
    const text = root.querySelector("[data-msg-id='m3'] p")!.firstChild as Text;
    for (const more of [" more", " and more", " and still more"]) {
      text.nodeValue += more;
      await wait(100);
    }
    await wait(450);
    expect(root.scrollTop).toBe(777);
    expect(scrolls).toHaveLength(0);
  });

  it("keeps the current match when a newer message with a match arrives, and when an older one is prepended", async () => {
    const input = await open(["m1", "m2", "m3"]);
    await key(input); // m2
    scrolls.length = 0;
    root.insertAdjacentHTML("beforeend", row("m4", "m4 says needle too"));
    await wait(450);
    expect(count()).toBe("3 of 4");
    expect(current()).toBe("m2");
    root.insertAdjacentHTML("afterbegin", row("m0", "m0 says needle too"));
    await wait(450);
    expect(count()).toBe("3 of 5");
    expect(current()).toBe("m2");
    expect(scrolls).toHaveLength(0);
  });

  describe("older history", () => {
    it("loads earlier messages when stepping past the oldest loaded match, and goes on to the match found there", async () => {
      let loads = 0;
      const input = await open(["m1", "m2"], {
        hasOlder: true,
        // Page one holds no match; page two does. A page lands as rows prepended to the transcript.
        onLoadOlder: async () => {
          loads += 1;
          await Promise.resolve();
          root.insertAdjacentHTML("afterbegin", loads === 1 ? row("p1", "nothing here") : row("p2", "p2 says needle"));
        },
      });
      await key(input); // m1, the oldest loaded
      expect(count()).toBe("2 of 2+"); // more history exists, so the total is only what is loaded
      await key(input); // nothing older loaded, but older pages exist
      await until(() => current() === "p2");
      expect(loads).toBe(2);
      expect(count()).toBe("3 of 3+");
      expect(scrolledTo()).toBe("p2");
    });

    it("does not load earlier messages while there are still older matches on screen", async () => {
      let loads = 0;
      const input = await open(["m1", "m2", "m3"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await wait(450);
      expect(loads).toBe(0);
      expect(count()).toBe("2 of 3+");
    });

    it("a page with no match leaves the reader's position alone", async () => {
      let loads = 0;
      const input = await open(["m1", "m2"], {
        hasOlder: true,
        onLoadOlder: async () => {
          loads += 1;
          await new Promise((r) => setTimeout(r, 60)); // a page takes a moment, so the run is still going when looked at
          root.insertAdjacentHTML("afterbegin", row(`p${loads}`, "nothing here"));
        },
      });
      await key(input); // m1
      root.scrollTop = 500;
      scrolls.length = 0;
      await key(input);
      await until(() => loads >= 3);
      expect(loads).toBeGreaterThanOrEqual(3);
      expect(root.scrollTop).toBe(500);
      expect(scrolls).toHaveLength(0);
      expect(bar()).toContain("Searching older");
      await key(input, "Escape");
    });

    it("does not say there is nothing more while folded or unloaded history is left, and stops after 10 pages per Enter", async () => {
      let loads = 0;
      // The loader resolves and nothing lands: a page another load was already fetching, say.
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await until(() => loads >= 10, 8000);
      await wait(500);
      expect(loads).toBe(10);
      expect(bar()).toContain("Keep searching older");
      expect(bar()).not.toContain("No more results");
      await key(input); // Enter again goes on, for 10 more
      await until(() => loads >= 20, 8000);
      await wait(500);
      expect(loads).toBe(20);
    }, 30000);

    it("stops loading when the bar is closed", async () => {
      let loads = 0;
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await until(() => loads >= 2);
      expect(loads).toBeGreaterThanOrEqual(2); // it was loading, so stopping is something it did
      await key(input, "Escape");
      const at = loads;
      await wait(800);
      expect(loads).toBe(at);
    });

    it("stops loading on Shift+Enter, and when the query changes", async () => {
      let loads = 0;
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await until(() => loads >= 2);
      expect(loads).toBeGreaterThanOrEqual(2);
      await key(input, "Enter", true);
      let at = loads;
      await wait(800);
      expect(loads).toBe(at);
      await key(input);
      await until(() => loads >= at + 2);
      expect(loads).toBeGreaterThanOrEqual(at + 2);
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "needl");
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await wait(300); // past the typing debounce, which is when the new query takes over
      at = loads;
      await wait(800);
      expect(loads).toBeLessThanOrEqual(at + 1); // a call already in flight is not taken back
    });

    it("stops and shows the failure when the page could not be loaded", async () => {
      let loads = 0;
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await until(() => loads >= 2);
      expect(loads).toBeGreaterThanOrEqual(2);
      await act(async () => { await view!.rerender(element({ hasOlder: true, onLoadOlder: () => { loads += 1; }, loadError: "Could not load previous conversation" })); });
      await wait(100);
      const at = loads;
      await wait(800);
      expect(loads).toBe(at);
      expect(bar()).toContain("Could not load previous conversation");
      expect(bar()).not.toContain("Searching older");
    });

    it("calls the loader it has now, not the one it had when the run began", async () => {
      let first = 0;
      let second = 0;
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { first += 1; } });
      await key(input);
      await until(() => first >= 2);
      expect(first).toBeGreaterThanOrEqual(2);
      await act(async () => { await view!.rerender(element({ hasOlder: true, onLoadOlder: () => { second += 1; } })); });
      await until(() => second >= 1);
      expect(second).toBeGreaterThanOrEqual(1);
      const stale = first;
      await wait(300);
      expect(first).toBe(stale);
    });

    it("waits for a load the transcript started itself instead of asking for another", async () => {
      let loads = 0;
      const props = { hasOlder: true, onLoadOlder: () => { loads += 1; } };
      const input = await open(["m1"], { ...props, loading: true });
      await key(input);
      await wait(500);
      expect(loads).toBe(0);
      expect(bar()).toContain("Searching older");
      await act(async () => { await view!.rerender(element({ ...props, loading: false })); });
      await until(() => loads >= 1);
      expect(loads).toBeGreaterThanOrEqual(1);
      await key(input, "Escape");
    });

    it("goes to the match a load the transcript started itself brought in, without loading again", async () => {
      let loads = 0;
      const props = { hasOlder: true, onLoadOlder: () => { loads += 1; } };
      const input = await open(["m1"], { ...props, loading: true });
      await key(input); // at m1, the oldest; older history is already loading
      await wait(100);
      root.insertAdjacentHTML("afterbegin", row("p1", "p1 says needle"));
      await act(async () => { await view!.rerender(element({ ...props, loading: false })); });
      await until(() => current() === "p1");
      expect(current()).toBe("p1");
      expect(scrolledTo()).toBe("p1");
      expect(loads).toBe(0);
    });

    it("a match that arrives while there was none is gone to by the next Enter, not skipped", async () => {
      let loads = 0;
      root = transcript([]);
      root.insertAdjacentHTML("beforeend", row("m1", "nothing"));
      view = await mount(element({ hasOlder: true, onLoadOlder: () => { loads += 1; } }));
      const input = document.querySelector<HTMLInputElement>("[data-chat-find-bar] input")!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "needle");
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await wait(160);
      expect(count()).toBe("No results");
      root.insertAdjacentHTML("afterbegin", row("p1", "p1 says needle")); // a page the transcript loaded by itself
      await wait(450);
      expect(count()).toContain("1+");
      expect(scrolls).toHaveLength(0);
      await key(input);
      expect(count()).toBe("1 of 1+");
      expect(scrolledTo()).toBe("p1");
      expect(loads).toBe(0);
    });

    it("has an up arrow for older and a down arrow for newer, and the up arrow works with no match yet", async () => {
      const input = await open(["m1", "m2", "m3"]);
      const older = document.querySelector<HTMLButtonElement>("[aria-label='Older match']")!;
      const newer = document.querySelector<HTMLButtonElement>("[aria-label='Newer match']")!;
      expect(older.title).toBe("Older match (Enter)");
      expect(newer.title).toBe("Newer match (Shift+Enter)");
      await act(async () => { older.click(); });
      expect(count()).toBe("2 of 3");
      await act(async () => { newer.click(); });
      expect(count()).toBe("1 of 3");
      await view!.unmount();
      document.body.innerHTML = "";
      let loads = 0;
      root = transcript(["m1"]);
      view = await mount(element({ hasOlder: true, onLoadOlder: () => { loads += 1; } }));
      const box = document.querySelector<HTMLInputElement>("[data-chat-find-bar] input")!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(box, "absent");
        box.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await wait(160);
      const up = document.querySelector<HTMLButtonElement>("[aria-label='Older match']")!;
      expect(up.disabled).toBe(false); // nothing found here, but older history exists: a phone has no Enter
      await act(async () => { up.click(); });
      await until(() => loads >= 1);
      expect(loads).toBeGreaterThanOrEqual(1);
      await key(box, "Escape");
      void input;
    });

    it("offers Keep searching older as a button once the 10 pages are used, and it goes on", async () => {
      let loads = 0;
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await until(() => loads >= 10, 8000);
      await wait(300);
      expect(loads).toBe(10);
      const more = [...document.querySelectorAll<HTMLButtonElement>("[data-chat-find-bar] button")].find((b) => b.textContent === "Keep searching older")!;
      expect(more).toBeDefined();
      await act(async () => { more.click(); });
      await until(() => loads >= 20, 8000);
      await wait(300);
      expect(loads).toBe(20);
    }, 30000);

    it("does not open older history for an empty box, by Enter or by the up arrow", async () => {
      let loads = 0;
      root = transcript(["m1", "m2"]);
      view = await mount(element({ hasOlder: true, onLoadOlder: () => { loads += 1; } }));
      const input = document.querySelector<HTMLInputElement>("[data-chat-find-bar] input")!;
      await wait(200);
      await key(input);
      const up = document.querySelector<HTMLButtonElement>("[aria-label='Older match']")!;
      expect(up.disabled).toBe(true);
      await act(async () => { up.click(); });
      await wait(400);
      expect(loads).toBe(0);
      expect(bar()).not.toContain("Searching older");
    });

    it("shows one link at a time: Keep searching older replaces Load earlier messages", async () => {
      let loads = 0;
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
      await key(input);
      await until(() => loads >= 10, 8000);
      await wait(300);
      const names = () => [...document.querySelectorAll("[data-chat-find-bar] button")].map((b) => b.textContent);
      expect(names()).toContain("Keep searching older");
      expect(names()).not.toContain("Load earlier messages");
    }, 30000);

    it("keeps a way to load older history when the transcript's own load fails after the pages are used up", async () => {
      let loads = 0;
      const load = () => { loads += 1; };
      const input = await open(["m1"], { hasOlder: true, onLoadOlder: load });
      await key(input);
      await until(() => loads >= 10, 8000);
      await wait(300);
      await act(async () => { await view!.rerender(element({ hasOlder: true, onLoadOlder: load, loadError: "Could not load previous conversation" })); });
      const names = [...document.querySelectorAll("[data-chat-find-bar] button")].map((b) => b.textContent);
      expect(bar()).toContain("Could not load previous conversation");
      expect(names).toContain("Load earlier messages");
      expect(names).not.toContain("Keep searching older");
    }, 30000);

    it("no longer claims to search only what is loaded", async () => {
      await open(["m1"], { hasOlder: true, onLoadOlder: () => {} });
      expect(bar()).not.toContain("Searches the messages loaded here");
      expect(bar()).toContain("Load earlier messages");
    });

    it("says there is nothing more once the history is all open", async () => {
      const input = await open(["m1", "m2"], { hasOlder: false });
      await key(input);
      await key(input);
      expect(count()).toBe("2 of 2");
      expect(bar()).toContain("No more results");
    });
  });
});
