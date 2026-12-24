/**
 * "Tool calls in chat" (ppm/313): "Blocks" (the default) draws each call as a line in its own frame;
 * "Claude Code" draws it as PPM did at f53d8e13f with its "Terminal block" shell style and compact rows.
 * The older tests of that look are the `claude-look-*.test.tsx` files beside this one.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, type ReactNode } from "react";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import type { ChatEvent } from "../../src/types/chat";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { InterleavedEvents } = await import("../../src/web/components/chat/message-events");
const { TasksBar } = await import("../../src/web/components/chat/task-tracker");
const { ChatBehaviorSettings } = await import("../../src/web/components/settings/chat-behavior-settings");
const { OutcomeUnknownContext } = await import("../../src/web/components/chat/late-results-context");
const { GroupTranscriptMessages } = await import("../../src/web/components/group-chat/group-transcript-messages");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");
const { forgetToolChoices } = await import("../../src/web/lib/tool-choices");

const realStyle = useSettingsStore.getState().shellCommandStyle;
const realViewMode = useChatViewMode.getState().mode;
let view: Mounted | null = null;
beforeEach(() => {
  useSettingsStore.setState({ shellCommandStyle: "terminal" });
  useChatViewMode.setState({ mode: "normal" });
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  forgetToolChoices();
  useSettingsStore.setState({ shellCommandStyle: realStyle });
  useChatViewMode.setState({ mode: realViewMode });
});

const use = (tool: string, input: unknown, id = "c1") => ({ type: "tool_use", tool, toolUseId: id, input }) as ChatEvent;
const res = (output: string, extra: Record<string, unknown> = {}, id = "c1") => ({ type: "tool_result", toolUseId: id, output, ...extra }) as ChatEvent;
const bash = use("Bash", { command: "ls -a", description: "List files" });
const read = use("Read", { file_path: "/x/a.ts" });
const edit = use("Edit", { file_path: "/x/a.ts", old_string: "one", new_string: "two" });
const mcp = use("mcp__slack__conversations_history", { channel: "C1" });

const ref = (id = "c1") => document.querySelector(`[data-tool-ref="${id}"]`)!;
const text = () => document.body.textContent ?? "";
const button = (label: RegExp) => [...document.querySelectorAll("button")].find((b) => label.test(b.textContent ?? ""))!;
const setLook = async (style: "card" | "terminal") => { await act(async () => { useSettingsStore.setState({ shellCommandStyle: style }); }); };
const setMode = async (mode: "normal" | "verbose") => { await act(async () => { useChatViewMode.setState({ mode }); }); };
/** A line of the Blocks look. */
const isLine = () => !!document.querySelector(".tool-line");

describe("the setting", () => {
  it("is Blocks unless this device saved the old terminal choice, which starts on Claude Code", async () => {
    const saved = localStorage.getItem("ppm-settings");
    const load = async (value: string | null, tag: string) => {
      if (value === null) localStorage.removeItem("ppm-settings");
      else localStorage.setItem("ppm-settings", JSON.stringify({ shellCommandStyle: value }));
      const fresh = await import(`../../src/web/stores/settings-store?${tag}`) as typeof import("../../src/web/stores/settings-store");
      return fresh.useSettingsStore.getState().shellCommandStyle;
    };
    try {
      expect(await load(null, "none")).toBe("card");
      expect(await load("terminal", "terminal")).toBe("terminal");
      expect(await load("something", "other")).toBe("card");
    } finally {
      if (saved === null) localStorage.removeItem("ppm-settings");
      else localStorage.setItem("ppm-settings", saved);
    }
  });

  it("offers two looks and saves the one chosen", async () => {
    useSettingsStore.setState({ shellCommandStyle: "card" });
    view = await mount(<ChatBehaviorSettings />);
    const group = document.querySelector('[role="radiogroup"][aria-label="Tool calls in chat"]')!;
    const radios = [...group.querySelectorAll<HTMLButtonElement>('[role="radio"]')];
    expect(radios.map((r) => [r.textContent, r.getAttribute("aria-checked")])).toEqual([["Blocks", "true"], ["Claude Code", "false"]]);
    await click(radios[1]!);
    expect(useSettingsStore.getState().shellCommandStyle).toBe("terminal");
    expect(JSON.parse(localStorage.getItem("ppm-settings")!).shellCommandStyle).toBe("terminal");
    await click(radios[0]!);
    expect(JSON.parse(localStorage.getItem("ppm-settings")!).shellCommandStyle).toBe("card");
  });
});

describe("which frame a call gets", () => {
  const cases: [string, ChatEvent, ChatEvent | undefined, "bash" | "row" | "card"][] = [
    ["Bash", bash, res("a"), "bash"],
    ["PowerShell", use("PowerShell", { command: "dir" }), res("a"), "bash"],
    ["MCP with a text answer", mcp, res("a"), "row"],
    ["MCP still running", mcp, undefined, "row"],
    ["Grep", use("Grep", { pattern: "x" }), res("a"), "row"],
    ["WebSearch", use("WebSearch", { query: "x" }), res("a"), "row"],
    ["MCP with a block answer", mcp, res([{ type: "image" }] as unknown as string), "card"],
    ["Read", read, res("a"), "card"],
    ["Write", use("Write", { file_path: "/x/a.ts", content: "a" }), res("ok"), "card"],
    ["TaskCreate", use("TaskCreate", { subject: "x" }), res("ok"), "card"],
    ["a PPM tool", use("mcp__ppm-tabs__memory_search", { query: "x" }), res("[]"), "card"],
    ["a database tool", use("mcp__ppm-db__db_query", { connection: "d", sql: "select 1" }), res("x"), "card"],
    ["a device tool", use("mcp__ppm-tabs__read_terminal", {}), res("x"), "card"],
  ];
  for (const [name, tool, result, kind] of cases) {
    it(`draws ${name} as the ${kind}`, async () => {
      view = await mount(<ToolCard tool={tool} result={result} completed={!!result} />);
      const el = ref();
      const got = el.hasAttribute("data-bash-block") ? "bash" : el.hasAttribute("data-tool-row") ? "row" : el.className.includes("rounded-[11px]") ? "card" : el.className;
      expect(got).toBe(kind);
      expect(isLine()).toBe(false);
    });
  }
});

describe("the bordered card", () => {
  it("is closed until pressed, then shows what was sent and answered", async () => {
    view = await mount(<ToolCard tool={read} result={res("the file")} completed />);
    expect(text()).not.toContain("the file");
    await click(ref().querySelector("button"));
    expect(text()).toContain("the file");
  });

  it("opens an Edit by itself, folds it once when it failed, and leaves what the reader then does", async () => {
    view = await mount(<ToolCard tool={edit} />);
    const open = () => !!ref().querySelector(".select-text");
    expect(open()).toBe(true);
    await view.rerender(<ToolCard tool={edit} result={res("no such string", { isError: true })} completed />);
    expect(open()).toBe(false);
    await click(ref().querySelector("button"));
    expect(open()).toBe(true);
    await view.rerender(<ToolCard tool={edit} result={res("no such string", { isError: true })} completed />);
    expect(open()).toBe(true);
  });

  it("says Stopped, never a tick, for a call the turn ended without", async () => {
    view = await mount(<ToolCard tool={read} completed />);
    expect(ref().textContent).toContain("Stopped");
    expect(ref().querySelector(".lucide-circle-check, .lucide-check-circle-2, .text-success:not(span.rounded-\\[7px\\])")).toBeNull();
  });

  it("says No result when the record was read before the turn ended", async () => {
    view = await mount(<OutcomeUnknownContext.Provider value={true}><ToolCard tool={read} completed /></OutcomeUnknownContext.Provider>);
    expect(ref().textContent).toContain("No result");
  });

  it("keeps the output folded behind its line count", async () => {
    view = await mount(<ToolCard tool={read} result={res("1\n2\n3\n4\n5")} completed />);
    await click(ref().querySelector("button"));
    expect(button(/Output \(5 lines\)/)).toBeDefined();
  });

  it("says a command ran unasked and carries the AI-approved mark", async () => {
    view = await mount(<ToolCard tool={read} result={res("x", { autoApproved: "readonly" })} completed mark={<span data-mark="">ok</span>} />);
    expect(document.querySelector('[data-testid="tool-ran-readonly"]')).not.toBeNull();
    expect(document.querySelector("[data-mark]")).not.toBeNull();
  });
});

describe("the icon the old look wrote inside a card's line", () => {
  const cases: [string, unknown][] = [
    ["TodoWrite", { todos: [] }], ["TaskCreate", { subject: "x" }], ["TaskUpdate", { taskId: "1", status: "completed" }],
    ["TaskStop", { taskId: "1" }], ["ScheduleWakeup", { delaySeconds: 60 }], ["ImageGen", { prompt: "a cat" }], ["ToolSearch", { query: "x" }],
  ];
  for (const [tool, input] of cases) {
    it(`is there for ${tool}`, async () => {
      view = await mount(<ToolCard tool={use(tool, input)} completed />);
      expect(ref().querySelector(".truncate svg")).not.toBeNull();
    });
  }

  it("is there for an agent nested in an agent's window", async () => {
    view = await mount(<ToolCard tool={use("Agent", { description: "Find callers" })} variant="window" completed />);
    expect(ref().querySelector(".truncate svg")).not.toBeNull();
  });
});

describe("the terminal block and the row", () => {
  it("keep the AI-approved mark", async () => {
    for (const tool of [bash, mcp]) {
      view = await mount(<ToolCard tool={tool} result={res("x")} completed mark={<span data-mark="">ok</span>} />);
      expect(document.querySelector("[data-mark]")).not.toBeNull();
      await view.unmount();
      view = null;
    }
  });

  it("say No result and Stopped in words, with a dot that is not the success one", async () => {
    for (const tool of [bash, mcp]) {
      for (const [unknown, word] of [[true, "No result"], [false, "Stopped"]] as const) {
        view = await mount(<OutcomeUnknownContext.Provider value={unknown}><ToolCard tool={tool} completed /></OutcomeUnknownContext.Provider>);
        expect(ref().textContent).toContain(word);
        const dot = ref().querySelector('[role="img"]')!;
        expect(dot.getAttribute("aria-label")).toBe(word);
        expect(dot.className).not.toContain("bg-success");
        await view.unmount();
        view = null;
      }
    }
  });

  it("show the command and its output however the call was left in the Blocks look", async () => {
    useSettingsStore.setState({ shellCommandStyle: "card" });
    view = await mount(<ToolCard tool={bash} result={res("a.ts")} completed />);
    await click(ref().querySelector(".tl-row"));
    await click(ref().querySelector(".tl-row"));
    expect(text()).not.toContain("a.ts");
    await setLook("terminal");
    expect(ref().querySelector("[data-bash-command]")!.textContent).toBe("$ls -a");
    expect(ref().textContent).toContain("a.ts");
  });

  it("keep the output when Request is opened", async () => {
    view = await mount(<ToolCard tool={mcp} result={res("hello")} completed />);
    await click(button(/^Request/));
    expect(document.querySelector("[data-tool-request]")!.textContent).toContain("C1");
    expect(document.querySelector("[data-tool-output]")!.textContent).toContain("hello");
  });
});

describe("the view mode", () => {
  it("puts the choices of both looks back, the hidden one too", async () => {
    const long = res(Array.from({ length: 20 }, (_, i) => `line ${i}`).join("\n"));
    useSettingsStore.setState({ shellCommandStyle: "card" });
    view = await mount(<ToolCard tool={bash} result={long} completed />);
    await click(ref().querySelector(".tl-row"));
    await setLook("terminal");
    await click(button(/more lines/));
    expect(ref().textContent).toContain("Show less");
    await setMode("verbose");
    await setMode("normal");
    expect(ref().textContent).toContain("more lines");
    await setLook("card");
    expect(ref().querySelector(".tl-body")).toBeNull();
  });
});

describe("thinking", () => {
  const think = [{ type: "thinking", content: "Look at the list first." }] as ChatEvent[];
  const block = () => document.querySelector("[data-thinking-block]")!;

  it("is a row of its own, and does not open by itself while it runs", async () => {
    view = await mount(<InterleavedEvents events={think} isStreaming />);
    expect(isLine()).toBe(false);
    expect(block().textContent).toContain("Thinking…");
    expect(block().hasAttribute("data-expanded")).toBe(false);
    await click(block().querySelector("button"));
    expect(block().textContent).toContain("Look at the list first.");
    await view.rerender(<InterleavedEvents events={think} isStreaming={false} />);
    expect(block().hasAttribute("data-expanded")).toBe(true);
  });

  it("opens in Verbose", async () => {
    useChatViewMode.setState({ mode: "verbose" });
    view = await mount(<InterleavedEvents events={think} isStreaming={false} />);
    expect(block().hasAttribute("data-expanded")).toBe(true);
  });

  it("is the old box in a group chat's transcript", async () => {
    view = await mount(<GroupTranscriptMessages messages={[{ id: "1", role: "assistant", content: "", events: think, timestamp: "2026-12-24T00:00:00Z" }]} config={null} />);
    expect(isLine()).toBe(false);
    await click(button(/Thinking/));
    expect(text()).toContain("Look at the list first.");
  });
});

describe("the other cards", () => {
  const bordered = async (node: ReactNode) => {
    view = await mount(node);
    expect(isLine()).toBe(false);
    expect(ref().className).toContain("rounded-[11px]");
  };

  it("draws a tab tool's card with its Open button", async () => {
    await bordered(<ToolCard tool={use("mcp__ppm-tabs__open_file", { path: "src/a.ts" })} result={res("Opened")} completed />);
    expect(button(/^Open$/)).toBeDefined();
    expect(ref().textContent).toContain("Opened · a.ts");
  });

  it("draws a session tool's card", async () => {
    await bordered(<ToolCard tool={use("mcp__ppm-sessions__send_to_session", { session_id: "s1", message: "hi" })} completed />);
    expect(ref().hasAttribute("data-session-collab-card")).toBe(true);
  });

  it("draws an agent's card", async () => {
    await bordered(<ToolCard tool={use("Agent", { description: "Find callers" })} />);
    expect(ref().textContent).toContain("Find callers");
  });

  it("draws the Tasks bar and a TodoWrite list as before", async () => {
    view = await mount(<TasksBar tasks={[{ id: "1", status: "completed", subject: "Measure" }, { id: "2", status: "pending", subject: "Note it" }] as never} />);
    const bar = document.querySelector("[data-tasks-bar] button")!;
    expect(bar.textContent).toBe("Tasks1/2 done");
    await click(bar);
    expect(text()).toContain("✓Measure");
    expect(text()).toContain("○Note it");
    await view.unmount();
    view = await mount(<ToolCard tool={use("TodoWrite", { todos: [{ content: "Measure", status: "completed" }] })} completed />);
    await click(ref().querySelector("button"));
    expect(text()).toContain("✓Measure");
  });
});
