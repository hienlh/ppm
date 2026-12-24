import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import { act, useState } from "react";
import { useKeepPlaceAcrossLooks } from "../../src/web/hooks/use-keep-place-across-looks";
import { PIN_OFFSET_PX, useScrollAnchorPin, type AnchorPinHandle } from "../../src/web/hooks/use-scroll-anchor-pin";
import { jumpToEdit } from "../../src/web/components/chat/jump-to-edit";
import { useSettingsStore } from "../../src/web/stores/settings-store";

/**
 * The scroller is 600px tall; a child's place is its `data-top` in the content minus the scroll.
 * A `data-clip` box shows that many pixels of a `data-full` tall content.
 */
function layOut(scroller: HTMLElement) {
  let scrollTop = 0;
  Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => (scroller.dataset.hidden ? 0 : 600) });
  Object.defineProperty(scroller, "scrollTop", { configurable: true, get: () => scrollTop, set: (v: number) => { scrollTop = v; } });
  const rect = (top: number, height: number) => ({ top, bottom: top + height, height, left: 0, right: 0, width: 0, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
  scroller.getBoundingClientRect = () => rect(0, 600);
  return () => {
    scroller.querySelectorAll<HTMLElement>("[data-top]").forEach((n) => {
      n.getBoundingClientRect = () => rect(Number(n.dataset.top) - scrollTop, Number(n.dataset.height ?? 20));
    });
    scroller.querySelectorAll<HTMLElement>("[data-clip]").forEach((n) => {
      Object.defineProperty(n, "clientHeight", { configurable: true, get: () => Number(n.dataset.clip) });
      Object.defineProperty(n, "scrollHeight", { configurable: true, get: () => Number(n.dataset.full) });
    });
  };
}

/** Longer than the hook waits for scrolling to stop. */
const rest = () => new Promise((r) => setTimeout(r, 250));
/** The size observers, so a test can report a size change as the browser would. */
const resizes = new Set<() => void>();
installDom();
installGlobal("ResizeObserver", class {
  constructor(private cb: () => void) {}
  observe() { resizes.add(this.cb); }
  unobserve() {}
  disconnect() { resizes.delete(this.cb); }
});
installGlobal("CSS", { escape: (s: string) => s });
afterAll(uninstallDom);

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  useSettingsStore.setState({ shellCommandStyle: "card" });
});

/** A long reply: a call, some words, a call. In the Claude Code look the first call is 300px taller. */
async function open({ following = false, collapsed = 0 } = {}) {
  let kept = 0;
  let pin: AnchorPinHandle | null = null;
  function Chat() {
    const [el, setEl] = useState<HTMLDivElement | null>(null);
    const tall = useSettingsStore((s) => s.shellCommandStyle) === "terminal";
    pin = useScrollAnchorPin(el);
    // As the chat list does: moving the position back ends any pin.
    useKeepPlaceAcrossLooks(el, () => following, () => { kept++; pin!.keepHere(); });
    const extra = tall ? 300 : 0;
    const above = collapsed ? 60 : 0;
    return (
      <div ref={setEl} data-scroller="">
        <div>
          {!!collapsed && (
            // A message from another chat: two lines shown, the rest clipped.
            <div data-msg-id="from" data-top="0" data-height="40">
              <div className="md-chat" style={{ overflowY: "hidden" }} data-clip="40" data-full={collapsed * 20}>
                {Array.from({ length: collapsed }, (_, i) => <p key={i} data-top={i * 20}>clipped {i}</p>)}
              </div>
            </div>
          )}
          <div data-msg-id="a" data-top={above} data-height={300 + extra}>
            {tall
              ? <section key="t1" data-tool-ref="t1" data-top={above} data-height="400" />
              : <div key="t1" data-tool-ref="t1" data-top={above} data-height="100" />}
            <div className="md-chat"><p id="words" data-top={above + 100 + extra}>words</p></div>
            <div data-tool-ref="t2" data-top={above + 200 + extra} data-height="100" />
          </div>
          <div data-msg-id="z" data-top={above + 300 + extra} data-height="2000" />
        </div>
      </div>
    );
  }
  view = await mount(<Chat />);
  const scroller = view.container.querySelector<HTMLElement>("[data-scroller]")!;
  const relayout = layOut(scroller);
  relayout();
  const flip = async (style: "card" | "terminal") => {
    await act(async () => { useSettingsStore.setState({ shellCommandStyle: style }); });
    relayout();
    await act(rest);
  };
  const scroll = async (to: number) => {
    scroller.scrollTop = to;
    await act(async () => { scroller.dispatchEvent(new Event("scroll")); await rest(); });
  };
  const resized = async () => { await act(async () => { resizes.forEach((r) => r()); await rest(); }); };
  const offset = (sel: string) => scroller.querySelector(sel)!.getBoundingClientRect().top;
  return { scroller, flip, scroll, offset, resized, kept: () => kept, pin: () => pin! };
}

/** Switch while the chat is hidden (Settings on a phone); it is not put back until shown. */
async function hiddenSwitch(chat: Awaited<ReturnType<typeof open>>) {
  await chat.scroll(90);
  chat.scroller.dataset.hidden = "1";
  await chat.flip("terminal");
}

describe("switching the look keeps the reading spot (ppm/313)", () => {
  it("holds the paragraph being read when the calls above it grow, and back again", async () => {
    const chat = await open();
    await chat.scroll(90);
    await chat.flip("terminal");
    expect(chat.offset("#words")).toBe(10);
    await chat.flip("card");
    expect(chat.offset("#words")).toBe(10);
    expect(chat.kept()).toBe(2);
  });

  it("is not misled by the hidden lines of a collapsed message above the reader", async () => {
    const chat = await open({ collapsed: 50 });
    await chat.scroll(150);
    await chat.flip("terminal");
    expect(chat.offset("#words")).toBe(10);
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
    await act(async () => { resizes.forEach((r) => r()); });
    expect(chat.offset("#words")).toBe(10);
    await act(async () => { chat.scroller.dispatchEvent(new Event("wheel")); });
    chat.scroller.scrollTop += 40;
    await act(async () => { resizes.forEach((r) => r()); });
    expect(chat.offset("#words")).toBe(-30);
  });

  it("leaves a chat that follows its bottom to the follower", async () => {
    const chat = await open({ following: true });
    await chat.scroll(90);
    await chat.flip("terminal");
    expect(chat.scroller.scrollTop).toBe(90);
    expect(chat.kept()).toBe(0);
  });

  it("puts the place back when a chat hidden during the switch is shown again", async () => {
    const chat = await open();
    await hiddenSwitch(chat);
    expect(chat.scroller.scrollTop).toBe(90);
    delete chat.scroller.dataset.hidden;
    await chat.resized();
    expect(chat.offset("#words")).toBe(10);
  });

  it("gives way to a jump made while the place waits", async () => {
    const chat = await open();
    await hiddenSwitch(chat);
    delete chat.scroller.dataset.hidden;
    // A turn link: the row is pinned under the top.
    await act(async () => { chat.pin().pin(chat.scroller.querySelector<HTMLElement>('[data-msg-id="z"]')!); });
    await chat.resized();
    expect(chat.offset('[data-msg-id="z"]')).toBe(PIN_OFFSET_PX);
    expect(chat.pin().pinned()).not.toBeNull();
  });

  it("gives way to the bottom button", async () => {
    const chat = await open();
    await hiddenSwitch(chat);
    delete chat.scroller.dataset.hidden;
    await act(async () => { chat.pin().follow(); });
    chat.scroller.scrollTop = 2000;
    await chat.resized();
    expect(chat.scroller.scrollTop).toBe(2000);
  });

  it("gives way to a jump to an edit", async () => {
    const chat = await open();
    await hiddenSwitch(chat);
    delete chat.scroller.dataset.hidden;
    chat.scroller.scrollTo = ((o: ScrollToOptions) => { chat.scroller.scrollTop = o.top!; }) as typeof chat.scroller.scrollTo;
    let stop = () => {};
    await act(async () => { stop = jumpToEdit(chat.scroller, "t2-0"); });
    const landed = chat.scroller.scrollTop;
    await chat.resized();
    stop();
    expect(chat.scroller.scrollTop).toBe(landed);
  });
});
