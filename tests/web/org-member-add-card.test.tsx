/**
 * `org_member_add` gets a card like every PPM tool: a readable name, one line read from the call and
 * its answer (the agent's title and whom it reports to, and where its starting rules stand), the
 * running, done, failed and stopped states, and a button to open the chat it made an agent, under
 * Claude's name and Codex's. The answers below are what `ppm-server/src/collab/org_member_add.rs` writes.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { ORG_SESSION_TOOLS } = await import("../../src/shared/org-tools");

const answer = (rules: string) => JSON.stringify({
  added: true,
  agent: { session: "chat-1", title: "Slack manager", project: "nxsys", reportsTo: "The project's manager chat", department: null, rules },
  note: "The chat is now an agent.",
}, null, 1);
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

it("is one of the org tools and has a line of its own", () => {
  expect(ORG_SESSION_TOOLS as readonly string[]).toContain("org_member_add");
  expect(ppmToolHasOwnLine("org_member_add")).toBe(true);
});

it("reads the new agent and whom it reports to once answered, under Claude's name", async () => {
  const h = await header("mcp__ppm-sessions__org_member_add", { session: "chat-1", title: "Slack manager" }, { output: blocks(answer("saved")) });
  expect(h.summary).toContain("Made a chat an agent");
  expect(h.summary).toContain("“Slack manager”");
  expect(h.summary).toContain("reports to The project's manager chat");
  expect(h.summary).not.toContain("rules");
});

it("says when the starting rules wait for the user, under Codex's name and arguments", async () => {
  const h = await header(
    "ppm_sessions:org_member_add",
    { server: "ppm_sessions", tool: "org_member_add", arguments: { session: "chat-1", title: "Slack manager", rules: "- x" } },
    { output: answer("waiting_for_user") },
  );
  expect(h.summary).toContain("Made a chat an agent");
  expect(h.summary).toContain("rules wait for the user");
});

it("offers to open the chat it made an agent", () => {
  const s = ppmToolSummary("mcp__ppm-sessions__org_member_add", { session: "chat-1", title: "X" }, { output: blocks(answer("none")), isError: false });
  expect(s?.session).toEqual({ sessionId: "chat-1" });
});

it("running, refused and stopped calls fall back to a line from the input, never 'undefined'", async () => {
  let h = await header("mcp__ppm-sessions__org_member_add", { session: "chat-1", title: "Slack manager" });
  expect(h.summary).toContain("Make a chat an agent");
  expect(h.summary).toContain("“Slack manager”");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__org_member_add", { session: "chat-1", title: "X" }, {
    output: blocks("Only the project's manager chat, the PPM Assistant or the chat that opened it may make it an agent."), isError: true,
  });
  expect(h.summary).toContain("Make a chat an agent");
  expect(h.text).toContain("Only the project's manager chat");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__org_member_add", { session: "chat-1" }, undefined, true);
  expect(h.stopped).toBe(true);
  expect(h.text).not.toContain("undefined");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__org_member_add", {}, { output: "something odd" });
  expect(h.summary).toContain("Made a chat an agent");
  expect(h.text).not.toContain("undefined");
});
