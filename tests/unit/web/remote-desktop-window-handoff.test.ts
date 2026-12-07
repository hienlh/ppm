import { describe, expect, it } from "bun:test";
import {
  HOLDER_FRESH_MS, isRemoteDesktopWindowAddress, liveHolder, parseHandoffMessage, parseHolder,
  remoteDesktopWindowFeatures, remoteDesktopWindowUrl,
} from "../../../src/web/lib/remote-desktop-window-handoff";

describe("the separate Remote Desktop window's address", () => {
  it("round-trips: the URL it opens is the one the entry recognises", () => {
    const url = new URL(remoteDesktopWindowUrl("https://ppm.example.com"));
    expect(url.origin).toBe("https://ppm.example.com");
    expect(isRemoteDesktopWindowAddress(url.search)).toBe(true);
  });

  it("is not mistaken for any other address", () => {
    expect(isRemoteDesktopWindowAddress("")).toBe(false);
    expect(isRemoteDesktopWindowAddress("?remoteDesktopWindow=0")).toBe(false);
    expect(isRemoteDesktopWindowAddress("?openSettings=remote-desktop")).toBe(false);
  });
});

describe("the separate window's size", () => {
  const size = (f: string) => Object.fromEntries(f.split(",").slice(1).map((kv) => kv.split("=")).map(([k, v]) => [k, Number(v)]));

  it("asks for a popup window, centred, desktop sized on a large screen", () => {
    const f = remoteDesktopWindowFeatures({ availWidth: 2560, availHeight: 1400, availLeft: 0, availTop: 0 });
    expect(f.startsWith("popup,")).toBe(true);
    expect(size(f)).toEqual({ width: 1280, height: 820, left: 640, top: 290 });
  });

  it("never asks for more than the screen has, and stays on the screen the page is on", () => {
    const f = size(remoteDesktopWindowFeatures({ availWidth: 1024, availHeight: 700, availLeft: 1920, availTop: 0 }));
    expect(f.width).toBe(984);
    expect(f.height).toBe(660);
    expect(f.left).toBe(1920 + 20);
  });
});

describe("who holds the session", () => {
  const now = 1_000_000;
  const rec = (id: string, at: number) => JSON.stringify({ id, at });

  it("a fresh record of another window counts", () => {
    expect(liveHolder(rec("other", now - 1_000), "me", now)).toEqual({ id: "other", at: now - 1_000 });
  });

  it("this window's own record never makes it step aside", () => {
    expect(liveHolder(rec("me", now), "me", now)).toBeNull();
  });

  it("a record older than the freshness window is a window that vanished", () => {
    expect(liveHolder(rec("other", now - HOLDER_FRESH_MS - 1), "me", now)).toBeNull();
  });

  it("garbage, a missing record or one from the far future does not count", () => {
    expect(liveHolder(null, "me", now)).toBeNull();
    expect(liveHolder("{not json", "me", now)).toBeNull();
    expect(liveHolder(JSON.stringify({ id: 3, at: now }), "me", now)).toBeNull();
    expect(liveHolder(rec("other", now + 60_000), "me", now)).toBeNull();
    expect(parseHolder(JSON.stringify({ id: "a" }))).toBeNull();
  });
});

describe("handoff messages", () => {
  it("accepts only the three kinds, each with an id", () => {
    expect(parseHandoffMessage({ type: "opened", id: "a" })).toEqual({ type: "opened", id: "a" });
    expect(parseHandoffMessage({ type: "closed", id: "a" })).toEqual({ type: "closed", id: "a" });
    expect(parseHandoffMessage({ type: "take-back", id: "a" })).toEqual({ type: "take-back", id: "a" });
    expect(parseHandoffMessage({ type: "opened" })).toBeNull();
    expect(parseHandoffMessage({ type: "steal", id: "a" })).toBeNull();
    expect(parseHandoffMessage("opened")).toBeNull();
    expect(parseHandoffMessage(null)).toBeNull();
  });
});
