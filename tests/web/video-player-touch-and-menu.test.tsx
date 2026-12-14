/**
 * What the browser's own controls gave the old player and PPM's must still give: picture in
 * picture, download, and touch — a tap shows or hides the controls, a double tap on the left or
 * right of the picture seeks 10 s. Speed has to reach the element whatever the browser.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { act, createElement } from "react";
import { installDom, installGlobal, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
// Radix's focus scope (the open menu) observes the document.
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
afterAll(uninstallDom);

const { VideoPlayer } = await import("../../src/web/components/editor/video-player/video-player");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const player = () => view!.container.querySelector<HTMLElement>('[data-testid="video-player"]')!;
const video = () => view!.container.querySelector<HTMLVideoElement>("video")!;
const stage = () => video().parentElement as HTMLElement;
const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

async function mountPlayer() {
  view = await mount(createElement(VideoPlayer, { filePath: "clip.mp4", projectName: "proj", mode: "native" }));
  // A picture 300 px wide so a tap's side can be told.
  stage().getBoundingClientRect = () => ({ left: 0, top: 0, width: 300, height: 200, right: 300, bottom: 200, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
}

async function touchTap(x: number) {
  await act(async () => {
    const init = { pointerType: "touch", clientX: x, clientY: 50, bubbles: true, cancelable: true, isPrimary: true };
    stage().dispatchEvent(new PointerEvent("pointerdown", init));
    stage().dispatchEvent(new PointerEvent("pointerup", init));
  });
}

const menu = () => document.querySelector<HTMLElement>("[data-video-menu]");
const menuText = () => menu()?.textContent ?? "";
const gear = () => view!.container.querySelector<HTMLElement>('button[aria-label="Playback settings"]')!;
const items = (role: string) => [...(menu()?.querySelectorAll<HTMLElement>(`[role="${role}"]`) ?? [])];
const item = (role: string, text: string) => items(role).find((e) => e.textContent?.includes(text));
const back = () => menu()!.querySelector<HTMLElement>('button[aria-label="Back"]');

async function openGearMenu() {
  await click(gear());
  await wait(20);
}
async function closeMenu() {
  await act(async () => { document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
  await wait(20);
}
async function setInnerWidth(px: number) {
  Object.defineProperty(window, "innerWidth", { value: px, configurable: true, writable: true });
  await act(async () => { window.dispatchEvent(new Event("resize")); });
}

describe("VideoPlayer touch", () => {
  it("a single tap on the picture hides the controls and the next one shows them", async () => {
    await mountPlayer();
    // Playing, otherwise the controls stay up (a paused video has nothing to get out of the way of).
    await act(async () => { video().dispatchEvent(new Event("play", { bubbles: false })); });
    expect(player().dataset.controls).toBe("shown");
    await touchTap(150);
    await wait(350);
    expect(player().dataset.controls).toBe("hidden");
    await touchTap(150);
    await wait(350);
    expect(player().dataset.controls).toBe("shown");
  });

  it("a double tap on the right seeks 10 s forward, and on the left 10 s back, without toggling the controls", async () => {
    await mountPlayer();
    await act(async () => { video().dispatchEvent(new Event("play", { bubbles: false })); });
    video().currentTime = 30;
    await touchTap(280); await touchTap(280);
    await wait(350);
    expect(video().currentTime).toBe(40);
    await touchTap(20); await touchTap(20);
    await wait(350);
    expect(video().currentTime).toBe(30);
    expect(player().dataset.controls).toBe("shown");
  });
});

describe("VideoPlayer settings menu", () => {
  it("opens on a short main list that shows the current speed and orientation", async () => {
    (document as unknown as { pictureInPictureEnabled: boolean }).pictureInPictureEnabled = true;
    await mountPlayer();
    await openGearMenu();
    const rows = items("menuitem").map((e) => e.textContent?.trim());
    expect(rows).toEqual(["Playback speedNormal", "OrientationNormal", "Picture in picture", "Download", "Keyboard shortcuts"]);
    // The old flat menu put the speed grid and the shortcut list on the first screen.
    expect(items("menuitemradio")).toHaveLength(0);
    expect(menuText()).not.toContain("Seek 5s");
  });

  it("the speed page sets playbackRate, ticks the current speed and goes back to the main list", async () => {
    await mountPlayer();
    await openGearMenu();
    await click(item("menuitem", "Playback speed")!);
    const radios = items("menuitemradio");
    expect(radios.map((e) => e.textContent?.trim())).toEqual(["0.25x", "0.5x", "0.75x", "Normal", "1.25x", "1.5x", "2x", "3x"]);
    expect(radios.filter((e) => e.getAttribute("aria-checked") === "true").map((e) => e.textContent?.trim())).toEqual(["Normal"]);
    await click(item("menuitemradio", "2x")!);
    expect(video().playbackRate).toBe(2);
    expect(menu()!.querySelector("[data-video-menu-page]")!.getAttribute("data-video-menu-page")).toBe("main");
    expect(item("menuitem", "Playback speed")!.textContent).toContain("2x");
    await click(item("menuitem", "Playback speed")!);
    expect(items("menuitemradio").filter((e) => e.getAttribute("aria-checked") === "true").map((e) => e.textContent?.trim())).toEqual(["2x"]);
    await click(back()!);
    expect(item("menuitem", "Playback speed")).toBeDefined();
  });

  it("the orientation tiles rotate and flip the picture, and Reset puts it back", async () => {
    await mountPlayer();
    await openGearMenu();
    await click(item("menuitem", "Orientation")!);
    const reset = () => item("menuitem", "Reset") as HTMLButtonElement;
    expect(reset().disabled).toBe(true);
    await click(item("menuitem", "Rotate right")!);
    expect(video().style.transform).toBe("rotate(90deg)");
    await click(item("menuitemcheckbox", "Flip horizontal")!);
    expect(video().style.transform).toBe("rotate(90deg) scaleX(-1)");
    expect(item("menuitemcheckbox", "Flip horizontal")!.getAttribute("aria-checked")).toBe("true");
    expect(menu()!.querySelector('[data-testid="video-orientation-value"]')!.textContent).toBe("90° · Mirrored");
    await click(item("menuitem", "Rotate left")!);
    await click(item("menuitemcheckbox", "Flip vertical")!);
    expect(video().style.transform).toBe("scaleX(-1) scaleY(-1)");
    expect(reset().disabled).toBe(false);
    await click(reset());
    expect(video().style.transform).toBe("none");
    expect(reset().disabled).toBe(true);
    await click(back()!);
    expect(item("menuitem", "Orientation")!.textContent).toContain("Normal");
  });

  it("leaves Picture in picture out where the browser has none", async () => {
    (document as unknown as { pictureInPictureEnabled: boolean }).pictureInPictureEnabled = false;
    await mountPlayer();
    await openGearMenu();
    expect(menuText()).not.toContain("Picture in picture");
    expect(menuText()).toContain("Download");
  });

  it("Download goes through a one-time ticket, never the session token, closes the menu, and says so when it fails", async () => {
    (document as unknown as { pictureInPictureEnabled: boolean }).pictureInPictureEnabled = true;
    localStorage.setItem("ppm-auth-token", "SESSION-SECRET");
    const realFetch = globalThis.fetch;
    const posted: string[] = [];
    let fail = false;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      posted.push(init?.method + " " + String(input));
      if (fail) return Response.json({ ok: false, error: "Session expired" }, { status: 401 });
      return Response.json({ ok: true, data: { token: "ONE-TIME" } });
    }) as typeof fetch;
    const anchors: HTMLElement[] = [];
    const realAppend = document.body.appendChild.bind(document.body);
    document.body.appendChild = (<T extends Node>(n: T): T => {
      if ((n as unknown as HTMLElement).tagName === "A") { anchors.push(n as unknown as HTMLElement); (n as unknown as HTMLElement).click = () => {}; }
      return realAppend(n);
    }) as typeof document.body.appendChild;
    const toasts: string[] = [];
    const { toast } = await import("sonner");
    const realError = toast.error;
    toast.error = ((m: unknown) => { toasts.push(String(m)); return 0; }) as typeof toast.error;
    try {
      await mountPlayer();
      await openGearMenu();
      expect(document.body.querySelector("a[download]")).toBeNull();
      await click(item("menuitem", "Download")!);
      await wait(30);
      expect(menu()).toBeNull();
      expect(posted.some((p) => p.startsWith("POST ") && p.includes("/files/download/token"))).toBe(true);
      expect(anchors).toHaveLength(1);
      const href = anchors[0]!.getAttribute("href")!;
      expect(href).toContain("/files/raw?path=clip.mp4");
      expect(href).toContain("download=true");
      expect(href).toContain("dl_token=ONE-TIME");
      expect(href).not.toMatch(/[?&]token=/);
      expect(href).not.toContain("SESSION-SECRET");
      expect(toasts).toEqual([]);

      fail = true;
      await openGearMenu();
      await click(item("menuitem", "Download")!);
      await wait(30);
      expect(anchors).toHaveLength(1);
      expect(toasts).toHaveLength(1);
      expect(toasts[0]).toStartWith("Download failed");
    } finally {
      toast.error = realError;
      document.body.appendChild = realAppend as typeof document.body.appendChild;
      globalThis.fetch = realFetch;
      localStorage.removeItem("ppm-auth-token");
    }
  });

  it("has a Keyboard shortcuts page with a mouse, and none on a touch screen", async () => {
    await mountPlayer();
    await openGearMenu();
    await click(item("menuitem", "Keyboard shortcuts")!);
    expect(menuText()).toContain("Seek 5s");
    expect(menu()!.querySelectorAll("kbd").length).toBeGreaterThan(8);
    await closeMenu();
    await touchTap(150);
    await wait(350);
    await openGearMenu();
    expect(menuText()).not.toContain("Keyboard");
  });

  it("keys pressed in the menu do not reach the player's shortcuts", async () => {
    await mountPlayer();
    await openGearMenu();
    const row = item("menuitem", "Playback speed")!;
    video().currentTime = 30;
    await act(async () => { row.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true })); });
    await act(async () => { row.dispatchEvent(new KeyboardEvent("keydown", { key: ">", bubbles: true, cancelable: true })); });
    expect(video().currentTime).toBe(30);
    expect(video().playbackRate).toBe(1);
  });

  it("is a bottom sheet below md, not a popover", async () => {
    await setInnerWidth(390);
    try {
      await mountPlayer();
      await openGearMenu();
      expect(menu()).not.toBeNull();
      expect(menu()!.closest("[data-radix-popper-content-wrapper]")).toBeNull();
      expect(menu()!.closest(".rounded-t-2xl")).not.toBeNull();
      await click(item("menuitem", "Playback speed")!);
      await click(item("menuitemradio", "1.5x")!);
      expect(video().playbackRate).toBe(1.5);
    } finally {
      await setInnerWidth(1024);
    }
  });

  it("opens inside the player while it is fullscreen, where a menu on the page would be hidden behind it", async () => {
    await mountPlayer();
    const root = player();
    Object.defineProperty(document, "fullscreenElement", { get: () => root, configurable: true });
    try {
      await act(async () => { document.dispatchEvent(new Event("fullscreenchange")); });
      await openGearMenu();
      expect(menu()).not.toBeNull();
      expect(root.contains(menu())).toBe(true);
    } finally {
      delete (document as unknown as { fullscreenElement?: unknown }).fullscreenElement;
      await act(async () => { document.dispatchEvent(new Event("fullscreenchange")); });
    }
  });
});

describe("VideoPlayer settings menu — keyboard and focus", () => {
  const press = (target: EventTarget, key: string) =>
    act(async () => { target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })); });
  const page = () => menu()?.querySelector("[data-video-menu-page]")?.getAttribute("data-video-menu-page");

  it("the phone's sheet focuses its first row, closes on Escape, and keeps Space and arrows away from the player", async () => {
    await setInnerWidth(390);
    try {
      await mountPlayer();
      video().currentTime = 30;
      gear().focus();
      await openGearMenu();
      expect(menu()!.closest(".rounded-t-2xl")).not.toBeNull();
      expect(document.activeElement).toBe(item("menuitem", "Playback speed")!);
      // Whatever still has focus behind the sheet, the player's shortcuts stay quiet while it is open.
      for (const key of [" ", "ArrowRight", "ArrowLeft", "ArrowUp", ">"]) {
        await press(document.activeElement!, key);
        await press(gear(), key);
      }
      expect(video().currentTime).toBe(30);
      expect(video().playbackRate).toBe(1);
      expect(video().volume).toBe(1);
      expect(menu()).not.toBeNull();
      await press(document.activeElement!, "Escape");
      await wait(20);
      expect(menu()).toBeNull();
    } finally {
      await setInnerWidth(1024);
    }
  });

  it("Escape on a sub-page goes back to the main list, and only Escape there closes the menu", async () => {
    await mountPlayer();
    await openGearMenu();
    await click(item("menuitem", "Playback speed")!);
    expect(page()).toBe("speed");
    await press(document.activeElement ?? document.body, "Escape");
    await wait(20);
    expect(page()).toBe("main");
    await click(item("menuitem", "Orientation")!);
    await press(document.activeElement ?? document.body, "Escape");
    await wait(20);
    expect(page()).toBe("main");
    await press(document.activeElement ?? document.body, "Escape");
    await wait(20);
    expect(menu()).toBeNull();
  });

  it("Escape on a sub-page of the phone's sheet goes back too", async () => {
    await setInnerWidth(390);
    try {
      await mountPlayer();
      await openGearMenu();
      await click(item("menuitem", "Orientation")!);
      expect(page()).toBe("orientation");
      await press(document.activeElement ?? document.body, "Escape");
      await wait(20);
      expect(page()).toBe("main");
      await press(document.activeElement ?? document.body, "Escape");
      await wait(20);
      expect(menu()).toBeNull();
    } finally {
      await setInnerWidth(1024);
    }
  });

  it("the Back button of a sub-page is a menu item", async () => {
    await mountPlayer();
    await openGearMenu();
    await click(item("menuitem", "Playback speed")!);
    expect(back()!.getAttribute("role")).toBe("menuitem");
  });
});

describe("VideoPlayer keyboard", () => {
  it("> and < change the speed of a native-mode video", async () => {
    await mountPlayer();
    await act(async () => { player().dispatchEvent(new KeyboardEvent("keydown", { key: ">", bubbles: true, cancelable: true })); });
    expect(video().playbackRate).toBe(1.25);
    await act(async () => { player().dispatchEvent(new KeyboardEvent("keydown", { key: "<", bubbles: true, cancelable: true })); });
    expect(video().playbackRate).toBe(1);
  });
});
