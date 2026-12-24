/**
 * The history window draws a page read once (ppm/289): a turn it read as running is Running only
 * while the live chat is still on it, and never Stopped or spinning after it ended.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import type { ChatEvent, ChatMessage } from "../../src/types/chat";
import type { WindowView } from "../../src/web/lib/history-window-model";

installDom();
afterAll(uninstallDom);
const { ChatHistoryWindow } = await import("../../src/web/components/chat/chat-history-window");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const msg = (id: string, role: ChatMessage["role"], turnId: string, events?: ChatEvent[]): ChatMessage =>
  ({ id, role, turnId, content: role === "user" ? "go " + id : "", events, timestamp: "2026-12-23T00:00:00Z" });
const call = (id: string) => ({ type: "tool_use", tool: "Grep", toolUseId: id, input: { pattern: "x" } }) as ChatEvent;

const page: WindowView = {
  mode: "window", hasOlder: false, hasNewer: false, loadingOlder: false, loadingNewer: false,
  targetTurnId: "t1", landing: 1, latestTurnId: "t2", loadError: null,
  turns: [{ turnId: "t1", n: 1, status: "complete" }, { turnId: "t2", n: 2, status: "running" }],
  messages: [
    msg("u1", "user", "t1"), msg("a1", "assistant", "t1", [call("old")]),
    msg("u2", "user", "t2"), msg("a2", "assistant", "t2", [call("new")]),
  ],
};
const window_ = (isStreaming: boolean) => (
  <ChatHistoryWindow view={page} isStreaming={isStreaming} controls={{ loadOlder: () => {}, loadNewer: () => {}, retry: () => {} }}
    canMerge={false} onMerge={() => false} onBackToLatest={() => {}} liveActivity={isStreaming} />
);
const state = (id: string) => document.querySelector('[data-tool-ref="' + id + '"]')!.getAttribute("data-tool-status");

describe("a call with no result in the history window", () => {
  it("is Running while its turn runs, then No result, also once a later turn runs", async () => {
    view = await mount(window_(true));
    expect([state("old"), state("new")]).toEqual(["stopped", "running"]);
    await view.rerender(window_(false));
    expect([state("old"), state("new")]).toEqual(["stopped", "no-result"]);
    await view.rerender(window_(true));
    expect(state("new")).toBe("no-result");
  });

  it("is No result when the window opens after that turn ended", async () => {
    view = await mount(window_(false));
    expect(state("new")).toBe("no-result");
  });
});
