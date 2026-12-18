/**
 * Compact tool rows (ppm/152, Claude Code 2.1.346's new look): MCP, web and Grep calls as
 * one row with their output's first lines; Read, Edit and shell calls keep their own cards
 * (shell calls follow `shellCommandStyle`, ppm/228); the setting brings the old card back.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/tool-row");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
// The store is process-wide under `bun test tests/web`: put back the compact-rows setting the tests below turn off.
const realCompactRows = useSettingsStore.getState().compactToolRows;
afterEach(() => useSettingsStore.setState({ compactToolRows: realCompactRows }));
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

const OUTPUT = ["id,user,text", "1,user1,hello", "2,user2,hi", "3,user1,ok", "4,user2,bye", "5,user1,later", "6,user2,sure"].join("\n");
const mcpTool = { type: "tool_use", tool: "mcp__example-mcp__conversations_history", toolUseId: "tu1", input: { channel: "C1" } } as never;
const mcpResult = { type: "tool_result", toolUseId: "tu1", output: OUTPUT } as never;

describe("<ToolCard> as a row", () => {
  let view: Mounted | null = null;
  beforeEach(() => useSettingsStore.setState({ compactToolRows: true }));
  afterEach(async () => { await view?.unmount(); view = null; });

  it("draws an MCP call as one row with four lines of its output", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    const row = document.querySelector("[data-tool-row]")!;
    expect(row.textContent).toContain("Example-mcp MCP · conversations history");
    expect(row.getAttribute("data-tool-status")).toBe("done");
    expect(document.querySelector("[data-tool-output] pre")!.textContent).toBe(OUTPUT.split("\n").slice(0, 4).join("\n"));
    expect(document.querySelector("[data-tool-request]")).toBeNull();
  });

  it("opens the request, the rest of the output, and a tab with all of it", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    const buttons = () => [...document.querySelectorAll("[data-tool-row] button")];
    await click(buttons().find((b) => b.textContent?.startsWith("Request"))!);
    expect(document.querySelector("[data-tool-request]")?.textContent).toContain("C1");
    await click(buttons().find((b) => b.textContent?.includes("3 more lines"))!);
    expect(document.querySelector("[data-tool-output] pre")!.textContent).toBe(OUTPUT);
    const opened: unknown[] = [];
    const spy = spyOn(useTabStore.getState(), "openTab").mockImplementation(((tab: unknown) => { opened.push(tab); return "t"; }) as never);
    try {
      await click(buttons().find((b) => b.textContent?.includes("Open in tab"))!);
    } finally {
      spy.mockRestore();
    }
    expect(opened).toEqual([expect.objectContaining({ type: "editor", title: "conversations history output", metadata: expect.objectContaining({ inlineContent: OUTPUT, inlineLanguage: "plaintext" }) })]);
  });

  it("marks a failed call and a call the turn ended without", async () => {
    view = await mount(<ToolCard tool={mcpTool} result={{ ...(mcpResult as object), output: "boom", isError: true } as never} completed />);
    expect(document.querySelector("[data-tool-row]")!.getAttribute("data-tool-status")).toBe("error");
    await view.rerender(<ToolCard tool={mcpTool} completed />);
    expect(document.querySelector("[data-tool-row]")!.getAttribute("data-tool-status")).toBe("stopped");
  });

  it("leaves Read on its card, and the setting off brings the card back", async () => {
    view = await mount(<ToolCard tool={{ type: "tool_use", tool: "Read", toolUseId: "r1", input: { file_path: "/x/a.ts" } } as never} completed />);
    expect(document.querySelector("[data-tool-row]")).toBeNull();
    useSettingsStore.setState({ compactToolRows: false });
    await view.rerender(<ToolCard tool={mcpTool} result={mcpResult} completed />);
    expect(document.querySelector("[data-tool-row]")).toBeNull();
  });
});
