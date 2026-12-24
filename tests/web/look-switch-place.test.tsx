import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import { act, useState } from "react";
import { useKeepPlaceAcrossLooks } from "../../src/web/hooks/use-keep-place-across-looks";
import { useSettingsStore } from "../../src/web/stores/settings-store";

/** The scroller is 600px tall; a child's place is its `data-top` in the content minus the scroll. */
function layOut(scroller: HTMLElement) {
  let scrollTop = 0;
  Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => (scroller.dataset.hidden ? 0 : 600) });
  Object.defineProperty(scroller, "scrollTop", { configurable: true, get: () => scrollTop, set: (v: number) => { scrollTop = v; } });
  const rect = (top: number, height: number) => ({ top, bottom: top + height, height, left: 0, right: 0, width: 0, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
  const place = (node: HTMLElement) => () => rect(Number(node.dataset.top) - scrollTop, Number(node.dataset.height ?? 20));
  scroller.getBoundingClientRect = () => rect(0, 600);
  return () => scroller.querySelectorAll<HTMLElement>("[data-top]").forEach((n) => { n.getBoundingClientRect = place(n); });
}

const frames = () => new Promise((r) => setTimeout(r, 80));
/** The size observers, so a test can report a size change as the browser would. */
const resizes = new Set<() => void>();
installDom();
installGlobal("ResizeObserver", class {
  constructor(private cb: () => void) {}
  observe() { resizes.add(this.cb); }
  unobserve() {}
  disconnect() { resizes.delete(this.cb); }
});
afterAll(uninstallDom);

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  useSettingsStore.setState({ shellCommandStyle: "card" });
});

/** A long reply: a call, some words, a call. In the Claude Code look the first call is 300px taller. */
async function open(following = false) {
  let kept = 0;
  let relayout = () => {};
  function Chat() {
    const [el, setEl] = useState<HTMLDivElement | null>(null);
    const tall = useSettingsStore((s) => s.shellCommandStyle) === "terminal";
    useKeepPlaceAcrossLooks(el, () => following, () => { kept++; });
    const extra = tall ? 300 : 0;
    return (
      <div ref={setEl} data-scroller="">
        <div data-msg-id="a">
          {tall
            ? <section key="t1" data-tool-ref="t1" data-top="0" data-height="400" />
            : <div key="t1" data-tool-ref="t1" data-top="0" data-height="100" />}
          <div className="md-chat"><p data-top={100 + extra}>words</p></div>
          <div data-tool-ref="t2" data-top={200 + extra} data-height="100" />
        </div>
      </div>
    );
  }
  view = await mount(<Chat />);
  const scroller = view.container.querySelector<HTMLElement>("[data-scroller]")!;
  relayout = layOut(scroller);
  relayout();
  const flip = async (style: "card" | "terminal") => {
    await act(async () => { useSettingsStore.setState({ shellCommandStyle: style }); });
    relayout();
    await act(frames);
  };
  const scroll = async (to: number) => {
    scroller.scrollTop = to;
    await act(async () => { scroller.dispatchEvent(new Event("scroll")); await frames(); });
  };
  const offset = (sel: string) => scroller.querySelector(sel)!.getBoundingClientRect().top;
  const resized = async () => { await act(async () => { resizes.forEach((r) => r()); await frames(); }); };
  return { scroller, flip, scroll, offset, resized, kept: () => kept };
}

describe("switching the look keeps the reading spot (ppm/313)", () => {
  it("holds the paragraph being read when the calls above it grow, and back again", async () => {
    const chat = await open();
    await chat.scroll(90);
    await chat.flip("terminal");
    expect(chat.offset("p")).toBe(10);
    await chat.flip("card");
    expect(chat.offset("p")).toBe(10);
    expect(chat.kept()).toBe(2);
  });

  it("counts a call a fraction of a pixel over the edge as the one being read", async () => {
    const chat = await open();
    await chat.scroll(200.4);
    await chat.flip("terminal");
    expect(chat.offset('[data-tool-ref="t2"]')).toBeCloseTo(-0.4);
  });

  it("holds a call that is drawn as another element", async () => {
    const chat = await open();
    await chat.scroll(195);
    await chat.flip("terminal");
    expect(chat.offset('[data-tool-ref="t2"]')).toBe(5);
  });

  it("holds the place through a later layout, until the reader takes over", async () => {
    const chat = await open();
    await chat.scroll(90);
    await chat.flip("terminal");
    chat.scroller.scrollTop += 40;
    await chat.resized();
    expect(chat.offset("p")).toBe(10);
    await act(async () => { chat.scroller.dispatchEvent(new Event("wheel")); });
    chat.scroller.scrollTop += 40;
    await chat.resized();
    expect(chat.offset("p")).toBe(-30);
  });

  it("leaves a chat that follows its bottom to the follower", async () => {
    const chat = await open(true);
    await chat.scroll(90);
    await chat.flip("terminal");
    expect(chat.scroller.scrollTop).toBe(90);
    expect(chat.kept()).toBe(0);
  });

  it("puts the place back when a chat hidden during the switch is shown again", async () => {
    const chat = await open();
    await chat.scroll(90);
    chat.scroller.dataset.hidden = "1";
    await chat.flip("terminal");
    expect(chat.scroller.scrollTop).toBe(90);
    delete chat.scroller.dataset.hidden;
    await chat.resized();
    expect(chat.offset("p")).toBe(10);
  });
});
