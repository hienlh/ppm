/**
 * `list_tabs` / `close_tabs` get a card like every PPM tool (ppm/64): a readable name, one line read
 * from the call and its answer, and the running, done, failed and stopped states, under Claude's
 * name and Codex's. The answers below are what `ppm-server/src/tab_tools/tabs.rs` writes.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { TAB_TOOLS } = await import("../../src/shared/ppm-tools");

const CLOSED = JSON.stringify({
  summary: "Closed 5 tabs, skipped 1.",
  results: [
    ...["a", "b", "c", "d", "e"].map((tabId) => ({ tabId, outcome: "closed", devices: ["tab-1"] })),
    { tabId: "f", outcome: "skipped", reason: "A command is running in this terminal.", device: "tab-1" },
  ],
}, null, 2);
const LISTED = JSON.stringify({
  summary: "3 tabs open on 2 devices.",
  devices: [
    { device: "tab-1", label: "Chrome on Linux", layout: "desktop", tabs: [{ id: "a" }, { id: "b" }] },
    { device: "tab-2", label: "Chrome on Android", layout: "phone", tabs: [{ id: "c" }] },
  ],
}, null, 2);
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

it("close_tabs reads its outcome once answered, under Claude's name", async () => {
  const h = await header("mcp__ppm-tabs__close_tabs", { tabIds: ["a", "b", "c", "d", "e", "f"] }, { output: blocks(CLOSED) });
  expect(h.summary).toBe("Close tabs Closed 5 tabs, skipped 1");
});

it("list_tabs reads how many tabs on how many devices, under Codex's name and arguments", async () => {
  const h = await header("ppm_tabs:list_tabs", { server: "ppm_tabs", tool: "list_tabs", arguments: {} }, { output: LISTED });
  expect(h.summary).toBe("Listed tabs 3 tabs on 2 devices");
});

it("running, failed and stopped calls fall back to a line from the input, never 'undefined'", async () => {
  let h = await header("mcp__ppm-tabs__close_tabs", { tabIds: ["a", "b", "c"], device: "tab-2" });
  expect(h.summary).toBe("Close tabs 3 tabs on tab-2");
  await view!.unmount();
  h = await header("ppm_tabs:close_tabs", { server: "ppm_tabs", tool: "close_tabs", arguments: { tabIds: ["a"] } }, {
    output: blocks("No PPM window has this chat open, so there are no tabs to read or close. Ask the user to open the chat in PPM."), isError: true,
  });
  expect(h.summary).toBe("Close tabs 1 tab");
  expect(h.text).toContain("No PPM window has this chat open");
  await view!.unmount();
  h = await header("mcp__ppm-tabs__list_tabs", {}, undefined, true);
  expect(h.summary).toBe("List tabs");
  expect(h.stopped).toBe(true);
  await view!.unmount();
  h = await header("mcp__ppm-tabs__list_tabs", { device: "tab-1" }, { output: "something odd" });
  expect(h.summary).toBe("Listed tabs on tab-1");
  expect(h.text).not.toContain("undefined");
});

it("every tool of the tab server that has no card of its own has a line", () => {
  // The tab server's tools with their own cards (`tab-tool-card.tsx`, `device-tool-card.tsx`) are routed before the PPM line.
  const ownCards = new Set(["open_file", "open_preview", "open_url", "open_branch_review", "read_terminal", "run_in_terminal"]);
  for (const tool of ["list_tabs", "close_tabs"]) {
    expect(TAB_TOOLS as readonly string[]).toContain(tool);
    expect(ppmToolHasOwnLine(tool)).toBe(true);
    expect(ownCards.has(tool)).toBe(false);
    for (const name of [`mcp__ppm-tabs__${tool}`, `ppm_tabs:${tool}`]) {
      expect(ppmToolSummary(name, {}, { isError: false })?.label).toMatch(/tabs$/);
    }
  }
});
