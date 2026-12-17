/**
 * Find in chat, Messenger/Telegram style (ppm/204): the first hit is the newest message, Enter steps to
 * older ones (loading earlier pages when the loaded ones run out), Shift+Enter back to newer ones, and a
 * transcript that changes under the bar (streaming, a new message, a page landing) never pulls the
 * reader's scroll back to the current hit — only typing or stepping scrolls.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { installDom, installGlobal, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/chat-find");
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
  });

  async function open(ids: string[], props: { hasOlder?: boolean; onLoadOlder?: () => unknown } = {}) {
    root = transcript(ids);
    view = await mount(<ChatFindBar root={root} openSignal={1} {...(props as object)} />);
    const input = document.querySelector<HTMLInputElement>("[data-chat-find-bar] input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "needle");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await wait(160);
    return input;
  }
  const count = () => document.querySelector("[data-chat-find-count]")!.textContent;
  const key = (input: HTMLInputElement, shiftKey = false) =>
    act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", shiftKey, bubbles: true })); });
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
    await key(input, true);
    expect(current()).toBe("m3");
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
    expect(count()).toBe("2 of 2");
    await key(input); // nothing older loaded, but older pages exist
    await wait(900);
    expect(loads).toBe(2);
    expect(count()).toBe("3 of 3");
    expect(current()).toBe("p2");
    expect(scrolledTo()).toBe("p2");
  });

  it("does not load earlier messages while there are still older matches on screen", async () => {
    let loads = 0;
    const input = await open(["m1", "m2", "m3"], { hasOlder: true, onLoadOlder: () => { loads += 1; } });
    await key(input);
    await wait(450);
    expect(loads).toBe(0);
    expect(count()).toBe("2 of 3");
  });
});
