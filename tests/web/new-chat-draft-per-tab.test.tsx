/**
 * Each new chat tab keeps its own draft (`__new__:<tabId>`, `src/shared/new-chat-draft.ts`).
 * Two new chat tabs of one project used to share the single `__new__` row, so text typed in
 * one appeared in the other (ppm/42).
 */
import { afterAll, afterEach, beforeEach, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { useDraft } = await import("../../src/web/hooks/use-draft");
const { api } = await import("../../src/web/lib/api-client");
const { startPrepare, __clearPrepareForTest, __setPrepareTransportForTest } = await import("../../src/web/lib/new-chat-prepare-client");
const { usePanelStore } = await import("../../src/web/stores/panel-store");

let view: Mounted | null = null;
let current: ReturnType<typeof useDraft>;
function Harness({ tab }: { tab: string }) {
  current = useDraft("project", null, tab);
  return <div>{current.draft?.content}</div>;
}

let get: ReturnType<typeof spyOn>;
let put: ReturnType<typeof spyOn>;
let del: ReturnType<typeof spyOn>;
beforeEach(() => {
  get = spyOn(api, "get").mockResolvedValue(null);
  put = spyOn(api, "put").mockResolvedValue({});
  del = spyOn(api, "del").mockResolvedValue(undefined);
});
afterEach(async () => {
  await view?.unmount(); view = null;
  get.mockRestore(); put.mockRestore(); del.mockRestore();
  __setPrepareTransportForTest(null);
  __clearPrepareForTest();
  sessionStorage.clear();
});

const draftUrl = (id: string) => `/api/project/project/chat/drafts/${encodeURIComponent(id)}`;

it("saves a new tab's draft under that tab, and another new tab reads its own", async () => {
  view = await mount(<Harness tab="chat:default/tab-a" />);
  await act(async () => {
    current.saveDraft("typed in A");
    await new Promise((resolve) => setTimeout(resolve, 1100));
  });
  expect(put.mock.calls.map((c) => c[0])).toEqual([draftUrl("__new__:chat:default/tab-a")]);

  await view.unmount();
  view = await mount(<Harness tab="chat:default/tab-b" />);
  await act(async () => {});
  expect(get.mock.calls.at(-1)![0]).toBe(draftUrl("__new__:chat:default/tab-b"));
});

it("clearing a new tab's draft deletes that tab's row only", async () => {
  view = await mount(<Harness tab="chat:default/tab-a" />);
  await act(async () => { current.clearDraft(); });
  expect(del.mock.calls.map((c) => c[0])).toEqual([draftUrl("__new__:chat:default/tab-a")]);
});

it("prepare names the asking tab, so the server answers that tab's draft", async () => {
  const bodies: unknown[] = [];
  __setPrepareTransportForTest(async (_path, body) => { bodies.push(body); return new Promise(() => {}); });
  startPrepare("chat:default/tab-a", { name: "project", path: "project" }, { providerId: "claude" });
  expect(bodies).toEqual([{ providerId: "claude", tabId: "chat:default/tab-a" }]);
});

it("closing a new chat tab deletes its draft; closing another kind of tab sends nothing", () => {
  const chatTab = { id: "chat:default/tab-a", type: "chat" as const, title: "AI Chat", projectId: "project", closable: true, metadata: { projectName: "project" } };
  const editorTab = { id: "editor:a.ts", type: "editor" as const, title: "a.ts", projectId: "project", closable: true, metadata: { projectName: "project", filePath: "a.ts" } };
  sessionStorage.setItem(`ppm-chat-draft:${JSON.stringify(["project", chatTab.id, "__new__"])}`, JSON.stringify({ content: "x", attachments: [] }));
  usePanelStore.setState({
    currentProject: "project", focusedPanelId: "left", grid: [["left"]], lastFocusedChatProviders: {},
    panels: { left: { id: "left", activeTabId: chatTab.id, tabHistory: [chatTab.id], tabs: [editorTab, chatTab] } },
  } as never);

  usePanelStore.getState().closeTab(editorTab.id);
  expect(del).not.toHaveBeenCalled();

  usePanelStore.getState().closeTab(chatTab.id);
  expect(del.mock.calls.map((c) => c[0])).toEqual([draftUrl("__new__:chat:default/tab-a")]);
  expect(sessionStorage.length).toBe(0);
});
