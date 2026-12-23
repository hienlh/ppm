/**
 * Thinking as one of the chat's lines, the rows the frame of lines is built from, and the Tasks bar
 * (ppm/289). The join itself is CSS and is measured in a browser.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import type { ChatEvent, ChatMessage } from "../../src/types/chat";

installDom();
afterAll(uninstallDom);
const { InterleavedEvents } = await import("../../src/web/components/chat/message-events");
const { MessageRows } = await import("../../src/web/components/chat/message-rows");
const { TasksBar } = await import("../../src/web/components/chat/task-tracker");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");
const { forgetToolChoices } = await import("../../src/web/lib/tool-choices");
const { firstVisibleRow, readingAnchorAt, restoreRow, turnStartAt } = await import("../../src/web/components/chat/scroll-row-anchor");

const realViewMode = useChatViewMode.getState().mode;
let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  forgetToolChoices();
  useChatViewMode.setState({ mode: realViewMode });
});

const think = (content: string) => ({ type: "thinking", content }) as ChatEvent;
const use = (id: string) => ({ type: "tool_use", tool: "Grep", toolUseId: id, input: { pattern: "x" } }) as ChatEvent;
const res = (id: string) => ({ type: "tool_result", toolUseId: id, output: "ok" }) as ChatEvent;
const msg = (id: string, role: ChatMessage["role"], events?: ChatEvent[]): ChatMessage =>
  ({ id, role, content: "", events, timestamp: "2026-12-23T00:00:00Z" });

const thinking = () => document.querySelector("[data-thinking-block]")!;
const press = () => click(thinking().querySelector(".tl-row")!);
const LONG = `Look at how the list is filtered first.\n\n${"and then measure it. ".repeat(10)}\n**Next: cache by term**`;

describe("thinking as a line", () => {
  it("shows the latest line while it runs and stays closed", async () => {
    view = await mount(<InterleavedEvents events={[think(LONG)]} isStreaming />);
    expect(thinking().classList.contains("tool-line")).toBe(true);
    expect(thinking().getAttribute("data-tool-status")).toBe("running");
    expect(thinking().querySelector(".tl-what")!.textContent).toBe("Thinking Next: cache by term");
    expect(thinking().querySelector(".tl-body")).toBeNull();
  });

  it("says only its name and size once done", async () => {
    view = await mount(<InterleavedEvents events={[think(LONG)]} isStreaming={false} />);
    expect(thinking().querySelector(".tl-what")!.textContent).toBe("Thinking");
    expect(thinking().querySelector(".tl-meta")!.textContent).toBe(`${Math.round(LONG.length / 4)} tokens`);
    expect(thinking().querySelector(".tl-body")).toBeNull();
  });

  it("keeps what the reader opened when the turn ends and the message is drawn again", async () => {
    view = await mount(<InterleavedEvents events={[think("Look")]} isStreaming />);
    await press();
    await view.rerender(<InterleavedEvents events={[think(LONG.replace(/^/, "Look"))]} isStreaming />);
    await view.rerender(<InterleavedEvents events={[think(LONG.replace(/^/, "Look"))]} isStreaming={false} />);
    expect(thinking().querySelector(".tl-body")).not.toBeNull();
    await view.unmount();
    view = await mount(<InterleavedEvents events={[think(LONG.replace(/^/, "Look"))]} isStreaming={false} />);
    expect(thinking().querySelector(".tl-body")).not.toBeNull();
  });

  it("opens in Verbose, and a change of view mode overrides what was clicked", async () => {
    useChatViewMode.setState({ mode: "verbose" });
    view = await mount(<InterleavedEvents events={[think(LONG)]} isStreaming={false} />);
    expect(thinking().querySelector(".tl-body")).not.toBeNull();
    await press();
    expect(thinking().querySelector(".tl-body")).toBeNull();
    await act(async () => { useChatViewMode.setState({ mode: "normal" }); });
    await act(async () => { useChatViewMode.setState({ mode: "thinking" }); });
    expect(thinking().querySelector(".tl-body")).not.toBeNull();
  });
});

const rows = (list: ChatMessage[]) => (
  <MessageRows rows={list} userOrdinals={list.map(() => 0)} userOrdinalOffset={0} historyPredecessorId={null} isStreaming={false} />
);

describe("the rows a frame of lines is built from", () => {
  it("draws no row for a part that only brought a result back", async () => {
    view = await mount(rows([msg("1", "assistant", [use("a")]), msg("2", "assistant", [res("a")]), msg("3", "assistant", [use("b"), res("b")])]));
    expect([...document.querySelectorAll("[data-msg-id]")].map((r) => r.getAttribute("data-msg-id"))).toEqual(["1", "3"]);
  });

  it("puts each line straight into the message, with no empty text between two", async () => {
    view = await mount(rows([msg("1", "assistant", [use("a"), res("a"), { type: "text", content: "\n\n" } as ChatEvent, use("b"), res("b")])]));
    const body = document.querySelector("[data-msg-id] > .msg-events")!;
    const lines = [...body.querySelectorAll(":scope > .tool-line")];
    expect(lines.length).toBe(2);
    expect(lines[0]!.nextElementSibling).toBe(lines[1]!);
  });
});

const task = (id: string, status: "completed" | "in_progress" | "pending" | "stopped", subject: string) => ({ id, status, subject }) as never;
const TASKS = [task("1", "completed", "Measure"), task("2", "in_progress", "Write the test"), task("3", "stopped", "Old idea"), task("4", "pending", "Note it")];

describe("the Tasks bar", () => {
  it("names the task in progress while closed, and lists them with icons when open", async () => {
    view = await mount(<TasksBar tasks={TASKS} />);
    const bar = document.querySelector("[data-tasks-bar] button")!;
    expect(bar.textContent).toBe("Tasks1/4Write the test");
    expect(document.querySelector("[data-tasks-bar] li")).toBeNull();
    await click(bar);
    const items = [...document.querySelectorAll("[data-tasks-bar] li")];
    expect(items.map((li) => li.getAttribute("data-status"))).toEqual(["completed", "in_progress", "stopped", "pending"]);
    expect(items.every((li) => !!li.querySelector("svg"))).toBe(true);
    expect(items[2]!.textContent).toBe("Old idea (stopped)");
  });

  it("draws a TodoWrite call's list with the same rows", async () => {
    view = await mount(<ToolCard tool={{ type: "tool_use", tool: "TodoWrite", toolUseId: "t", input: { todos: [{ content: "Measure", status: "completed" }] } } as ChatEvent} completed />);
    await click(document.querySelector(".tl-row")!);
    expect(document.querySelector('li[data-status="completed"] svg')).not.toBeNull();
    expect(document.body.textContent).not.toContain("✓");
  });
});

// A row's top padding goes away when older history joins it to the lines above; what it shows must not move.
describe("the reader's place when a row is joined to the frame above", () => {
  const box = (el: Element, top: () => number) => { el.getBoundingClientRect = () => ({ top: top(), bottom: top() + 100 }) as DOMRect; };

  for (const [name, read] of [
    ["the first visible row", (c: HTMLElement) => firstVisibleRow(c)!],
    ["the turn at the top", (c: HTMLElement) => turnStartAt(c)!],
    ["the reading anchor", (c: HTMLElement) => readingAnchorAt(c)!.rows[0]!],
  ] as const) {
    it(`keeps the content of ${name} where it was`, () => {
      const container = document.createElement("div");
      const row = document.createElement("div");
      row.setAttribute("data-msg-id", "m1");
      row.setAttribute("data-turn-start", "m1");
      row.style.paddingTop = "16px";
      container.append(row);
      box(container, () => 0);
      box(row, () => 40 - container.scrollTop);
      document.body.append(container);
      const anchor = read(container);
      row.style.paddingTop = "0px";
      restoreRow(container, anchor);
      // The content was 56px down; without its padding the row has to sit there itself.
      expect(row.getBoundingClientRect().top).toBe(56);
      container.remove();
    });
  }
});
