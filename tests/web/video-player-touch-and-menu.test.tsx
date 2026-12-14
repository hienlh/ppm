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

async function openGearMenu() {
  const trigger = view!.container.querySelector<HTMLElement>('[aria-label="Playback settings"]')!;
  await act(async () => {
    trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
  await wait(20);
}
const menuText = () => document.body.textContent ?? "";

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
  it("offers Picture in picture where the browser has it, and Download through a one-time ticket, never the session token", async () => {
    (document as unknown as { pictureInPictureEnabled: boolean }).pictureInPictureEnabled = true;
    localStorage.setItem("ppm-auth-token", "SESSION-SECRET");
    const realFetch = globalThis.fetch;
    const posted: string[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      posted.push(init?.method + " " + String(input));
      return Response.json({ ok: true, data: { token: "ONE-TIME" } });
    }) as typeof fetch;
    const anchors: HTMLElement[] = [];
    const realAppend = document.body.appendChild.bind(document.body);
    document.body.appendChild = (<T extends Node>(n: T): T => {
      if ((n as unknown as HTMLElement).tagName === "A") { anchors.push(n as unknown as HTMLElement); (n as unknown as HTMLElement).click = () => {}; }
      return realAppend(n);
    }) as typeof document.body.appendChild;
    try {
      await mountPlayer();
      await openGearMenu();
      expect(menuText()).toContain("Picture in picture");
      expect(document.body.querySelector("a[download]")).toBeNull();
      const item = [...document.body.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((e) => e.textContent?.includes("Download"));
      expect(item).toBeDefined();
      await click(item!);
      await wait(30);
      expect(posted.some((p) => p.startsWith("POST ") && p.includes("/files/download/token"))).toBe(true);
      expect(anchors).toHaveLength(1);
      const href = anchors[0]!.getAttribute("href")!;
      expect(href).toContain("/files/raw?path=clip.mp4");
      expect(href).toContain("download=true");
      expect(href).toContain("dl_token=ONE-TIME");
      expect(href).not.toMatch(/[?&]token=/);
      expect(href).not.toContain("SESSION-SECRET");
    } finally {
      document.body.appendChild = realAppend as typeof document.body.appendChild;
      globalThis.fetch = realFetch;
      localStorage.removeItem("ppm-auth-token");
    }
  });

  it("shows the keyboard cheat-sheet with a mouse and leaves it out on a touch screen", async () => {
    await mountPlayer();
    await openGearMenu();
    expect(menuText()).toContain("Keyboard");
    await act(async () => { document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    await touchTap(150);
    await wait(350);
    await openGearMenu();
    expect(menuText()).not.toContain("Keyboard");
  });

  it("leaves Picture in picture out where the browser has none", async () => {
    (document as unknown as { pictureInPictureEnabled: boolean }).pictureInPictureEnabled = false;
    await mountPlayer();
    await openGearMenu();
    expect(menuText()).not.toContain("Picture in picture");
    expect(menuText()).toContain("Download");
  });

  it("a speed picked in the menu reaches the element", async () => {
    await mountPlayer();
    await openGearMenu();
    const item = [...document.body.querySelectorAll<HTMLElement>('[role="menuitemradio"]')].find((e) => e.textContent?.trim() === "2x");
    expect(item).toBeDefined();
    await click(item!);
    await wait(20);
    expect(video().playbackRate).toBe(2);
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
