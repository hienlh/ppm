/**
 * While the Console Host's page is framed, PPM's toasts move to a corner clear of it, and a toast
 * or tooltip that still lands on it is hidden on its own (a hidden toast is said on PPM's strip
 * instead). Menus and popovers the person opens are left alone. Geometry first, then the live
 * guard against stubbed rects (happy-dom has no layout).
 */
import { afterAll, describe, expect, it } from "bun:test";
import { mount, uninstallDom } from "../../helpers/react-dom.tsx";

afterAll(uninstallDom);

const { act } = await import("react");
const placement = await import("../../../src/web/components/console-host/console-host-overlay-placement");
const presence = await import("../../../src/web/components/console-host/console-host-frame-presence");
const { intersects, toastArea, toastPositionClearOf } = placement;

const box = (left: number, top: number, right: number, bottom: number) => ({ left, top, right, bottom });
const rect = (b: ReturnType<typeof box>) => () => ({ ...b, x: b.left, y: b.top, width: b.right - b.left, height: b.bottom - b.top, toJSON() {} }) as DOMRect;
const frames = async () => { for (let i = 0; i < 4; i++) await act(async () => { await new Promise((r) => setTimeout(r, 20)); }); };

describe("toast placement", () => {
  it("keeps the app's corner when no frame is there or it is clear", () => {
    expect(toastPositionClearOf("bottom-left", [], 1440, 900)).toBe("bottom-left");
    expect(toastPositionClearOf("bottom-left", [box(680, 0, 1440, 520)], 1440, 900)).toBe("bottom-left");
  });

  it("moves to the first clear corner when the frame covers its own", () => {
    // A Remote Desktop window low on the left, as in the e2e.
    expect(toastPositionClearOf("bottom-left", [box(280, 380, 1040, 900)], 1440, 900)).toBe("bottom-right");
    // Low across the whole width: the top right is next.
    expect(toastPositionClearOf("bottom-left", [box(0, 500, 1440, 900)], 1440, 900)).toBe("top-right");
  });

  it("stays put when every corner is covered (the toast is then hidden one by one)", () => {
    expect(toastPositionClearOf("top-center", [box(0, 28, 390, 844)], 390, 844)).toBe("top-center");
    expect(toastPositionClearOf("bottom-left", [box(0, 0, 1440, 900)], 1440, 900)).toBe("bottom-left");
  });

  it("estimates sonner's area: 356 wide 24 from the edge, full width with 16 below 600", () => {
    expect(toastArea("bottom-right", 1440, 900)).toEqual(box(1440 - 24 - 356, 900 - 24 - 180, 1440 - 24, 900 - 24));
    expect(toastArea("top-center", 390, 844)).toEqual(box(16, 16, 374, 196));
    expect(intersects(box(0, 0, 10, 10), box(10, 0, 20, 10))).toBe(false);
  });
});

describe("the live guard", () => {
  function Framed({ frame }: { frame: { current: Element | null } }) {
    presence.useConsoleHostFrameMark(true, frame);
    return null;
  }
  function Toaster() {
    return <span data-testid="toast-position">{presence.useToastPositionClearOfConsoleHost("bottom-left")}</span>;
  }
  const add = (html: string, b: ReturnType<typeof box>) => {
    const holder = document.createElement("div");
    holder.innerHTML = html;
    const el = holder.firstElementChild as HTMLElement;
    el.getBoundingClientRect = rect(b);
    document.body.appendChild(el);
    return el;
  };

  it("hides what lands on the frame, says the hidden toast, and lets go when the frame goes", async () => {
    const iframe = document.createElement("iframe");
    iframe.getBoundingClientRect = rect(box(100, 100, 600, 500));
    const frame = { current: iframe };
    const toastOver = add('<li data-sonner-toast data-type="error"><div data-title>Chat failed</div><div data-description>quota</div></li>', box(120, 120, 400, 180));
    const toastClear = add('<li data-sonner-toast><div data-title>Saved</div></li>', box(700, 120, 900, 180));
    const tooltipOver = add('<div data-radix-popper-content-wrapper><div data-slot="tooltip-content">Restart</div></div>', box(150, 300, 260, 330));
    const menuOver = add('<div data-radix-popper-content-wrapper><div role="menu">Copy</div></div>', box(150, 350, 260, 420));
    const heard: { text: string; tone: string }[] = [];
    const stop = presence.onToastHiddenOverConsoleHost((t) => heard.push(t));

    const view = await mount(<><Framed frame={frame} /><Toaster /></>);
    await frames();
    const over = (el: Element) => el.hasAttribute(presence.OVER_FRAME_ATTR);
    expect(document.documentElement.hasAttribute(presence.CONSOLE_HOST_FRAME_ATTR)).toBe(true);
    expect({ toastOver: over(toastOver), toastClear: over(toastClear), tooltipOver: over(tooltipOver), menuOver: over(menuOver) })
      .toEqual({ toastOver: true, toastClear: false, tooltipOver: true, menuOver: false });
    expect(heard).toEqual([{ text: "Chat failed: quota", tone: "error" }]);
    // happy-dom's 1024 x 768 viewport: the frame reaches the bottom-left toast area, so they move.
    iframe.getBoundingClientRect = rect(box(0, 500, 500, 768));
    await frames();
    expect(document.body.querySelector('[data-testid="toast-position"]')?.textContent).toBe("bottom-right");
    expect(heard.length).toBe(1); // said once per text, not every frame

    await view.unmount();
    expect(document.documentElement.hasAttribute(presence.CONSOLE_HOST_FRAME_ATTR)).toBe(false);
    expect([toastOver, tooltipOver].some(over)).toBe(false);
    stop();
    for (const el of [toastOver, toastClear, tooltipOver, menuOver]) el.remove();
  });

  it("goes back to the app's corner once no frame is shown", async () => {
    const view = await mount(<Toaster />);
    expect(document.body.querySelector('[data-testid="toast-position"]')?.textContent).toBe("bottom-left");
    await view.unmount();
  });
});
