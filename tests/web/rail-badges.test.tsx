/**
 * p164, the rail's calmer signals: a BETA/NEW tag is shown until the feature is first opened (a
 * synced `seenFeatureBadges` pref), Chat History shows a dot instead of a second count of unread
 * chats, Git's count is grey, and red is kept for what waits on the user.
 */
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, click, uninstallDom } from "./helpers/react-dom";

installDom();
const memStore: Record<string, string> = {};
installGlobal("localStorage", {
  getItem: (k: string) => memStore[k] ?? null,
  setItem: (k: string, v: string) => { memStore[k] = v; },
  removeItem: (k: string) => { delete memStore[k]; },
  clear: () => { for (const k of Object.keys(memStore)) delete memStore[k]; },
});
const puts: Record<string, unknown>[] = [];
installGlobal("fetch", (input: RequestInfo | URL, init?: RequestInit) => {
  if (String(input).includes("/api/settings/ui-prefs") && init?.method === "PUT") puts.push(JSON.parse(String(init.body)));
  return Promise.resolve(new Response(JSON.stringify({ ok: true, data: {} }), { headers: { "Content-Type": "application/json" } }));
});
afterAll(uninstallDom);

const { createElement } = await import("react");
const { sanitizeSeenFeatureBadges } = await import("../../src/web/lib/feature-badges");
const { FeatureBadge } = await import("../../src/web/components/ui/feature-badge");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { railTabSignal, NavItem } = await import("../../src/web/components/layout/nav-section-rail");
const { Bell } = await import("../../src/web/lib/icons");

beforeEach(() => {
  useSettingsStore.setState({ seenFeatureBadges: [] });
  puts.length = 0;
});

describe("seenFeatureBadges read back", () => {
  it("keeps known ids once each and drops the rest", () => {
    expect(sanitizeSeenFeatureBadges(["assistant", "nope", "assistant", 3, "android"])).toEqual(["assistant", "android"]);
  });
  it("is null when the stored value is not a list", () => {
    expect(sanitizeSeenFeatureBadges("assistant")).toBeNull();
    expect(sanitizeSeenFeatureBadges(undefined)).toBeNull();
  });
});

describe("a tag shown until the feature is opened", () => {
  it("hides a launcher's tag once seen, and keeps an inline one", async () => {
    const m = await mount(createElement("div", null,
      createElement(FeatureBadge, { id: "web-browser", variant: "corner", untilSeen: true }),
      createElement(FeatureBadge, { id: "web-browser" })));
    expect(m.container.querySelectorAll('[aria-label="beta"]').length).toBe(2);
    const { act } = await import("react");
    await act(async () => { useSettingsStore.getState().markFeatureSeen("web-browser"); });
    expect(m.container.querySelectorAll('[aria-label="beta"]').length).toBe(1);
    await m.unmount();
  });

  it("clicking a tagged rail item marks it seen, once, and syncs it", async () => {
    const markFeatureSeen = useSettingsStore.getState().markFeatureSeen;
    const m = await mount(createElement(NavItem, {
      icon: Bell, label: "Designs", active: false, featureBadge: "designs",
      onClick: () => markFeatureSeen("designs"),
    }));
    expect(m.container.querySelector('[aria-label="new"]')).not.toBeNull();
    await click(m.container.querySelector("button"));
    await click(m.container.querySelector("button"));
    expect(m.container.querySelector('[aria-label="new"]')).toBeNull();
    expect(useSettingsStore.getState().seenFeatureBadges).toEqual(["designs"]);
    await new Promise((r) => setTimeout(r, 450)); // the ui-prefs push is debounced 400 ms
    expect(puts.at(-1)).toEqual({ seenFeatureBadges: ["designs"] });
    await m.unmount();
  });

  it("an untagged feature is never recorded", () => {
    useSettingsStore.getState().markFeatureSeen(undefined);
    expect(useSettingsStore.getState().seenFeatureBadges).toEqual([]);
  });
});

describe("what each section shows", () => {
  const live = { git: 7, jira: 2, history: 8 };
  it("Chat History: a dot, never a number", () => {
    expect(railTabSignal({ id: "history" }, live)).toEqual({ dot: true });
    expect(railTabSignal({ id: "history" }, { ...live, history: 0 })).toEqual({ dot: false });
  });
  it("Git: a grey count", () => {
    expect(railTabSignal({ id: "git" }, live)).toEqual({ badge: 7, badgeTone: "muted" });
  });
  it("Tasks and Jira keep the accent count", () => {
    expect(railTabSignal({ id: "tasks", count: 3 }, live)).toEqual({ badge: 3 });
    expect(railTabSignal({ id: "jira" }, live)).toEqual({ badge: 2 });
    expect(railTabSignal({ id: "search" }, live)).toEqual({});
  });
  it("draws the grey count and the dot", async () => {
    const m = await mount(createElement("div", null,
      createElement(NavItem, { icon: Bell, label: "Git", active: false, onClick: () => {}, ...railTabSignal({ id: "git" }, live) }),
      createElement(NavItem, { icon: Bell, label: "Chat History", active: false, onClick: () => {}, ...railTabSignal({ id: "history" }, live) })));
    expect(m.container.querySelector('[data-rail-count="muted"]')?.textContent).toBe("7");
    expect(m.container.querySelectorAll("[data-rail-count]").length).toBe(1);
    expect(m.container.querySelector('[data-rail-dot="accent"]')).not.toBeNull();
    await m.unmount();
  });
});
