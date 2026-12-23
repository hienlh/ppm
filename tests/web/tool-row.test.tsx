/**
 * A call's line (ppm/289): every tool is one line, closed until clicked; what it sent and what it
 * answered open under it. The helpers for names and previews came with the compact rows (ppm/152).
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/tool-row");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { forgetToolChoices } = await import("../../src/web/lib/tool-choices");
const { useTabStore } = await import("../../src/web/stores/tab-store");

describe("tool-row helpers", () => {
  it("reads MCP names from Claude and Codex", () => {
    expect(lib.mcpToolName("mcp__example-mcp__conversations_history")).toEqual({ server: "example-mcp", tool: "conversations_history" });
    expect(lib.mcpToolName("example_mcp:list_items")).toEqual({ server: "example_mcp", tool: "list_items" });
    expect(lib.mcpToolName("Read")).toBeNull();
    expect(lib.mcpLabel({ server: "example-mcp", tool: "conversations_history" })).toEqual({ server: "Example-mcp", tool: "conversations history" });
  });
  it("draws rows for MCP, web and Grep only", () => {
    for (const t of ["WebFetch", "WebSearch", "Grep", "mcp__x__y"]) expect(lib.usesToolRow(t)).toBe(true);
    for (const t of ["Bash", "PowerShell", "Read", "Edit", "Write", "Glob", "Agent", "TodoWrite"]) expect(lib.usesToolRow(t)).toBe(false);
  });
  it("previews the first lines and counts the rest", () => {
    expect(lib.previewLines("\n\na\nb\nc\nd\ne\nf\n", 4)).toEqual({ shown: "a\nb\nc\nd", more: 2, total: 6 });
    expect(lib.previewLines("one", 4)).toEqual({ shown: "one", more: 0, total: 1 });
    expect(lib.moreLinesLabel(1)).toBe("1 more line");
    expect(lib.moreLinesLabel(1234)).toBe("1,234 more lines");
    expect(lib.tailLines("1\n2\n3\n4\n5\n", 2)).toBe("4\n5");
  });
  it("cuts what opens in a tab at a million characters", () => {
    const big = "x".repeat(lib.OPEN_IN_TAB_MAX_CHARS + 5);
    expect(lib.openInTabContent(big).startsWith("x".repeat(100))).toBe(true);
    expect(lib.openInTabContent(big)).toContain("cut at 1,000,000 characters");
    expect(lib.openInTabContent("short")).toBe("short");
  });
});

const OUTPUT = ["id,user,text", "1,user1,hello", "2,user2,hi", "3,user1,ok", "4,user2,bye", "5,user1,later", "6,user2,sure", "7,user1,a", "8,user2,b", "9,user1,c"].join("\n");
const mcpTool = { type: "tool_use", tool: "mcp__example-mcp__conversations_history", toolUseId: "tu1", input: { channel: "C1" } } as never;
const mcpResult = { type: "tool_result", toolUseId: "tu1", output: OUTPUT } as never;

describe("<ToolCard> as a line", () => {
  let view: Mounted | null = null;
  afterEach(async () => { await view?.unmount(); view = null; forgetToolChoices(); });
  const line = () => document.querySelector("[data-tool-row]")!;
  const open = () => click(document.querySelector("[data-tool-row] .tl-row")!);
  const pre = () => document.querySelector("[data-tool-output] pre")!.textContent;
  const button = (label: string) => [...line().querySelectorAll("button")].find((b) => b.textContent?.includes(label))!;

  it("draws an MCP call as one closed line", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    expect(line().textContent).toBe("Example-mcp MCP conversations history");
    expect(line().getAttribute("data-tool-status")).toBe("done");
    expect(document.querySelector("[data-tool-output]")).toBeNull();
    expect(document.querySelector("[data-tool-request]")).toBeNull();
  });

  it("opens to the request, the first eight lines, the rest, and a tab with all of it", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    await open();
    expect(document.querySelector("[data-tool-request]")?.textContent).toContain("C1");
    expect(pre()).toBe(OUTPUT.split("\n").slice(0, 8).join("\n"));
    await click(button("2 more lines"));
    expect(pre()).toBe(OUTPUT);
    const opened: unknown[] = [];
    const spy = spyOn(useTabStore.getState(), "openTab").mockImplementation(((tab: unknown) => { opened.push(tab); return "t"; }) as never);
    try {
      await click(button("Open in tab"));
    } finally {
      spy.mockRestore();
    }
    expect(opened).toEqual([expect.objectContaining({ type: "editor", title: "conversations history output", metadata: expect.objectContaining({ inlineContent: OUTPUT, inlineLanguage: "plaintext" }) })]);
  });

  it("marks a failed call and a call the turn ended without, the failure readable while closed", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={{ ...(mcpResult as object), output: "boom\nmore", isError: true } as never} completed />);
    expect(line().getAttribute("data-tool-status")).toBe("error");
    expect(line().querySelector(".tl-err")!.textContent).toBe("boom");
    expect(line().querySelector(".tl-meta")!.textContent).toBe("Failed");
    await view.rerender(<ToolCard tool={mcpTool} completed />);
    expect(line().getAttribute("data-tool-status")).toBe("stopped");
    expect(line().querySelector(".tl-meta")!.textContent).toBe("Stopped");
  });

  it("keeps what the reader opened when the message is drawn again", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    await open();
    await view.unmount();
    view = await mount(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    expect(document.querySelector("[data-tool-output]")).not.toBeNull();
  });

  it("draws Read as a line too", async () => {
    view = await mount(<ToolCard tool={{ type: "tool_use", tool: "Read", toolUseId: "r1", input: { file_path: "/x/a.ts" } } as never} completed />);
    expect(line().textContent).toContain("Read a.ts");
  });
});
