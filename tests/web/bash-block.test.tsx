/**
 * A shell command's line (ppm/289): closed until clicked, `$ command` with bold program names and
 * the output under it, opening by itself while the command prints, and "Run in background".
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createRef, type ReactNode } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const { tokenizeShell } = await import("../../src/web/lib/shell-highlight");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ChatBehaviorSettings } = await import("../../src/web/components/settings/chat-behavior-settings");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");
// The stores are process-wide under `bun test tests/web`: put back every pref the tests below touch.
const realShellStyle = useSettingsStore.getState().shellCommandStyle;
const realViewMode = useChatViewMode.getState().mode;
afterEach(() => {
  useSettingsStore.setState({ shellCommandStyle: realShellStyle });
  useChatViewMode.setState({ mode: realViewMode });
});
const { forgetToolChoices } = await import("../../src/web/lib/tool-choices");
const { useTabStore } = await import("../../src/web/stores/tab-store");
const { ShellBackgroundContext } = await import("../../src/web/components/chat/bash-block");

describe("tokenizeShell", () => {
  const kinds = (src: string, kind: string) => tokenizeShell(src).filter((t) => t.kind === kind).map((t) => t.text);

  it("keeps every character, in order", () => {
    for (const src of [
      `cd /tmp/app && grep -rln "a\\|b" tests | head; ls .venv/bin/pytest >/dev/null && .venv/bin/pytest tests -k "x or y" 2>&1 | tail -5`,
      "echo 'it''s' \"q \\\" q\" $HOME `date` $(pwd)\nmake \\\n  all",
      "unterminated \"quote",
    ]) {
      expect(tokenizeShell(src).map((t) => t.text).join("")).toBe(src);
    }
  });

  it("finds the program at the start of each pipeline step", () => {
    const src = `cd /tmp/app && grep -rln "a\\|b" tests | head; ls .venv/bin/pytest >/dev/null && .venv/bin/pytest tests -k "x or y" 2>&1 | tail -5`;
    expect(kinds(src, "command")).toEqual(["cd", "grep", "head", "ls", ".venv/bin/pytest", "tail"]);
    expect(kinds(src, "string")).toEqual(['"a\\|b"', '"x or y"']);
    expect(kinds(src, "operator")).toEqual(["&&", "|", ";", ">", "&&", "2>&1", "|"]);
    expect(kinds(src, "flag")).toEqual(["-rln", "-k", "-5"]);
  });

  it("skips variable assignments and prefixes before the program", () => {
    expect(kinds("API_KEY= MODE=test PYTHONPATH=. python -m pytest", "command")).toEqual(["python"]);
    expect(kinds("API_KEY= MODE=test PYTHONPATH=. python -m pytest", "var")).toEqual(["API_KEY=", "MODE=test", "PYTHONPATH=."]);
    expect(kinds("sudo rm -rf build", "command")).toEqual(["sudo", "rm"]);
    expect(kinds("echo $(git rev-parse HEAD)\nnpm test", "command")).toEqual(["echo", "git", "npm"]);
  });
});

const LONG = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`).join("\n");
const bash = (input: Record<string, unknown>) => ({ type: "tool_use", tool: "Bash", toolUseId: "b1", input }) as never;
const block = () => document.querySelector("[data-bash-block]")!;
const open = () => click(block().querySelector(".tl-row")!);
const answer = (output: string, extra: Record<string, unknown> = {}) => ({ type: "tool_result", toolUseId: "b1", output, ...extra }) as never;

describe("ChatBehaviorSettings shell command style", () => {
  let view: Mounted | null = null;
  let savedStorage: string | null = null;
  beforeEach(() => {
    savedStorage = localStorage.getItem("ppm-settings");
    localStorage.removeItem("ppm-settings");
    useSettingsStore.setState({ shellCommandStyle: "card" });
  });
  afterEach(async () => {
    await view?.unmount();
    view = null;
    if (savedStorage === null) localStorage.removeItem("ppm-settings");
    else localStorage.setItem("ppm-settings", savedStorage);
  });

  it("switches between Card (default) and Terminal block and persists to localStorage", async () => {
    view = await mount(<ChatBehaviorSettings />);
    const group = document.querySelector('[role="radiogroup"][aria-label="Shell commands in chat"]')!;
    const cardBtn = [...group.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find((b) => b.textContent === "Card")!;
    const termBtn = [...group.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find((b) => b.textContent === "Terminal block")!;
    expect(cardBtn.getAttribute("aria-checked")).toBe("true");
    expect(termBtn.getAttribute("aria-checked")).toBe("false");

    await click(termBtn);
    expect(useSettingsStore.getState().shellCommandStyle).toBe("terminal");
    expect(termBtn.getAttribute("aria-checked")).toBe("true");
    expect(cardBtn.getAttribute("aria-checked")).toBe("false");
    expect(JSON.parse(localStorage.getItem("ppm-settings")!).shellCommandStyle).toBe("terminal");

    await click(cardBtn);
    expect(useSettingsStore.getState().shellCommandStyle).toBe("card");
    expect(cardBtn.getAttribute("aria-checked")).toBe("true");
    expect(JSON.parse(localStorage.getItem("ppm-settings")!).shellCommandStyle).toBe("card");
  });
});

describe("<ToolCard> for a shell command", () => {
  let view: Mounted | null = null;
  beforeEach(() => {
    useChatViewMode.setState({ mode: "normal" });
  });
  afterEach(async () => { await view?.unmount(); view = null; forgetToolChoices(); });

  it("draws the command after a prompt, the programs in bold, and the output under it", async () => {
    view = await mount(<ToolCard tool={bash({ command: "git status --short | head -3", description: "Show changed files" })} result={answer("M a.ts\nM b.ts")} completed />);
    expect(block().getAttribute("data-tool-status")).toBe("done");
    expect(block().textContent).toContain("Bash");
    expect(block().textContent).toContain("Show changed files");
    expect(block().textContent).not.toContain("M a.ts");
    await open();
    const cmd = document.querySelector("[data-bash-command]")!;
    expect(cmd.textContent).toBe("$git status --short | head -3");
    expect([...cmd.querySelectorAll("[data-shell-token=command]")].map((e) => e.textContent)).toEqual(["git", "head"]);
    expect(document.querySelector("[data-tool-output] pre")!.textContent).toBe("M a.ts\nM b.ts");
    expect(block().textContent).not.toContain("more lines");
    expect(block().textContent).not.toContain("Run in background");
  });

  it("folds long output to eight lines, opens the rest, and opens it all in an editor", async () => {
    view = await mount(<ToolCard tool={bash({ command: "seq 20" })} result={answer(LONG)} completed />);
    await open();
    const pre = () => document.querySelector("[data-tool-output] pre")!.textContent;
    expect(pre()).toBe(LONG.split("\n").slice(0, 8).join("\n"));
    const buttons = () => [...block().querySelectorAll("button")];
    await click(buttons().find((b) => b.textContent?.includes("12 more lines"))!);
    expect(pre()).toBe(LONG);
    const opened: unknown[] = [];
    const spy = spyOn(useTabStore.getState(), "openTab").mockImplementation(((tab: unknown) => { opened.push(tab); return "t"; }) as never);
    try {
      await click(buttons().find((b) => b.textContent?.includes("Open in tab"))!);
    } finally {
      spy.mockRestore();
    }
    expect(opened).toEqual([expect.objectContaining({ type: "editor", title: "Bash output", metadata: expect.objectContaining({ inlineContent: LONG, inlineLanguage: "plaintext" }) })]);
  });

  it("shows the newest output while running, then a failure with its exit code", async () => {
    const partial = createRef<Map<string, { content: string; lineCount: number }>>() as { current: Map<string, { content: string; lineCount: number }> };
    partial.current = new Map([["b1", { content: LONG, lineCount: 20 }]]);
    view = await mount(<ToolCard tool={bash({ command: "make test" })} bashPartialOutput={partial as never} />);
    expect(block().getAttribute("data-tool-status")).toBe("running");
    expect(document.querySelector("[data-bash-streaming]")!.textContent).toBe(LONG.split("\n").slice(-8).join("\n"));
    await view.rerender(<ToolCard tool={bash({ command: "make test" })} result={answer("1 failed", { isError: true, exitCode: 2 })} completed />);
    expect(block().getAttribute("data-tool-status")).toBe("error");
    expect(block().textContent).toContain("exit 2");
    expect(document.querySelector("[data-bash-streaming]")).toBeNull();
    // Opened by the running command, it stays open when the command ends.
    expect(document.querySelector("[data-tool-output]")).not.toBeNull();
  });

  it("stays closed if the reader closed it while the command printed", async () => {
    const partial = createRef<Map<string, { content: string; lineCount: number }>>() as { current: Map<string, { content: string; lineCount: number }> };
    partial.current = new Map([["b1", { content: "building\n", lineCount: 1 }]]);
    view = await mount(<ToolCard tool={bash({ command: "make" })} bashPartialOutput={partial as never} />);
    expect(block().textContent).toContain("1 line streaming");
    await open();
    await view.unmount();
    view = await mount(<ToolCard tool={bash({ command: "make" })} bashPartialOutput={partial as never} />);
    expect(document.querySelector("[data-bash-streaming]")).toBeNull();
  });

  it("marks a command the turn ended without as stopped, and draws PowerShell the same way", async () => {
    view = await mount(<ToolCard tool={bash({ command: "sleep 100" })} completed />);
    expect(block().getAttribute("data-tool-status")).toBe("stopped");
    expect(block().querySelector(".tl-meta")!.textContent).toBe("Stopped");
    await open();
    expect(document.querySelector("[data-tool-output]")).toBeNull();
    await view.unmount();
    view = await mount(<ToolCard tool={{ type: "tool_use", tool: "PowerShell", toolUseId: "p1", input: { command: "Get-ChildItem" } } as never} completed />);
    await open();
    expect(document.querySelector("[data-bash-command]")!.textContent).toBe("PS>Get-ChildItem");
  });
});

describe("Run in background", () => {
  let view: Mounted | null = null;
  afterEach(async () => { await view?.unmount(); view = null; forgetToolChoices(); });
  const link = () => document.querySelector<HTMLButtonElement>("[data-bash-background]");
  const inChat = (move: ((id: string) => void) | null, card: ReactNode) =>
    <ShellBackgroundContext.Provider value={move}>{card}</ShellBackgroundContext.Provider>;

  it("shows while the command runs in a chat that can move it, and asks for that call", async () => {
    const asked: string[] = [];
    view = await mount(inChat((id) => asked.push(id), <ToolCard tool={bash({ command: "make test" })} />));
    expect(link()!.textContent).toBe("Run in background");
    await click(link()!);
    expect(asked).toEqual(["b1"]);
    expect(link()!.textContent).toBe("Moving to background…");
    expect(link()!.disabled).toBe(true);
  });

  it("is absent once the command answered, when it already runs in the background, or where nothing can move it", async () => {
    const move = () => {};
    view = await mount(inChat(move, <ToolCard tool={bash({ command: "make test" })} result={answer("ok")} completed />));
    expect(link()).toBeNull();
    await view.rerender(inChat(move, <ToolCard tool={bash({ command: "make test" })} completed />));
    expect(link()).toBeNull();
    await view.rerender(inChat(move, <ToolCard tool={bash({ command: "npm run dev", run_in_background: true })} />));
    expect(link()).toBeNull();
    expect(block().textContent).toContain("in background");
    await view.rerender(inChat(null, <ToolCard tool={bash({ command: "make test" })} />));
    expect(link()).toBeNull();
  });
});
