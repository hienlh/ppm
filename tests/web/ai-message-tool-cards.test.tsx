/**
 * `message_assistant` and `message_manager` get a card like every PPM tool: a readable name, one line
 * read from the call and its answer, the running, done, failed and stopped states, and a button to open
 * the chat or task the call named, under Claude's name and Codex's. The answers below are what
 * `ppm-server/src/ai_messages` and `collab/message_manager.rs` write. `ai_messages_read` (the Assistant's
 * own server) is named only. This is also the coverage check: the server lists both tools and each has a line.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolIcon, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");

const blocks = (text: string) => JSON.stringify([{ type: "text", text }]);
const json = (v: unknown) => JSON.stringify(v);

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

it("both tools are served, have a line of their own and a chip; the Assistant's read tool is named only", () => {
  const served = (JSON.parse(readFileSync("ppm-server/src/collab/tools.json", "utf8")) as Array<{ name: string }>).map((t) => t.name);
  expect(served).toContain("message_assistant");
  expect(served).toContain("message_manager");
  expect(ppmToolHasOwnLine("message_assistant")).toBe(true);
  expect(ppmToolHasOwnLine("message_manager")).toBe(true);
  expect(ppmToolIcon("mcp__ppm-sessions__message_assistant")).toBe("report");
  const read = JSON.parse(readFileSync("ppm-server/src/ai_messages/read-tool.json", "utf8")) as { name: string };
  expect(read.name).toBe("ai_messages_read");
  expect(ppmToolSummary("mcp__ppm-assistant__ai_messages_read", {}, { isError: false })?.label).toBe("AI messages read");
  expect(ppmToolSummary("ppm_assistant:ai_messages_read", {}, { isError: false })?.label).toBe("AI messages read");
});

it("message_assistant: first line and 'queued' under Claude's name", async () => {
  const out = blocks(json({ state: "queued", id: "m-1", wakes: "soon: in a minute" }));
  const h = await header("mcp__ppm-sessions__message_assistant", { text: "Build is green.\nMore detail here." }, { output: out });
  expect(h.summary).toContain("Message to the Assistant");
  expect(h.summary).toContain("Build is green.");
  expect(h.summary).toContain("queued");
  expect(h.summary).not.toContain("More detail");
  expect(h.text).not.toContain("undefined");
});

it("message_assistant: duplicate, and refused with its reason, under Codex's name and arguments", async () => {
  const input = { server: "ppm_sessions", tool: "message_assistant", arguments: { text: "Ping", urgent: true } };
  let h = await header("ppm_sessions:message_assistant", input, { output: json({ state: "duplicate", id: "m-1", note: "same text" }) });
  expect(h.summary).toContain("Ping");
  expect(h.summary).toContain("already sent");
  expect(h.summary).toContain("urgent");
  await view!.unmount();
  h = await header("ppm_sessions:message_assistant", input, { output: blocks(json({ state: "refused", reason: "too many messages" })), isError: true });
  expect(h.summary).toContain("refused: too many messages");
  expect(h.text).not.toContain("undefined");
});

it("message_assistant: a plain-text error is a refusal; running, stopped and odd output never say 'undefined'", async () => {
  let h = await header("mcp__ppm-sessions__message_assistant", { text: "Hello" }, {
    output: "Only a project's manager chat can report to PPM Assistant.", isError: true,
  });
  expect(h.summary).toContain("refused: Only a project's manager chat");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__message_assistant", { text: "Hello" });
  expect(h.summary).toContain("Hello");
  expect(h.summary).not.toContain("queued");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__message_assistant", { text: "Hello" }, undefined, true);
  expect(h.stopped).toBe(true);
  expect(h.text).not.toContain("undefined");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__message_assistant", {}, { output: "something odd" });
  expect(h.summary).toContain("Message to the Assistant");
  expect(h.text).not.toContain("undefined");
});

it("message_assistant: offers to open the chat or task it was about", () => {
  const s = ppmToolSummary("mcp__ppm-sessions__message_assistant", { text: "x", about: { chat: "chat-9", task: "ppm/12" } }, { output: json({ state: "queued", id: "m" }), isError: false });
  expect(s?.session).toEqual({ sessionId: "chat-9" });
  expect(s?.task).toBe("ppm/12");
});

it("message_manager: names the project's manager and says delivered, with the manager's chat to open", async () => {
  const target = { project: "Nxsys", sessionId: "mgr-1", title: "QL Nxsys" };
  const h = await header("mcp__ppm-sessions__message_manager", { project: "Nxsys", text: "Need the API key rotated" }, {
    output: blocks(json({ state: "started", id: "m-2", target })),
  });
  expect(h.summary).toContain("Message to Nxsys's manager");
  expect(h.summary).toContain("Need the API key rotated");
  expect(h.summary).toContain("delivered");
  const s = ppmToolSummary("mcp__ppm-sessions__message_manager", { project: "Nxsys", text: "x" }, { output: json({ state: "queued", id: "m", target }), isError: false });
  expect(s?.session).toEqual({ sessionId: "mgr-1", project: "Nxsys" });
});

it("message_manager: duplicate, refused, Codex name, and odd output", async () => {
  const input = { server: "ppm_sessions", tool: "message_manager", arguments: { project: "Nxsys", text: "Again" } };
  let h = await header("ppm_sessions:message_manager", input, { output: json({ state: "duplicate", id: "m", target: { project: "Nxsys", sessionId: "mgr-1", title: "QL" } }) });
  expect(h.summary).toContain("Message to Nxsys's manager");
  expect(h.summary).toContain("already sent");
  await view!.unmount();
  h = await header("ppm_sessions:message_manager", input, { output: json({ state: "refused", reason: "pair paused" }), isError: true });
  expect(h.summary).toContain("refused: pair paused");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__message_manager", { project: "Nxsys", text: "Hi" }, { output: "garbled {" });
  expect(h.summary).toContain("Hi");
  expect(h.text).not.toContain("undefined");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__message_manager", {}, undefined, true);
  expect(h.stopped).toBe(true);
  expect(h.summary).toContain("Message to a manager");
  expect(h.text).not.toContain("undefined");
});
