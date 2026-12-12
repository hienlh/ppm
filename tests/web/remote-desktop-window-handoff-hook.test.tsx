/**
 * "Open in new window" for Remote Desktop (TS 66df9ffcb, 57845a8ce): the box's side and the separate window's
 * side of `useRemoteDesktopWindowHandoff`, against another window played by this test through the same
 * `localStorage` record and `BroadcastChannel` the real windows share. TS checks this in a real Chromium
 * against its own server (`remote-desktop-new-window-e2e.mjs`); ppm-rs serves the same page, so the rules are
 * pinned here.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom("http://ppm.test:8080/");
const { createElement } = await import("react");
const { act } = await import("react");
const handoff = await import("../../src/web/lib/remote-desktop-window-handoff");
const { useRemoteDesktopWindowHandoff } = await import("../../src/web/components/console-host/use-remote-desktop-window-handoff");
const { ConsoleHostContainer } = await import("../../src/web/components/console-host/console-host-container");
type Handoff = ReturnType<typeof useRemoteDesktopWindowHandoff>;

const { HANDOFF_CHANNEL, HOLDER_STORAGE_KEY, HOLDER_FRESH_MS, THIS_WINDOW_ID } = handoff;
const OTHER = "w-other-window";
const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));

let latest: Handoff | null = null;
function Probe({ holder }: { holder: boolean }) {
  latest = useRemoteDesktopWindowHandoff({ holder });
  return null;
}

/** The other window: its own channel end, and everything it heard. */
let peer: BroadcastChannel;
let heard: Array<{ type: string; id: string }> = [];
let mounted: Mounted | null = null;
const realOpen = window.open;
const realClose = window.close;

async function start(holder: boolean): Promise<void> {
  peer = new BroadcastChannel(HANDOFF_CHANNEL);
  peer.onmessage = (ev) => heard.push(ev.data);
  mounted = await mount(createElement(Probe, { holder }));
}
/** A message from the other window, and the render it causes. */
async function fromOther(message: { type: string; id: string }): Promise<void> {
  await act(async () => { peer.postMessage(message); await tick(20); });
}
const record = () => handoff.parseHolder(localStorage.getItem(HOLDER_STORAGE_KEY));
const settle = () => act(async () => { await tick(20); });

afterEach(async () => {
  await mounted?.unmount();
  mounted = null;
  peer?.close();
  heard = [];
  latest = null;
  localStorage.clear();
  window.open = realOpen;
  window.close = realClose;
});
afterAll(uninstallDom);

describe("PPM's own Remote Desktop box", () => {
  it("opens the separate window at ?remoteDesktopWindow=1 and stops holding the session here", async () => {
    const opened: Array<[string, string, string]> = [];
    const other = { closed: false, focus() {} };
    window.open = ((url: string, name: string, features: string) => { opened.push([url, name, features]); return other; }) as never;
    await start(false);
    expect(latest!.elsewhere).toBeNull();
    let ok = false;
    await act(async () => { ok = latest!.popOut(); });
    expect(ok).toBe(true);
    expect(opened).toHaveLength(1);
    expect(opened[0]![0]).toBe("http://ppm.test:8080/?remoteDesktopWindow=1");
    expect(handoff.isRemoteDesktopWindowAddress(new URL(opened[0]![0]).search)).toBe(true);
    expect(opened[0]![1]).toBe("ppm-remote-desktop");
    expect(opened[0]![2]).toStartWith("popup,");
    // The box unmounts its viewer (and so its connection) at once, and can bring the window forward.
    expect(latest!.elsewhere).toBe("open");
    expect(latest!.showOther).toBeDefined();
    // Closing the separate window shows here within a second, with no message from it.
    other.closed = true;
    await act(async () => { await tick(1_150); });
    expect(latest!.elsewhere).toBe("closed");
  });

  it("keeps the session where it is when the browser blocks the pop-up", async () => {
    window.open = (() => null) as never;
    await start(false);
    let ok = true;
    await act(async () => { ok = latest!.popOut(); });
    expect(ok).toBe(false);
    expect(latest!.elsewhere).toBeNull();
  });

  it("says the session is in another window when that window holds it, and notices it closing", async () => {
    localStorage.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id: OTHER, at: Date.now() }));
    await start(false);
    expect(latest!.elsewhere).toBe("open");
    await fromOther({ type: "closed", id: OTHER });
    expect(latest!.elsewhere).toBe("closed");
  });

  it("does not step aside for a record too old to be live, nor for its own", async () => {
    localStorage.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id: OTHER, at: Date.now() - HOLDER_FRESH_MS - 1_000 }));
    await start(false);
    expect(latest!.elsewhere).toBeNull();
    await mounted!.unmount();
    mounted = null;
    peer.close();
    localStorage.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id: THIS_WINDOW_ID, at: Date.now() }));
    await start(false);
    expect(latest!.elsewhere).toBeNull();
  });

  it("hears a separate window opened later", async () => {
    await start(false);
    await fromOther({ type: "opened", id: OTHER });
    expect(latest!.elsewhere).toBe("open");
  });

  it("brings the session back: asks the window to give it up, and drops the record of one that died", async () => {
    // The holder crashed: no `pagehide`, so its record is still there and looks live.
    localStorage.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id: OTHER, at: Date.now() }));
    await start(false);
    expect(latest!.elsewhere).toBe("open");
    await act(async () => { latest!.bringBack(); });
    await settle();
    expect(latest!.elsewhere).toBeNull();
    expect(heard).toContainEqual({ type: "take-back", id: THIS_WINDOW_ID });
    expect(heard).toContainEqual({ type: "closed", id: OTHER });
    expect(record()).toBeNull();
  });
});

describe("the separate window", () => {
  it("holds the session from the moment it loads, and gives it back when asked", async () => {
    let closedItself = false;
    window.close = (() => { closedItself = true; }) as never;
    await start(true);
    await settle();
    expect(record()?.id).toBe(THIS_WINDOW_ID);
    expect(heard).toContainEqual({ type: "opened", id: THIS_WINDOW_ID });
    expect(latest!.elsewhere).toBeNull();
    await fromOther({ type: "take-back", id: OTHER });
    expect(latest!.elsewhere).toBe("returned");
    expect(record()).toBeNull();
    expect(heard).toContainEqual({ type: "closed", id: THIS_WINDOW_ID });
    expect(closedItself).toBe(true);
  });

  it("steps aside for a newer separate window without telling the others the session is free", async () => {
    await start(true);
    await settle();
    // The newer window writes its own record and says it opened.
    localStorage.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id: OTHER, at: Date.now() }));
    heard = [];
    await fromOther({ type: "opened", id: OTHER });
    expect(latest!.elsewhere).toBe("open");
    expect(record()?.id).toBe(OTHER);
    expect(heard.filter((m) => m.type === "closed")).toEqual([]);
  });

  it("clears its record and says so when it is closed (pagehide)", async () => {
    await start(true);
    await settle();
    expect(record()?.id).toBe(THIS_WINDOW_ID);
    heard = [];
    await act(async () => { window.dispatchEvent(new Event("pagehide")); await tick(20); });
    expect(record()).toBeNull();
    expect(heard).toContainEqual({ type: "closed", id: THIS_WINDOW_ID });
  });
});

describe("the Remote Desktop box while another window holds the session", () => {
  it("shows where the session is instead of connecting, and connects again once brought back", async () => {
    // Anything the box would connect with goes through fetch: it must not be asked while the session is elsewhere.
    const realFetch = globalThis.fetch;
    let asked = 0;
    globalThis.fetch = (() => { asked++; return new Promise(() => {}); }) as never;
    try {
      localStorage.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id: OTHER, at: Date.now() }));
      peer = new BroadcastChannel(HANDOFF_CHANNEL);
      peer.onmessage = (ev) => heard.push(ev.data);
      mounted = await mount(createElement(ConsoleHostContainer, { renderOrdinary: () => createElement("div", { "data-testid": "legacy-viewer" }) }));
      const box = mounted.container;
      expect(box.querySelector('[data-testid="console-host-elsewhere"]')?.textContent).toBe("Remote Desktop is open in another window.");
      expect(box.querySelector('[data-testid="console-host-container"]')?.getAttribute("data-path")).toBe("elsewhere");
      expect(box.querySelector('[data-testid="legacy-viewer"]')).toBeNull();
      expect(box.querySelector("iframe")).toBeNull();
      expect(asked).toBe(0);
      // Not opened from here: nothing to bring forward, only "Bring it back here".
      expect(box.querySelector('[data-testid="console-host-show-window"]')).toBeNull();
      const back = box.querySelector('[data-testid="console-host-bring-back"]') as HTMLElement;
      expect(back.textContent).toContain("Bring it back here");
      await act(async () => { back.click(); await tick(20); });
      expect(heard).toContainEqual({ type: "take-back", id: THIS_WINDOW_ID });
      expect(box.querySelector('[data-testid="console-host-elsewhere"]')).toBeNull();
      expect(asked).toBeGreaterThan(0);
    } finally {
      globalThis.fetch = realFetch;
    }
  });
});
