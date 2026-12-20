/**
 * `usage_breakdown` gets a card like every PPM tool: a readable name, one line read from the call and its answer, and the
 * running, done, failed and stopped states, under Claude's name and Codex's. The answer below is the shape
 * `ppm-server/src/usage_breakdown/` writes.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolIcon, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { TAB_TOOLS, ppmToolOn } = await import("../../src/shared/ppm-tools");

const ANSWER = JSON.stringify({
  estimate: true,
  group_by: "chat",
  window: { hours: 48 },
  total: { sessions: 94, weighted: 3577391069 },
  groups: [
    { rank: 1, key: "213a63e0", label: "Work status summary from chat and issue trackers", share_pct: 15.9, session_id: "213a63e0" },
    { rank: 2, key: "7f12d5c2", label: "QL PPM", share_pct: 9.9 },
  ],
  other: null,
});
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

it("reads the grouping, the window and the top group with its share, under Claude's name", async () => {
  const h = await header("mcp__ppm-tabs__usage_breakdown", { group_by: "chat", hours: 48 }, { output: blocks(ANSWER) });
  expect(h.summary).toBe("Checked token use by chat · 48 h · top chat: Work status summary from chat and issue…, 15.9%");
});

it("reads the same under Codex's name and wrapped arguments, and defaults the grouping to project", async () => {
  const answer = JSON.stringify({ groups: [{ label: "ppm", share_pct: 50.1 }] });
  const h = await header("ppm_tabs:usage_breakdown", { server: "ppm_tabs", tool: "usage_breakdown", arguments: {} }, { output: answer });
  expect(h.summary).toBe("Checked token use by project · top project: ppm, 50.1%");
});

it("says when a stale answer was measured, in the viewer's own clock, and says nothing for a fresh one", async () => {
  const at = "2026-12-20T01:07:00Z";
  const d = new Date(at);
  const hhmm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  const stale = JSON.stringify({ groups: [{ label: "ppm", share_pct: 50.1 }], scan: { stale: true, measured_at: at } });
  let h = await header("mcp__ppm-tabs__usage_breakdown", { group_by: "project" }, { output: stale });
  expect(h.summary).toBe(`Checked token use by project · top project: ppm, 50.1% · stale, measured at ${hhmm}`);
  await view!.unmount();
  h = await header("mcp__ppm-tabs__usage_breakdown", {}, { output: JSON.stringify({ groups: [], scan: { stale: true } }) });
  expect(h.summary).toBe("Checked token use by project · stale");
  await view!.unmount();
  h = await header("mcp__ppm-tabs__usage_breakdown", {}, { output: JSON.stringify({ groups: [], scan: { stale: false, measured_at: at } }) });
  expect(h.summary).toBe("Checked token use by project");
});

it("running, failed, stopped and odd answers fall back to a line from the input, never 'undefined'", async () => {
  let h = await header("mcp__ppm-tabs__usage_breakdown", { group_by: "account", hours: 24 });
  expect(h.summary).toBe("Check token use by account · 24 h");
  await view!.unmount();
  h = await header("mcp__ppm-tabs__usage_breakdown", { group_by: "weekday" }, {
    output: blocks("`group_by` must be one of project, chat, model, account."), isError: true,
  });
  expect(h.summary).toBe("Check token use by project");
  expect(h.text).toContain("must be one of");
  await view!.unmount();
  h = await header("mcp__ppm-tabs__usage_breakdown", {}, undefined, true);
  expect(h.summary).toBe("Check token use by project");
  expect(h.stopped).toBe(true);
  await view!.unmount();
  for (const odd of ["something odd", JSON.stringify({ groups: [] }), JSON.stringify({ groups: [{ share_pct: 3 }] }), JSON.stringify({ groups: [null] })]) {
    h = await header("mcp__ppm-tabs__usage_breakdown", { group_by: "model" }, { output: odd });
    expect(h.summary).toBe("Checked token use by model");
    expect(h.text).not.toContain("undefined");
    await view!.unmount();
  }
});

it("is a tab tool every chat gets, on unless switched off, with a line of its own and the journal icon", () => {
  expect(TAB_TOOLS as readonly string[]).toContain("usage_breakdown");
  expect(ppmToolOn({}, "usage_breakdown")).toBe(true);
  expect(ppmToolOn({ ppm_tools: { usage_breakdown: false } }, "usage_breakdown")).toBe(false);
  expect(ppmToolHasOwnLine("usage_breakdown")).toBe(true);
  for (const name of ["mcp__ppm-tabs__usage_breakdown", "ppm_tabs:usage_breakdown"]) {
    expect(ppmToolSummary(name, {}, { isError: false })?.label).toBe("Check token use");
    expect(ppmToolIcon(name)).toBe("journal");
  }
});
