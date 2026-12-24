// Ported from f53d8e13f: these are the old look's tests, now run against the "Claude Code" look (ppm/313).
/**
 * ppm/175: a compact tool row's output has a default size and an Expand control, and an MCP tool's
 * block array reads as its text. Before, one long line (a JSON string) was a single "line" for the
 * preview, so the box grew with the output, showed `\n` as two characters, and offered no Expand.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/tool-row");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");
const realShellStyle = useSettingsStore.getState().shellCommandStyle;
const realViewMode = useChatViewMode.getState().mode;

const tool = { type: "tool_use", tool: "mcp__slack__conversations_replies", toolUseId: "t1", input: { channel_id: "C1" } } as never;
const result = (output: string) => ({ type: "tool_result", toolUseId: "t1", output }) as never;

const CSV = ["MsgID,UserID,Text", ...Array.from({ length: 30 }, (_, i) => `${i},U${i},message number ${i} ${"x".repeat(40)}`)].join("\n");
const BLOCKS = JSON.stringify([{ type: "text", text: CSV }]);

describe("textBlocksOf", () => {
  it("joins text blocks with real line breaks", () => {
    expect(lib.textBlocksOf(JSON.stringify([{ type: "text", text: "a\nb" }, { type: "text", text: "c" }]))).toBe("a\nb\n\nc");
  });
  it("leaves anything else alone", () => {
    expect(lib.textBlocksOf("plain text")).toBeNull();
    expect(lib.textBlocksOf("[1,2,3]")).toBeNull();
    expect(lib.textBlocksOf("[]")).toBeNull();
    expect(lib.textBlocksOf("[not json")).toBeNull();
    expect(lib.textBlocksOf(JSON.stringify([{ type: "text", text: "a" }, { type: "image", data: "x" }]))).toBeNull();
  });
});

describe("a tool row's output size", () => {
  let view: Mounted | null = null;
  // Verbose mode opens every block; a file that ran before this one must not decide that for us.
  beforeEach(() => {
    useSettingsStore.setState({ shellCommandStyle: "terminal" });
    useChatViewMode.setState({ mode: "normal" });
  });
  afterEach(async () => {
    await view?.unmount();
    view = null;
    useSettingsStore.setState({ shellCommandStyle: realShellStyle });
    useChatViewMode.setState({ mode: realViewMode });
  });

  const pre =() => document.querySelector("[data-tool-output] pre") as HTMLElement;
  const button = (label: RegExp) => [...document.querySelectorAll("[data-tool-output] button")].find((b) => label.test(b.textContent ?? "")) ?? null;

  it("shows blocks as text, not as JSON with literal \\n", async () => {
    view = await mount(<ToolCard tool={tool} result={result(BLOCKS)} completed />);
    expect(pre().textContent).not.toContain('"type"');
    expect(pre().textContent).not.toContain("\\n");
    expect(pre().textContent!.startsWith("MsgID,UserID,Text\n0,U0")).toBe(true);
  });

  it("folds a long output to a default size and Expand shows all of it", async () => {
    view = await mount(<ToolCard tool={tool} result={result(BLOCKS)} completed />);
    expect(pre().textContent!.length).toBeLessThanOrEqual(lib.PREVIEW_CHARS.desktop + 1);
    expect(pre().className).not.toContain("max-h-80");
    await click(button(/more lines/));
    expect(pre().textContent).toBe(CSV);
    expect(pre().className).toContain("max-h-80");
    await click(button(/Show less/));
    expect(pre().textContent!.length).toBeLessThanOrEqual(lib.PREVIEW_CHARS.desktop + 1);
  });

  it("folds one very long line too, and says how many characters it holds", async () => {
    const line = "y".repeat(5000);
    view = await mount(<ToolCard tool={tool} result={result(line)} completed />);
    expect(pre().textContent!.length).toBeLessThanOrEqual(lib.PREVIEW_CHARS.desktop + 1);
    const expand = button(/Show all/)!;
    expect(expand.textContent).toContain("5,000 characters");
    await click(expand);
    expect(pre().textContent).toBe(line);
  });

  it("keeps a short output as it is, with no Expand", async () => {
    view = await mount(<ToolCard tool={tool} result={result("one\ntwo")} completed />);
    expect(pre().textContent).toBe("one\ntwo");
    expect(button(/more lines|Show all|Show less/)).toBeNull();
  });

  it("brings the raw JSON back on request", async () => {
    view = await mount(<ToolCard tool={tool} result={result(BLOCKS)} completed />);
    await click(button(/Show raw/));
    expect(pre().textContent).toContain('"type":"text"');
    await click(button(/Show text/));
    expect(pre().textContent).not.toContain('"type"');
  });
});
