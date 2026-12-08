/**
 * `list_tabs` / `close_tabs` on the device (ppm/64): the browser answers the server's
 * `tabs_request` with the tabs it shows, or closes the ones named through the path of a tab's ×,
 * and never one that would lose something (`src/web/lib/answer-tab-tabs.ts`).
 */
import { afterAll, afterEach, beforeEach, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { answerTabsRequest, closeBlocker } = await import("../../src/web/lib/answer-tab-tabs");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { loadPanelLayout } = await import("../../src/web/stores/panel-utils");
const { registerTabLiveContent } = await import("../../src/web/lib/assistant-ui/tab-live-content");
const { chatDraftStorageKey } = await import("../../src/web/lib/new-chat-draft-discard");
const { api } = await import("../../src/web/lib/api-client");
const { parseTabsRequest } = await import("../../src/shared/tab-tabs-protocol");
const { useMountedTabsStore } = await import("../../src/web/stores/mounted-tabs-store");
type Tab = import("../../src/web/stores/tab-store").Tab;

const tab = (id: string, type: string, extra: Partial<Tab> = {}): Tab =>
  ({ id, type, title: id, projectId: "demo", closable: true, ...extra }) as Tab;

const TABS: Tab[] = [
  tab("editor:clean", "editor", { metadata: { filePath: "src/a.ts", projectName: "demo" } }),
  tab("editor:dirty", "editor", { metadata: { filePath: "src/b.ts", projectName: "demo" } }),
  tab("chat:draft", "chat", { metadata: { sessionId: "s-draft", projectName: "demo" } }),
  tab("chat:local", "chat", { metadata: { sessionId: "s-local", projectName: "demo" } }),
  tab("chat:quiet", "chat", { metadata: { sessionId: "s-quiet", projectName: "demo" } }),
  tab("chat:me", "chat", { metadata: { sessionId: "me", projectName: "demo" } }),
  tab("terminal:busy", "terminal", { metadata: { projectName: "demo" } }),
  tab("terminal:idle", "terminal", { metadata: { projectName: "demo" } }),
  tab("settings", "settings", { closable: false, projectId: null }),
];

const spies: ReturnType<typeof spyOn>[] = [];
let unregister: () => void = () => {};
beforeEach(() => {
  for (const m of ["get", "put", "post", "del"] as const) spies.push(spyOn(api, m).mockResolvedValue({} as never));
  usePanelStore.setState({
    currentProject: "demo",
    panels: { p1: { id: "p1", tabs: TABS.map((t) => ({ ...t })), activeTabId: "editor:dirty", tabHistory: [] } },
    grid: [["p1"]],
    focusedPanelId: "p1",
  });
  unregister = registerTabLiveContent("editor:dirty", () => ({ kind: "editor", dirty: true, text: "x" }));
  sessionStorage.setItem(chatDraftStorageKey("demo", "chat:local", "s-local"), JSON.stringify({ content: "half typed", attachments: [] }));
  sessionStorage.setItem(chatDraftStorageKey("demo", "chat:quiet", "s-quiet"), JSON.stringify({ content: "  ", attachments: [] }));
  localStorage.setItem("ppm:terminal-session:terminal:busy", "term-1");
  localStorage.setItem("ppm:terminal-session:terminal:idle", "term-2");
});
afterEach(() => {
  for (const s of spies.splice(0)) s.mockRestore();
  unregister();
  sessionStorage.clear();
  localStorage.clear();
});

async function ask(raw: unknown, projectName = "demo") {
  const req = parseTabsRequest(raw);
  expect(req).not.toBeNull();
  const sent: string[] = [];
  await answerTabsRequest(req!, { sessionId: "me", projectName }, (m) => sent.push(m));
  expect(sent.length).toBe(1);
  return JSON.parse(sent[0]!);
}

it("lists the tabs the device shows, marking the active one and the chat that asked", async () => {
  const got = await ask({ type: "tabs_request", requestId: "r1", op: "list" });
  expect(got.type).toBe("tabs_result");
  expect(got.requestId).toBe("r1");
  expect(got.ok).toBe(true);
  expect(got.currentProject).toBe("demo");
  expect(got.device.layout === "desktop" || got.device.layout === "phone").toBe(true);
  expect(typeof got.device.label).toBe("string");
  const ids = got.tabs.map((t: { id: string }) => t.id);
  expect(ids).toEqual(TABS.map((t) => t.id));
  expect(got.tabs[1]).toEqual({
    id: "editor:dirty", type: "editor", title: "editor:dirty", project: "demo", active: true, focused: true, area: "grid", path: "src/b.ts",
  });
  expect(got.tabs[0].active).toBe(false);
  expect(got.tabs[5]).toMatchObject({ id: "chat:me", sessionId: "me", thisChat: true });
  expect(got.tabs[2].thisChat).toBeUndefined();
});

it("closes what it may through the × path, saves the layout, and says why it kept each other tab", async () => {
  const got = await ask({
    type: "tabs_request", requestId: "r2", op: "close",
    tabIds: TABS.map((t) => t.id).concat("editor:gone"), busyTerminals: ["term-1"], drafts: ["s-draft"],
  });
  expect(got.ok).toBe(true);
  const by = Object.fromEntries(got.results.map((r: { tabId: string }) => [r.tabId, r]));
  expect(by["editor:clean"]).toEqual({ tabId: "editor:clean", outcome: "closed" });
  expect(by["chat:quiet"]).toEqual({ tabId: "chat:quiet", outcome: "closed" });
  expect(by["terminal:idle"]).toEqual({ tabId: "terminal:idle", outcome: "closed" });
  expect(by["editor:dirty"]).toEqual({ tabId: "editor:dirty", outcome: "skipped", reason: "Its editor has changes that are not saved yet." });
  expect(by["chat:draft"]).toEqual({ tabId: "chat:draft", outcome: "skipped", reason: "It has a draft message that was not sent." });
  expect(by["chat:local"]).toEqual({ tabId: "chat:local", outcome: "skipped", reason: "It has a draft message that was not sent." });
  expect(by["chat:me"]).toEqual({ tabId: "chat:me", outcome: "skipped", reason: "It is the chat that asked; only the user closes it." });
  expect(by["terminal:busy"]).toEqual({ tabId: "terminal:busy", outcome: "skipped", reason: "A command is running in this terminal." });
  expect(by["settings"]).toEqual({ tabId: "settings", outcome: "skipped", reason: "This tab cannot be closed." });
  expect(by["editor:gone"]).toEqual({ tabId: "editor:gone", outcome: "not_found" });

  const kept = ["editor:dirty", "chat:draft", "chat:local", "chat:me", "terminal:busy", "settings"];
  expect(usePanelStore.getState().panels.p1!.tabs.map((t) => t.id)).toEqual(kept);
  // Saved like a close by hand: a reload finds the same tabs.
  expect(loadPanelLayout("demo")!.panels.p1!.tabs.map((t) => t.id)).toEqual(kept);
  // The closed terminal lets go of its shell, as the × does; the busy one keeps it.
  expect(localStorage.getItem("ppm:terminal-session:terminal:idle")).toBeNull();
  expect(localStorage.getItem("ppm:terminal-session:terminal:busy")).toBe("term-1");
});

it("a new chat tab's stored draft holds it open too", () => {
  const ctx = { chatSessionId: "me", busyTerminals: new Set<string>(), drafts: new Set(["__new__:chat:new"]) };
  expect(closeBlocker(tab("chat:new", "chat", { metadata: { projectName: "demo" } }), ctx)).toBe("It has a draft message that was not sent.");
  expect(closeBlocker(tab("chat:other", "chat", { metadata: { projectName: "demo" } }), ctx)).toBeNull();
  expect(closeBlocker(tab("assistant", "assistant"), ctx)).toBe("It is the PPM Assistant's tab; only the user closes it.");
});

it("a mounted terminal whose shell it cannot name stays open; one never mounted closes", () => {
  const ctx = { chatSessionId: "me", busyTerminals: new Set(["term-1"]), drafts: new Set<string>() };
  const unnamed = tab("terminal:unnamed", "terminal", { metadata: { projectName: "demo" } });
  expect(closeBlocker(unnamed, ctx)).toBeNull();
  useMountedTabsStore.getState().mount("terminal:unnamed");
  expect(closeBlocker(unnamed, ctx)).toBe("PPM could not tell whether a command runs in this terminal.");
  // Its shell named in the tab's metadata is judged by the server's answer.
  expect(closeBlocker(tab("terminal:unnamed", "terminal", { metadata: { sessionId: "term-1" } }), ctx)).toBe("A command is running in this terminal.");
});

it("a PPM Assistant chat's device refuses, and closes nothing", async () => {
  const got = await ask({ type: "tabs_request", requestId: "r3", op: "close", tabIds: ["editor:clean"], busyTerminals: [], drafts: [] }, "__assistant__");
  expect(got).toEqual({ type: "tabs_result", requestId: "r3", ok: false, error: "This chat is a PPM Assistant session; its device does not take tab tool requests." });
  expect(usePanelStore.getState().panels.p1!.tabs.length).toBe(TABS.length);
});

it("reads only well-formed requests", () => {
  for (const bad of [null, [], { type: "tab_open", requestId: "x", op: "list" }, { type: "tabs_request", op: "list" }, { type: "tabs_request", requestId: "x", op: "close" }, { type: "tabs_request", requestId: "x", op: "nuke" }]) {
    expect(parseTabsRequest(bad)).toBeNull();
  }
  expect(parseTabsRequest({ type: "tabs_request", requestId: "x", op: "close", tabIds: ["a"] })).toEqual({
    type: "tabs_request", requestId: "x", op: "close", tabIds: ["a"], busyTerminals: [], drafts: [],
  });
});
