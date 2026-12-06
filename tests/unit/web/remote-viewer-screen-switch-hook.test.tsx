/**
 * `useViewerScreenSwitch` against live media queries: folding, unfolding or a mouse becoming the
 * main pointer must change the screen on the spot, with no reload, and the hand switches must be
 * offered only where the other screen can work.
 */
import { afterEach, describe, expect, it } from "bun:test";
import { useState } from "react";
import { click, installDom, installGlobal, mount, uninstallDom, type Mounted } from "../../helpers/react-dom.tsx";
import { useViewerScreenSwitch } from "../../../src/web/remote-viewer/use-remote-viewer-screen.ts";
import type { ViewerScreenChoice } from "../../../src/web/remote-viewer/remote-viewer-screen-choice.ts";

/** A device whose width and main pointer the test moves. */
const device = { width: 412, coarse: true, fine: false, touchPoints: 10 };
const listeners = new Set<() => void>();

function evaluate(query: string): boolean {
  if (query === "(max-width: 767px)") return device.width <= 767;
  if (query === "(pointer: coarse)") return device.coarse;
  if (query === "(pointer: fine)") return device.fine;
  return false;
}

function fakeMatchMedia(query: string) {
  return {
    media: query,
    get matches() { return evaluate(query); },
    addEventListener: (_: string, cb: () => void) => listeners.add(cb),
    removeEventListener: (_: string, cb: () => void) => listeners.delete(cb),
  };
}

let mounted: Mounted | null = null;

async function change(next: Partial<typeof device>) {
  Object.assign(device, next);
  const { act } = await import("react");
  await act(async () => { for (const cb of [...listeners]) cb(); });
}

function setup() {
  installDom();
  installGlobal("matchMedia", fakeMatchMedia);
  Object.defineProperty(navigator, "maxTouchPoints", { configurable: true, get: () => device.touchPoints });
}

afterEach(async () => {
  await mounted?.unmount();
  mounted = null;
  listeners.clear();
  Object.assign(device, { width: 412, coarse: true, fine: false, touchPoints: 10 });
  // An own property over the prototype's getter: deleting it puts the DOM's navigator back as it
  // was, which matters when the DOM is shared by the whole test process.
  if (typeof navigator !== "undefined") delete (navigator as unknown as Record<string, unknown>).maxTouchPoints;
  uninstallDom();
});

function Harness({ initial = "auto" }: { initial?: ViewerScreenChoice }) {
  const [choice, setChoice] = useState<ViewerScreenChoice>(initial);
  const s = useViewerScreenSwitch(choice, setChoice);
  return (
    <div data-testid="h" data-screen={s.screen} data-choice={choice}>
      {s.switchToDesktop && <button data-testid="to-desktop" onClick={s.switchToDesktop} />}
      {s.switchToTouch && <button data-testid="to-touch" onClick={s.switchToTouch} />}
    </div>
  );
}

const read = () => mounted!.container.querySelector('[data-testid="h"]') as HTMLElement;

describe("useViewerScreenSwitch", () => {
  it("keeps the touch screen when a foldable is unfolded to tablet width", async () => {
    setup();
    mounted = await mount(<Harness />);
    expect(read().dataset.screen).toBe("mobile");
    await change({ width: 1800 });
    expect(read().dataset.screen).toBe("mobile");
    await change({ width: 412 });
    expect(read().dataset.screen).toBe("mobile");
  });

  it("swaps to the desktop screen when a mouse becomes the main pointer, and back", async () => {
    setup();
    device.width = 1800;
    mounted = await mount(<Harness />);
    expect(read().dataset.screen).toBe("mobile");
    await change({ coarse: false, fine: true });
    expect(read().dataset.screen).toBe("desktop");
    await change({ coarse: true, fine: false });
    expect(read().dataset.screen).toBe("mobile");
  });

  it("gives a mouse-only desktop the desktop screen and no touch switch", async () => {
    setup();
    Object.assign(device, { width: 1800, coarse: false, fine: true, touchPoints: 0 });
    mounted = await mount(<Harness />);
    expect(read().dataset.screen).toBe("desktop");
    expect(read().querySelector('[data-testid="to-touch"]')).toBeNull();
  });

  it("offers no desktop switch on a phone-width screen, where it would not fit", async () => {
    setup();
    mounted = await mount(<Harness />);
    expect(read().querySelector('[data-testid="to-desktop"]')).toBeNull();
  });

  it("switches by hand on a wide touch device and stores only what differs from auto", async () => {
    setup();
    device.width = 1800;
    mounted = await mount(<Harness />);
    await click(read().querySelector('[data-testid="to-desktop"]'));
    expect(read().dataset.screen).toBe("desktop");
    expect(read().dataset.choice).toBe("desktop");
    await click(read().querySelector('[data-testid="to-touch"]'));
    expect(read().dataset.screen).toBe("mobile");
    expect(read().dataset.choice).toBe("auto");
  });

  it("lets a touch-screen laptop pick the touch screen by hand", async () => {
    setup();
    Object.assign(device, { width: 1800, coarse: false, fine: true, touchPoints: 10 });
    mounted = await mount(<Harness />);
    expect(read().dataset.screen).toBe("desktop");
    await click(read().querySelector('[data-testid="to-touch"]'));
    expect(read().dataset.screen).toBe("mobile");
    expect(read().dataset.choice).toBe("touch");
  });
});
