/**
 * The card draws a player for audio and a video element for video, and keeps Download on both. The
 * audio bytes are fetched once, typed from their first bytes, and a file that is not audio gets
 * "Cannot play" instead of a broken player.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { CardFiles } = await import("../../src/web/components/assistant/cards/card-files");
type CardFile = import("../../src/shared/card-files").CardFile;

const other = (id: string, name: string, size = 900): CardFile => ({ id: id.repeat(32).slice(0, 32), name, size, kind: "other", mime: "application/octet-stream", sha256: "0".repeat(64) });
const video = (id: string, name: string, size = 900): CardFile => ({ ...other(id, name, size), kind: "video", mime: "video/mp4" });
const wavBytes = () => Uint8Array.from("RIFF\0\0\0\0WAVEfmt \0\0\0\0", (c) => c.charCodeAt(0));

let view: Mounted | null = null;
let asked: string[];
const realFetch = globalThis.fetch;
const realCreate = URL.createObjectURL;
const realRevoke = URL.revokeObjectURL;
const flush = () => act(async () => { await new Promise((r) => setTimeout(r, 0)); });

beforeEach(() => {
  asked = [];
  localStorage.setItem("ppm-auth-token", "tok");
  URL.createObjectURL = () => "blob:test";
  URL.revokeObjectURL = () => {};
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    asked.push(url);
    return new Response(url.includes("/api/card-files/b") ? new TextEncoder().encode("<html>not audio</html>") : wavBytes());
  }) as typeof fetch;
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  globalThis.fetch = realFetch;
  URL.createObjectURL = realCreate;
  URL.revokeObjectURL = realRevoke;
});

describe("audio on a card", () => {
  it("shows a player with Play and a seek bar, keeps Download, offers no Open", async () => {
    view = await mount(createElement(CardFiles, { files: [other("a", "trial-1.wav")] }));
    await flush();
    const row = view.container.querySelector("[data-card-file=audio]")!;
    expect(row).toBeTruthy();
    expect(row.querySelector("[data-card-audio-toggle]")?.getAttribute("aria-label")).toBe("Play trial-1.wav");
    expect(row.querySelector("[data-card-audio-seek]")).toBeTruthy();
    expect(row.querySelector("[data-card-file-download]")).toBeTruthy();
    expect(row.querySelector("[data-card-file-open]")).toBeNull();
  });

  it("fetches a small file once when the card shows, through the token route", async () => {
    view = await mount(createElement(CardFiles, { files: [other("a", "trial-1.wav")] }));
    await flush();
    expect(asked).toHaveLength(1);
    expect(asked[0]).toBe(`/api/card-files/${"a".repeat(32)}?token=tok`);
    expect(view.container.querySelector("audio")?.getAttribute("src")).toBe("blob:test");
  });

  it("waits for the first tap on a large file", async () => {
    view = await mount(createElement(CardFiles, { files: [other("a", "long.mp3", 20 * 1024 * 1024)] }));
    await flush();
    expect(asked).toHaveLength(0);
    expect(view.container.querySelector("[data-card-audio-time]")?.textContent).toBe("Tap to play");
    await click(view.container.querySelector("[data-card-audio-toggle]"));
    await flush();
    expect(asked).toHaveLength(1);
  });

  it("says Cannot play for a file whose bytes are not audio", async () => {
    view = await mount(createElement(CardFiles, { files: [other("b", "fake.wav")] }));
    await flush();
    expect(view.container.querySelector("[data-card-audio-time]")?.textContent).toBe("Cannot play");
    expect(view.container.querySelector("audio")).toBeNull();
    expect(view.container.querySelector("[data-card-file-download]")).toBeTruthy();
  });

  it("gives every clip on a card its own player, in card order", async () => {
    view = await mount(createElement(CardFiles, { files: [other("a", "one.wav"), other("c", "two.mp3"), other("d", "notes.txt")] }));
    await flush();
    const ids = [...view.container.querySelectorAll("[data-card-audio]")].map((n) => n.getAttribute("data-card-audio"));
    expect(ids).toEqual(["a".repeat(32), "c".repeat(32)]);
  });

  it("too large for a player: Download only, with the reason", async () => {
    view = await mount(createElement(CardFiles, { files: [other("a", "huge.wav", 101 * 1024 * 1024)] }));
    await flush();
    expect(view.container.querySelector("[data-card-audio]")).toBeNull();
    expect(view.container.textContent).toContain("too large to read here");
    expect(view.container.querySelector("[data-card-file-download]")).toBeTruthy();
  });
});

describe("video on a card", () => {
  it("plays on the card with controls, streaming from the token route, and keeps Open and Download", async () => {
    view = await mount(createElement(CardFiles, { files: [video("e", "demo.mp4", 30 * 1024 * 1024)] }));
    const el = view.container.querySelector("video")!;
    expect(el).toBeTruthy();
    expect(el.hasAttribute("controls")).toBe(true);
    expect(el.getAttribute("preload")).toBe("metadata");
    expect(el.getAttribute("src")).toBe(`/api/card-files/${"e".repeat(32)}?token=tok#t=0.001`);
    expect(view.container.querySelector("[data-card-file-open]")).toBeTruthy();
    expect(view.container.querySelector("[data-card-file-download]")).toBeTruthy();
  });

  it("a video over the inline cap keeps Open and Download but draws no player", async () => {
    view = await mount(createElement(CardFiles, { files: [video("e", "big.mov", 300 * 1024 * 1024)] }));
    expect(view.container.querySelector("video")).toBeNull();
    expect(view.container.querySelector("[data-card-file-open]")).toBeTruthy();
  });
});
