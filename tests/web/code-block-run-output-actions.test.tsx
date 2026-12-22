/**
 * ppm/244: a Run's output gets Copy and "Add to current chat". The chat that receives it must be the
 * one holding the block, not the one last selected; what was typed there stays, and nothing is sent.
 * The output is also not a `<pre>`: `.markdown-content pre` boxed it twice and stopped it scrolling.
 */
import { act } from "react";
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { MarkdownRenderer } = await import("../../src/web/components/shared/markdown-renderer");
const { ChatTabIdContext } = await import("../../src/web/components/shared/markdown-context");
const { MessageInput } = await import("../../src/web/components/chat/message-input");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { api } = await import("../../src/web/lib/api-client");
const { SEND_TO_CHAT_EVENT } = await import("../../src/web/lib/send-to-chat");

const BLOCK = "```bash\necho hi\n```";
const realPanels = usePanelStore.getState();
let views: Mounted[] = [];
let sent: string[] = [];
let delivered: Array<{ text: string; label?: string; targetTabId?: string }> = [];
let result = { output: "", exitCode: 0, timedOut: false, stopped: false, durationMs: 100 };
const spies: Array<{ mockRestore(): void }> = [];
const record = (e: Event) => { delivered.push((e as CustomEvent).detail); };

beforeEach(() => {
  sent = [];
  delivered = [];
  result = { output: "", exitCode: 0, timedOut: false, stopped: false, durationMs: 100 };
  spies.push(spyOn(api, "get").mockImplementation(((path: string) =>
    Promise.resolve(path.includes("/chat/slash-items") ? { items: [], recentNames: [] } : [])) as typeof api.get));
  spies.push(spyOn(api, "post").mockImplementation((() => Promise.resolve(result)) as typeof api.post));
  // Chat "other" is the one the user last selected; the block lives in chat "holder".
  usePanelStore.setState({
    panels: { p: { id: "p", activeTabId: "other", tabHistory: [], tabs: [
      { id: "holder", type: "chat", title: "A", projectId: "ppm", closable: true, metadata: { projectName: "ppm" } },
      { id: "other", type: "chat", title: "B", projectId: "ppm", closable: true, metadata: { projectName: "ppm" } },
    ] } },
    focusedPanelId: "p",
    setActiveTab: () => {},
  } as never);
  window.addEventListener(SEND_TO_CHAT_EVENT, record);
});
afterEach(async () => {
  window.removeEventListener(SEND_TO_CHAT_EVENT, record);
  for (const view of views.splice(0)) await view.unmount();
  for (const spy of spies.splice(0)) spy.mockRestore();
  usePanelStore.setState({ panels: realPanels.panels, focusedPanelId: realPanels.focusedPanelId, setActiveTab: realPanels.setActiveTab });
});

async function show(element: React.ReactNode) {
  const view = await mount(element);
  views.push(view);
  return view.container;
}
const composer = (tabId: string) => show(<MessageInput projectName="ppm" tabId={tabId} onSend={(c) => { sent.push(c); }} />);
const button = (root: Element, label: string) => root.querySelector(`button[aria-label="${label}"]`);

/** The block, in chat `tabId` (or outside any chat), after one Run. */
async function run(tabId?: string) {
  const root = await show(
    <ChatTabIdContext.Provider value={tabId}>
      <MarkdownRenderer content={BLOCK} projectName="ppm" codeActions />
    </ChatTabIdContext.Provider>,
  );
  await click(root.querySelector('button[title="Run (output below)"]'));
  return root;
}

async function type(root: Element, value: string) {
  const el = root.querySelector("textarea")!;
  const setValue = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), "value")!.set!;
  await act(async () => {
    setValue.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("a Run's output", () => {
  it("adds command, exit line and output to the chat holding the block, sending nothing", async () => {
    result = { ...result, output: "one\n```\ntwo\n\n", exitCode: 1 };
    const holder = await composer("holder");
    const other = await composer("other");
    await type(holder, "half typed");
    const block = await run("holder");
    await click(button(block, "Add to current chat"));

    expect(delivered).toEqual([{
      targetTabId: "holder",
      projectName: "ppm",
      label: "Command output",
      text: "Command run from a code block\n```\necho hi\n```\nExit 1 · 0.1s\n````\none\n```\ntwo\n````",
    }]);
    expect(holder.textContent).toContain("Command output");
    expect(other.textContent).not.toContain("Command output");
    expect(holder.querySelector("textarea")!.value).toBe("half typed");
    expect(sent).toEqual([]);
  });

  it("outside a chat, goes to the selected chat", async () => {
    result = { ...result, output: "hi" };
    const block = await run();
    await composer("other");
    await click(button(block, "Add to current chat"));
    expect(delivered.map((d) => d.targetTabId)).toEqual(["other"]);
  });

  it("with no output, still adds the command and exit line, and offers no Copy", async () => {
    await composer("holder");
    const block = await run("holder");
    expect(button(block, "Copy output")).toBeNull();
    await click(button(block, "Add to current chat"));
    expect(delivered[0]!.text).toBe("Command run from a code block\n```\necho hi\n```\nExit 0 · 0.1s");
  });

  it("copies the whole output alone, over plain HTTP too", async () => {
    result = { ...result, output: Array.from({ length: 200 }, (_, i) => `line ${i}`).join("\n") + "\n" };
    const realClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    const realExec = document.execCommand;
    let copied = "";
    document.execCommand = () => { copied = document.querySelector("textarea")!.value; return true; };
    try {
      const block = await run("holder");
      await click(button(block, "Copy output"));
      expect(copied).toBe(result.output.trimEnd());
      expect(button(block, "Copied")).not.toBeNull();
    } finally {
      document.execCommand = realExec;
      if (realClipboard) Object.defineProperty(navigator, "clipboard", realClipboard);
      else delete (navigator as unknown as Record<string, unknown>).clipboard;
    }
  });

  it("orders Copy, Add, Close, and offers none but Stop while running", async () => {
    result = { ...result, output: "hi" };
    const done = await run("holder");
    const labels = [...done.querySelectorAll("[data-code-block-run] button")].map((b) => b.getAttribute("aria-label"));
    expect(labels).toEqual(["Copy output", "Add to current chat", "Close output"]);

    spies.push(spyOn(api, "post").mockImplementation((() => new Promise(() => {})) as typeof api.post));
    const running = await run("holder");
    expect([...running.querySelectorAll("[data-code-block-run] button")].map((b) => b.getAttribute("aria-label"))).toEqual(["Stop"]);
  });

  it("is not a <pre>, which the Markdown styles would box again and clip", async () => {
    result = { ...result, output: "hi" };
    const block = await run("holder");
    expect(block.querySelector("[data-run-output]")!.tagName).toBe("DIV");
    expect(block.querySelectorAll("[data-code-block-run] pre")).toHaveLength(0);
  });
});
