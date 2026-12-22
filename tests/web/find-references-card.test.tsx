/**
 * `find_references` (ppm/245) gets a card like every PPM tool: a readable name, one line with the symbol, the checkout and
 * the number of uses, and the running, done, failed and stopped states, under Claude's name and Codex's. The answer below
 * is the shape `ppm-server/src/tab_tools/references/mod.rs` writes.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolIcon, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { TAB_TOOLS, ppmToolOn } = await import("../../src/shared/ppm-tools");

const ANSWER = `Invoice.pay in /home/me/nxsys-backend
1 declaration, 9 uses in 4 files (7 calls), 3 uses in 1 test file

Declarations
src/invoice.ts:12  method of Invoice  pay(): void {

Uses outside tests
src/worker.ts:40  call  in run  invoice.pay();

Not seen here: uses through a name in a string, a template, SQL, or a value typed \`any\`.`;
/** How an MCP text answer reaches the chat (`tool_result_output`). */
const blocks = (text: string) => JSON.stringify([{ type: "text", text }]);

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

async function header(tool: string, input: unknown, result?: { output: string; isError?: boolean }, completed = false) {
  view = await mount(
    <ToolCard
      tool={{ type: "tool_use", tool, input, toolUseId: "t1" } as never}
      result={result ? ({ type: "tool_result", output: result.output, isError: result.isError ?? false, toolUseId: "t1" } as never) : undefined}
      completed={completed}
    />,
  );
  const c = view.container;
  return {
    summary: c.querySelector("[data-ppm-tool-summary]")?.textContent ?? null,
    stopped: !!c.querySelector("[data-ppm-tool-stopped]"),
    text: c.textContent ?? "",
  };
}

const ASK = { folder: "/home/me/nxsys-backend/", symbol: "Invoice.pay" };

it("reads the symbol, the checkout and the uses, under Claude's name", async () => {
  const h = await header("mcp__ppm-tabs__find_references", ASK, { output: blocks(ANSWER) });
  expect(h.summary).toBe("Found references Invoice.pay · nxsys-backend · 12 uses, 3 in tests");
});

it("reads the same under Codex's name and wrapped arguments, a Windows folder and no test uses", async () => {
  const h = await header("ppm_tabs:find_references", { server: "ppm_tabs", tool: "find_references", arguments: { folder: "C:\\work\\web", symbol: "useFoo" } },
    { output: "useFoo in C:\\work\\web\n2 declarations, 1 use in 1 file (1 call), 0 uses in 0 test files\n" });
  expect(h.summary).toBe("Found references useFoo · web · 1 use");
});

it("running, failed, stopped and odd answers fall back to a line from the input, never 'undefined'", async () => {
  let h = await header("mcp__ppm-tabs__find_references", ASK);
  expect(h.summary).toBe("Find references Invoice.pay · nxsys-backend");
  await view!.unmount();
  h = await header("mcp__ppm-tabs__find_references", ASK, { output: blocks("TypeScript is not installed in /home/me/nxsys-backend/node_modules."), isError: true });
  expect(h.summary).toBe("Find references Invoice.pay · nxsys-backend");
  expect(h.text).toContain("TypeScript is not installed");
  await view!.unmount();
  h = await header("mcp__ppm-tabs__find_references", {}, undefined, true);
  expect(h.summary).toBe("Find references");
  expect(h.stopped).toBe(true);
  await view!.unmount();
  h = await header("mcp__ppm-tabs__find_references", { folder: 3, symbol: ["x"] }, { output: "something odd" });
  expect(h.summary).toBe("Found references");
  expect(h.text).not.toContain("undefined");
});

it("is a tab tool that stays off until the user turns it on, with a line of its own and the search icon", () => {
  expect(TAB_TOOLS as readonly string[]).toContain("find_references");
  expect(ppmToolOn({}, "find_references")).toBe(false);
  expect(ppmToolOn({ ppm_tools: { find_references: true } }, "find_references")).toBe(true);
  expect(ppmToolHasOwnLine("find_references")).toBe(true);
  for (const name of ["mcp__ppm-tabs__find_references", "ppm_tabs:find_references"]) {
    expect(ppmToolSummary(name, {}, { isError: false })?.label).toBe("Find references");
    expect(ppmToolIcon(name)).toBe("search");
  }
});
