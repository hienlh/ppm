/**
 * ppm/178: "Show more" then "Show less" on a tool's output left no button to open it again. The terminal block
 * and the compact row both showed their toggle only while `lines > limit`, and the limit follows the window
 * (a phone's is smaller). So a block opened in a narrow window and then seen in a wide one — a window dragged
 * across 768px, a split-screen — still showed everything but lost the one control that folds it, and a block
 * whose output sits just over a limit has the button in one width and not in the other. The button must follow
 * what the block shows right now: present while it is open, present while something is hidden.
 */
import { act } from "react";
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");

const lines = (n: number) => Array.from({ length: n }, (_, i) => `line ${i + 1}`).join("\n");
const bash = { type: "tool_use", tool: "Bash", toolUseId: "b1", input: { command: "seq 20" } } as never;
const mcp = { type: "tool_use", tool: "mcp__slack__conversations_replies", toolUseId: "m1", input: {} } as never;
const answer = (id: string, output: string) => ({ type: "tool_result", toolUseId: id, output }) as never;

// Stores and the window are process-wide under `bun test tests/web`: every value this file changes goes back to what
// it found, or the files that run after it (verbose mode opens every block) fail with nothing pointing here.
const realWidth = window.innerWidth;
const realCompactRows = useSettingsStore.getState().compactToolRows;
const realShellStyle = useSettingsStore.getState().shellCommandStyle;
const realViewMode = useChatViewMode.getState().mode;
const setWidth = async (w: number) => {
  Object.defineProperty(window, "innerWidth", { value: w, configurable: true });
  await act(async () => { window.dispatchEvent(new Event("resize")); });
};

let view: Mounted | null = null;
beforeEach(() => {
  useSettingsStore.setState({ compactToolRows: true, shellCommandStyle: "terminal" });
  useChatViewMode.setState({ mode: "normal" });
  Object.defineProperty(window, "innerWidth", { value: 1280, configurable: true });
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  Object.defineProperty(window, "innerWidth", { value: realWidth, configurable: true });
  useSettingsStore.setState({ compactToolRows: realCompactRows, shellCommandStyle: realShellStyle });
  useChatViewMode.setState({ mode: realViewMode });
});

const toggle = () => document.querySelector("[data-tool-output] button[aria-expanded]") as HTMLButtonElement | null;
const label = () => toggle()?.textContent?.trim() ?? null;
const shownLines = () => document.querySelector("[data-tool-output] pre")!.textContent!.split("\n").length;

describe("the terminal block's toggle", () => {
  it("is still there after every Show more / Show less", async () => {
    view = await mount(<ToolCard tool={bash} result={answer("b1", lines(20))} completed />);
    for (let i = 0; i < 4; i++) {
      expect(label()).toBe("12 more lines");
      await click(toggle());
      expect(label()).toBe("Show less");
      expect(shownLines()).toBe(20);
      await click(toggle());
    }
    expect(shownLines()).toBe(8);
  });

  it("follows the limit at its edge: 8 lines fit on a desktop, 6 on a phone", async () => {
    view = await mount(<ToolCard tool={bash} result={answer("b1", lines(8))} completed />);
    expect(toggle()).toBeNull();
    await view.rerender(<ToolCard tool={bash} result={answer("b1", lines(9))} completed />);
    expect(label()).toBe("1 more line");
    await setWidth(390);
    await view.rerender(<ToolCard tool={bash} result={answer("b1", lines(6))} completed />);
    expect(toggle()).toBeNull();
    await view.rerender(<ToolCard tool={bash} result={answer("b1", lines(7))} completed />);
    expect(label()).toBe("1 more line");
  });

  it("keeps Show less when the window grows while the block is open", async () => {
    await setWidth(390);
    view = await mount(<ToolCard tool={bash} result={answer("b1", lines(7))} completed />);
    await click(toggle());
    expect(shownLines()).toBe(7);
    await setWidth(1280); // a desktop shows 8 lines folded: nothing is hidden any more, but the block is open
    expect(label()).toBe("Show less");
    await click(toggle());
    expect(shownLines()).toBe(7);
    expect(toggle()).toBeNull(); // folded and nothing hidden: nothing to offer
  });

  it("keeps the toggle when the same output arrives again as a new string", async () => {
    view = await mount(<ToolCard tool={bash} result={answer("b1", lines(20))} completed />);
    await click(toggle());
    await view.rerender(<ToolCard tool={bash} result={answer("b1", lines(20))} completed />);
    expect(label()).toBe("Show less");
    await click(toggle());
    await view.rerender(<ToolCard tool={bash} result={answer("b1", lines(20))} completed />);
    expect(label()).toBe("12 more lines");
  });
});

describe("the compact row's toggle", () => {
  it("keeps Show less when the window grows while the row is open", async () => {
    await setWidth(390);
    view = await mount(<ToolCard tool={mcp} result={answer("m1", lines(4))} completed />);
    expect(label()).toBe("1 more line");
    await click(toggle());
    await setWidth(1280); // four lines fit the desktop preview
    expect(label()).toBe("Show less");
    await click(toggle());
    expect(shownLines()).toBe(4);
    expect(toggle()).toBeNull();
  });

  it("is still there after every Show more / Show less", async () => {
    view = await mount(<ToolCard tool={mcp} result={answer("m1", lines(30))} completed />);
    for (let i = 0; i < 3; i++) {
      expect(label()).toBe("26 more lines");
      await click(toggle());
      expect(label()).toBe("Show less");
      await click(toggle());
    }
  });
});

describe("verbose mode opens every block, and a short output still has nothing to fold", () => {
  beforeEach(() => useChatViewMode.setState({ mode: "verbose" }));

  it("the terminal block shows 1-2 lines with no toggle", async () => {
    for (const n of [1, 2]) {
      view = await mount(<ToolCard tool={bash} result={answer("b1", lines(n))} completed />);
      expect(shownLines()).toBe(n);
      expect(toggle()).toBeNull();
      await view.unmount();
      view = null;
    }
  });

  it("the compact row shows 1-2 lines with no toggle", async () => {
    for (const n of [1, 2]) {
      view = await mount(<ToolCard tool={mcp} result={answer("m1", lines(n))} completed />);
      expect(shownLines()).toBe(n);
      expect(toggle()).toBeNull();
      await view.unmount();
      view = null;
    }
  });

  it("an output a phone would fold keeps its Show less when opened", async () => {
    view = await mount(<ToolCard tool={bash} result={answer("b1", lines(7))} completed />);
    expect(label()).toBe("Show less");
    await view.unmount();
    view = await mount(<ToolCard tool={mcp} result={answer("m1", lines(4))} completed />);
    expect(label()).toBe("Show less");
  });
});
