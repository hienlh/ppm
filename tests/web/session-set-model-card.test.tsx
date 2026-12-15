/**
 * `session_set_model` gets a card like every PPM tool: a readable name, one line read from the call and its answer (the
 * chat, and its model and effort as they were and as they are), the running, done, failed and stopped states, and a
 * button to open the chat it changed, under Claude's name and Codex's. The answers below are what
 * `ppm-server/src/collab/set_model.rs` writes. It is also the coverage check for the tool: the server lists it, the
 * Settings → Tools switch exists, and it has a line of its own, so it never shows as a raw `mcp__ppm-sessions__…` name.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { ppmToolHasOwnLine, ppmToolIcon, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { PPM_TOOLS } = await import("../../src/shared/ppm-tools");
const { SESSION_SERVER_TOOLS } = await import("../../src/shared/session-collab");

const changed = (over: Record<string, unknown> = {}) => JSON.stringify({
  ok: true, session_id: "chat-1", provider: "claude", title: "Worker", project: "demo", changed: true,
  from: { model: "claude-opus-5-5", effort: "high" }, to: { model: "claude-sonnet-5-5", effort: "low" },
  takes_effect: "now", undo: { model: "claude-opus-5-5", effort: "high" }, message: "ok", ...over,
}, null, 2);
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

it("is a tool the server lists, the Settings switch knows and the session tool names carry, with a line of its own", () => {
  const served = (JSON.parse(readFileSync("ppm-server/src/collab/tools.json", "utf8")) as Array<{ name: string }>).map((t) => t.name);
  expect(served).toContain("session_set_model");
  expect(PPM_TOOLS as readonly string[]).toContain("session_set_model");
  expect(SESSION_SERVER_TOOLS as readonly string[]).toContain("session_set_model");
  expect(ppmToolHasOwnLine("session_set_model")).toBe(true);
  expect(ppmToolIcon("mcp__ppm-sessions__session_set_model")).toBe("mode");
});

it("reads the chat and its model and effort before and after, under Claude's name", async () => {
  const h = await header("mcp__ppm-sessions__session_set_model", { session_id: "chat-1", model: "claude-sonnet-5-5" }, { output: blocks(changed()) });
  expect(h.summary).toContain("Changed chat model");
  expect(h.summary).toContain("Worker");
  expect(h.summary).toContain("Opus 5.5 · High → Sonnet 5.5 · Low");
  expect(h.text).not.toContain("undefined");
});

it("says a running chat takes it next turn, under Codex's name and arguments", async () => {
  const h = await header(
    "ppm_sessions:session_set_model",
    { server: "ppm_sessions", tool: "session_set_model", arguments: { session_id: "chat-1", model: "claude-sonnet-5-5" } },
    { output: changed({ takes_effect: "next_turn" }) },
  );
  expect(h.summary).toContain("Changed chat model");
  expect(h.text).toContain("next turn");
});

it("offers to open the chat it changed", () => {
  const s = ppmToolSummary("mcp__ppm-sessions__session_set_model", { session_id: "chat-1", model: "m" }, { output: blocks(changed()), isError: false });
  expect(s?.session).toEqual({ sessionId: "chat-1", providerId: "claude" });
});

it("an unchanged chat says so", () => {
  const out = changed({ changed: false, from: undefined, to: undefined, model: "claude-sonnet-5-5", effort: "low" });
  const s = ppmToolSummary("mcp__ppm-sessions__session_set_model", { session_id: "chat-1", model: "claude-sonnet-5-5", effort: "low" }, { output: blocks(out), isError: false });
  expect(s?.label).toBe("Chat model unchanged");
  expect(s?.detail).toContain("already Sonnet 5.5 · Low");
});

it("running, refused and stopped calls fall back to a line from the input, never 'undefined'", async () => {
  let h = await header("mcp__ppm-sessions__session_set_model", { session_id: "chat-1", model: "claude-sonnet-5-5", effort: "low" });
  expect(h.summary).toContain("Change chat model");
  expect(h.summary).toContain("→ Sonnet 5.5 · Low");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__session_set_model", { session_id: "chat-1", model: "gpt-6.1-sol" }, {
    output: blocks(JSON.stringify({ ok: false, session_id: "chat-1", provider: "claude", title: "Worker", refused: "model", message: "\"gpt-6.1-sol\" is not a Claude model this chat can use." })),
    isError: true,
  });
  expect(h.summary).toContain("Change chat model");
  expect(h.summary).toContain("refused");
  expect(h.text).toContain("not a Claude model");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__session_set_model", { session_id: "chat-1" }, undefined, true);
  expect(h.stopped).toBe(true);
  expect(h.text).not.toContain("undefined");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__session_set_model", {}, { output: "something odd" });
  expect(h.summary).toContain("Changed chat model");
  expect(h.text).not.toContain("undefined");
});
