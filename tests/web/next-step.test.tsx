/**
 * The next-step box (ppm/155): the `next_step` tool's card under Claude's and Codex's names, the box's wire shape and
 * show rules, the box itself (the recommendation first with its shortcut hint, a press sending the label), the
 * composer's Ctrl/⌘+Enter, and `useChat` taking it from the event and the greeting and dropping it.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { forgetToolChoices } = await import("../../src/web/lib/tool-choices");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { TAB_TOOLS, ppmToolOn } = await import("../../src/shared/ppm-tools");
const { nextStepFromWire, nextStepFromEvent, nextStepToShow, pressesFirstReply } = await import("../../src/web/lib/next-step");
const { NextStepBox } = await import("../../src/web/components/chat/next-step-box");
const { MessageInput } = await import("../../src/web/components/chat/message-input");
const { useChat } = await import("../../src/web/hooks/use-chat");
const { WsClient } = await import("../../src/web/lib/ws-client");
const { api } = await import("../../src/web/lib/api-client");

let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
afterEach(() => forgetToolChoices());
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const spy of spies.splice(0)) spy.mockRestore();
});

const ARGS = { recap: "Fixed the parser; the tests pass.", ask: "Commit the fix?", replies: ["Commit", "Not yet"] };
const blocks = (text: string) => JSON.stringify([{ type: "text", text }]);

describe("the tool's card", () => {
  async function header(tool: string, input: unknown, result?: { output: string; isError?: boolean }, completed = false) {
    view = await mount(
      <ToolCard
        tool={{ type: "tool_use", tool, input, toolUseId: "t1" } as never}
        result={result ? ({ type: "tool_result", output: result.output, isError: result.isError ?? false, toolUseId: "t1" } as never) : undefined}
        completed={completed}
      />,
    );
    const c = view.container;
    return { summary: c.querySelector("[data-ppm-tool-summary]")?.textContent ?? null, stopped: !!c.querySelector("[data-ppm-tool-stopped]"), text: c.textContent ?? "" };
  }

  it("reads the question and its replies under Claude's name", async () => {
    const h = await header("mcp__ppm-tabs__next_step", ARGS, { output: blocks("Held: PPM shows it under your answer when this turn ends.") });
    expect(h.summary).toBe("Next step Commit the fix? · Commit · Not yet");
  });

  it("reads the recap when nothing waits on the user, under Codex's name and wrapped arguments", async () => {
    const h = await header("ppm_tabs:next_step", { server: "ppm_tabs", tool: "next_step", arguments: { recap: "Renamed the helper." } }, { output: "Recap noted" });
    expect(h.summary).toBe("Next step Renamed the helper.");
  });

  it("running, failed, stopped and odd input fall back to a line from the input, never 'undefined'", async () => {
    let h = await header("mcp__ppm-tabs__next_step", ARGS);
    expect(h.summary).toBe("Next step Commit the fix? · Commit · Not yet");
    await view!.unmount();
    h = await header("mcp__ppm-tabs__next_step", { recap: "r", ask: "Go?" }, { output: blocks("Not shown: ask needs one to three replies that answer it."), isError: true });
    expect(h.summary).toBe("Next step Go?");
    expect(h.text).toContain("needs one to three replies");
    await view!.unmount();
    h = await header("mcp__ppm-tabs__next_step", {}, undefined, true);
    expect(h.summary).toBe("Next step");
    expect(h.stopped).toBe(true);
    await view!.unmount();
    h = await header("mcp__ppm-tabs__next_step", { ask: 3, replies: "x" }, { output: "odd" });
    expect(h.summary).toBe("Next step");
    expect(h.text).not.toContain("undefined");
  });

  // Chats saved before ppm/315 hold calls refused for want of an answer; the person gets a gray line, not a red card (ppm/280).
  const OLD_REFUSAL = "Not shown: your turn has no answer text after its last tool call, and the box's question points at that answer. Write your full answer now as normal text, including any draft, message or command the question refers to (thinking is not shown to the user), then call next_step again.";
  const NEW_REFUSAL = "Not shown: your turn has no answer text after its last tool call. This is not a PPM error: do not tell the user the box is broken.";

  for (const [name, tool, input, output, isError] of [
    ["the old words under Claude's name", "mcp__ppm-tabs__next_step", ARGS, blocks(OLD_REFUSAL), true],
    ["the new words under Claude's name", "mcp__ppm-tabs__next_step", ARGS, blocks(NEW_REFUSAL), true],
    ["Codex's name and plain text", "ppm_tabs:next_step", { server: "ppm_tabs", tool: "next_step", arguments: ARGS }, NEW_REFUSAL, true],
    ["a Codex call not marked as failed", "ppm_tabs:next_step", { server: "ppm_tabs", tool: "next_step", arguments: ARGS }, NEW_REFUSAL, false],
  ] as const) {
    it(`a box refused for want of an answer is one gray line, opening to the call and the reason: ${name}`, async () => {
      const h = await header(tool, input, { output, isError });
      const c = view!.container;
      expect(h.text).toBe("Next step · not shown, the answer comes first");
      expect(c.innerHTML).not.toContain("error");
      expect(c.innerHTML).not.toContain("text-success");
      const line = c.querySelector("button")!;
      expect(line.getAttribute("aria-expanded")).toBe("false");
      await act(async () => { line.click(); });
      expect(line.getAttribute("aria-expanded")).toBe("true");
      expect(c.textContent).toContain("Not shown: your turn has no answer text");
      expect(c.textContent).toContain("Commit the fix?");
      expect(c.innerHTML).not.toContain("text-error");
    });
  }

  it("any other refusal stays a red card, also one that only quotes the words", async () => {
    for (const output of ["Not shown: ask needs one to three replies that answer it.", "Tool is off. Not shown: your turn has no answer text after its last tool call"]) {
      const h = await header("mcp__ppm-tabs__next_step", ARGS, { output: blocks(output), isError: true });
      expect(h.summary).toBe("Next step Commit the fix? · Commit · Not yet");
      expect(view!.container.querySelector("[data-ppm-tool-error]")?.textContent).toBe(output);
      expect(view!.container.querySelector('[data-tool-status="error"]')).not.toBeNull();
      await view!.unmount();
    }
  });

  it("is a tab tool, off until its feature introduction is answered, with a line of its own", () => {
    expect(TAB_TOOLS as readonly string[]).toContain("next_step");
    expect(ppmToolOn({}, "next_step")).toBe(false);
    expect(ppmToolOn({ ppm_tools: { next_step: true } }, "next_step")).toBe(true);
    expect(ppmToolOn({ ppm_tools: { next_step: false } }, "next_step")).toBe(false);
    expect(ppmToolHasOwnLine("next_step")).toBe(true);
    for (const name of ["mcp__ppm-tabs__next_step", "ppm_tabs:next_step"]) {
      expect(ppmToolSummary(name, {}, { isError: false })?.label).toBe("Next step");
    }
  });
});

describe("the box's rules", () => {
  it("takes a box with a question and a reply, and nothing else", () => {
    expect(nextStepFromWire({ id: "b1", turnId: "t1", ...ARGS, source: "tool" })).toEqual({ id: "b1", turnId: "t1", ...ARGS, source: "tool" });
    expect(nextStepFromWire({ id: "b1", ask: "Go?", replies: ["Go", "", 3, "x".repeat(25), "Wait", "Later", "Four"], source: "fallback" }))
      .toEqual({ id: "b1", recap: "", ask: "Go?", replies: ["Go", "Wait", "Later"], source: "fallback" });
    expect(nextStepFromWire({ id: "b1", recap: "r" })).toBeNull();
    expect(nextStepFromWire({ id: "b1", ask: "Go?", replies: [] })).toBeNull();
    expect(nextStepFromWire({ ask: "Go?", replies: ["Go"] })).toBeNull();
    expect(nextStepFromWire(null)).toBeNull();
  });

  it("drops a box for a turn this tab saw superseded, and shows one only while idle", () => {
    const box = nextStepFromWire({ id: "b1", turnId: "t1", ...ARGS })!;
    expect(nextStepFromEvent({ id: "b1", turnId: "t1", ...ARGS }, ["t1", "t2"])).toBeNull();
    expect(nextStepFromEvent({ id: "b1", turnId: "t2", ...ARGS }, ["t1", "t2"])?.id).toBe("b1");
    expect(nextStepToShow({ box, idle: true, disabled: false })).toBe(box);
    expect(nextStepToShow({ box, idle: false, disabled: false })).toBeNull();
    expect(nextStepToShow({ box, idle: true, disabled: true })).toBeNull();
  });

  it("presses the first reply on Ctrl/⌘+Enter only with nothing typed", () => {
    const e = (o: Partial<{ key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; altKey: boolean; isComposing: boolean }>) =>
      ({ key: "Enter", ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, ...o });
    expect(pressesFirstReply(e({ ctrlKey: true }), "")).toBe(true);
    expect(pressesFirstReply(e({ metaKey: true }), "  ")).toBe(true);
    expect(pressesFirstReply(e({ ctrlKey: true }), "my own words")).toBe(false);
    expect(pressesFirstReply(e({}), "")).toBe(false);
    expect(pressesFirstReply(e({ ctrlKey: true, shiftKey: true }), "")).toBe(false);
    expect(pressesFirstReply(e({ ctrlKey: true, isComposing: true }), "")).toBe(false);
  });
});

describe("the box", () => {
  it("shows the recap, the question and the replies, the recommendation first with its shortcut", async () => {
    const pressed: string[] = [];
    view = await mount(<NextStepBox box={{ id: "b1", ...ARGS, source: "tool" }} onReply={(l) => pressed.push(l)} />);
    const c = view.container;
    expect(c.textContent).toContain(ARGS.recap);
    expect(c.textContent).toContain(ARGS.ask);
    const buttons = [...c.querySelectorAll("[data-next-step-reply]")] as HTMLButtonElement[];
    expect(buttons.map((b) => b.querySelector("span")?.textContent)).toEqual(["Commit", "Not yet"]);
    expect(buttons[0]!.querySelector("[data-next-step-hint]")?.textContent).toMatch(/^(Ctrl|⌘)↩$/);
    expect(buttons[0]!.getAttribute("aria-keyshortcuts")).toBeTruthy();
    expect(buttons[1]!.querySelector("[data-next-step-hint]")).toBeNull();
    await act(async () => buttons[1]!.click());
    expect(pressed).toEqual(["Not yet"]);
  });

  it("draws nothing without a box", async () => {
    view = await mount(<NextStepBox box={null} onReply={() => {}} />);
    expect(view.container.querySelector("[data-testid=next-step-box]")).toBeNull();
  });
});

describe("the composer's shortcut", () => {
  async function composer(onQuickReply?: () => void) {
    spies.push(spyOn(api, "get").mockImplementation(((path: string) =>
      Promise.resolve(path.includes("/chat/slash-items") ? { items: [], recentNames: [] } : [])) as typeof api.get));
    const sent: string[] = [];
    view = await mount(<MessageInput projectName="ppm" onSend={(content) => { sent.push(content); }} onQuickReply={onQuickReply} />);
    const desktop = view.container.querySelectorAll("textarea")[1] as HTMLTextAreaElement;
    return { desktop, sent };
  }
  const key = async (el: HTMLTextAreaElement, init: KeyboardEventInit) =>
    act(async () => { el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init })); });
  const type = async (el: HTMLTextAreaElement, text: string) =>
    act(async () => {
      const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), "value")!.set!;
      setter.call(el, text);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });

  it("presses the first reply on Ctrl+Enter in the empty box", async () => {
    let pressed = 0;
    const { desktop, sent } = await composer(() => { pressed++; });
    await key(desktop, { key: "Enter", ctrlKey: true });
    expect(pressed).toBe(1);
    expect(sent).toEqual([]);
  });

  it("leaves Ctrl+Enter to the draft once something is typed, and does nothing without a box", async () => {
    let pressed = 0;
    const { desktop } = await composer(() => { pressed++; });
    await type(desktop, "my own words");
    await key(desktop, { key: "Enter", ctrlKey: true });
    expect(pressed).toBe(0);
    await view!.unmount();
    view = null;
    const plain = await composer(undefined);
    await key(plain.desktop, { key: "Enter", ctrlKey: true });
    expect(plain.sent).toEqual([]);
  });
});

describe("useChat", () => {
  let chat: ReturnType<typeof useChat>;
  let receive: (event: MessageEvent) => void;
  function Probe() {
    chat = useChat("session", "claude", "proj");
    return null;
  }
  const emit = async (frame: unknown) => act(async () => receive(new MessageEvent("message", { data: JSON.stringify(frame) })));
  const greeting = (extra: Record<string, unknown>) => ({ type: "session_state", sessionId: "session", phase: "idle", pendingApproval: null, sessionTitle: null, ...extra });
  const event = (id: string, turnId?: string) => ({ type: "next_step", sessionId: "session", id, ...(turnId ? { turnId } : {}), ...ARGS, source: "tool" });

  beforeEach(async () => {
    spies.push(
      spyOn(WsClient.prototype, "connect").mockImplementation(() => {}),
      spyOn(WsClient.prototype, "send").mockImplementation(() => {}),
      spyOn(WsClient.prototype, "onMessage").mockImplementation((handler) => { receive = handler; return () => {}; }),
      spyOn(api, "get").mockResolvedValue([] as never),
    );
    view = await mount(<Probe />);
    await emit(greeting({}));
  });

  it("takes the box from its event and drops it on the matching clear", async () => {
    await emit(event("b1", "t1"));
    expect(chat.nextStep?.replies).toEqual(["Commit", "Not yet"]);
    await emit({ type: "next_step_cleared", sessionId: "session", id: "other" });
    expect(chat.nextStep?.id).toBe("b1");
    await emit({ type: "next_step_cleared", sessionId: "session", id: "b1" });
    expect(chat.nextStep).toBeNull();
  });

  it("drops the box when a turn starts, and keeps it across a reconnect's greeting", async () => {
    await emit(event("b1", "t1"));
    await emit({ type: "turn_started", sessionId: "session", turnId: "t2" });
    expect(chat.nextStep).toBeNull();
    await emit(greeting({ nextStep: { id: "b2", turnId: "t2", ...ARGS, source: "fallback" } }));
    expect(chat.nextStep?.id).toBe("b2");
    expect(chat.nextStep?.source).toBe("fallback");
    // A greeting without the field (a model switch) leaves it alone; one while running drops it.
    await emit(greeting({}));
    expect(chat.nextStep?.id).toBe("b2");
    await emit(greeting({ phase: "streaming" }));
    expect(chat.nextStep).toBeNull();
  });

  it("drops the box when the person sends a message", async () => {
    await emit(event("b1"));
    await act(async () => { chat.sendMessage("Commit"); });
    expect(chat.nextStep).toBeNull();
  });
});
