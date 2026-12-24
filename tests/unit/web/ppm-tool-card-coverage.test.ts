/**
 * Every MCP tool PPM serves to a chat has a card in the chat (CLAUDE.md "Every PPM tool gets a card"),
 * drawn by the one-line tool frame: a card of its own, or the ordinary line with a readable name and a
 * line read from its input and output, in the running, done, failed and stopped states, under Claude's
 * name (`mcp__<server>__<tool>`) and Codex's (`<server>:<tool>`, arguments wrapped as
 * `{ server, tool, arguments }`), and never "undefined".
 *
 * The tools come from the lists the Rust server pre-approves for its chats (`ppm-server/src/chat/allowed_tools.rs`),
 * so a tool added there is checked here without anyone remembering to list it. A tool of the PPM Assistant's own
 * server only needs a readable name. `ppm-specs` (Spec mode's steps, `CLAUDE_SPEC_TOOLS`) is checked too, so a new
 * Spec mode step without a line fails here. `ppm-ext` (extensions' own tools) is left out.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { createElement } from "react";
import { installDom, mount, uninstallDom, type Mounted } from "../../web/helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../../src/web/components/chat/tool-cards");
const { PPM_TOOLS_NAMED_ONLY, ppmToolHasOwnLine, ppmToolName, ppmToolSummary } = await import("../../../src/web/lib/ppm-tool-call");
const { sessionCollabToolOf } = await import("../../../src/web/lib/session-collab-tool-call");
const { deviceToolOf, tabToolCall } = await import("../../../src/web/lib/tab-tool-call");
const { vaultToolOf } = await import("../../../src/web/lib/vault-tool-call");
const { dbToolOf } = await import("../../../src/web/lib/db-tool-call");

const SOURCE = readFileSync(new URL("../../../ppm-server/src/chat/allowed_tools.rs", import.meta.url), "utf8");
const SERVERS = ["sessions", "tabs", "db", "design", "assistant", "specs"] as const;
const TOOLS = [...new Set([...SOURCE.matchAll(/"mcp__ppm-([a-z]+)__([a-z0-9_]+)"/g)].map((m) => `${m[1]}/${m[2]}`))]
  .map((key) => { const [server, tool] = key.split("/") as [string, string]; return { server, tool }; })
  // `_spoof` and the like are fixtures of the Rust tests, not tools.
  .filter((t) => (SERVERS as readonly string[]).includes(t.server) && !t.tool.startsWith("_"));

const names = (server: string, tool: string) => [`mcp__ppm-${server}__${tool}`, `ppm_${server}:${tool}`];
const inputFor = (name: string, server: string, tool: string, args: Record<string, unknown>) =>
  name.startsWith("mcp__") ? args : { server: `ppm_${server}`, tool, arguments: args };

const FIX = "Add its line to src/web/lib/ppm-tool-summaries-tasks.ts or ppm-tool-summaries-sessions.ts (ppm-specs: ppm-tool-summaries-specs.ts) "
  + "(or give it a card of its own, routed in src/web/components/chat/tool-cards.tsx); if a readable name is "
  + "really enough, list it with the reason in PPM_TOOLS_NAMED_ONLY in src/web/lib/ppm-tool-call.ts.";

/** A card of its own: routed before the ordinary line in `ToolCard`. */
const ownCard = (name: string) =>
  !!(sessionCollabToolOf(name) || tabToolCall(name, { path: "a" }) || deviceToolOf(name) || vaultToolOf(name) || dbToolOf(name));

it("reads the Rust server's tool lists", () => {
  for (const server of ["sessions", "tabs", "db"]) expect(TOOLS.some((t) => t.server === server)).toBe(true);
  expect(TOOLS.some((t) => t.tool === "overnight_propose")).toBe(true);
  expect(TOOLS.some((t) => t.tool === "find_references")).toBe(true);
  expect(TOOLS.filter((t) => t.server === "specs").length, "the ten Spec mode steps").toBeGreaterThanOrEqual(10);
});

describe("every PPM tool has a readable name and a line of its own", () => {
  for (const { server, tool } of TOOLS) {
    for (const name of names(server, tool)) {
      it(name, () => {
        if (ownCard(name)) return;
        expect(ppmToolName(name), `${name} is not read as a PPM tool name (SERVERS in ppm-tool-call.ts)`).not.toBeNull();
        const label = ppmToolSummary(name, {}, { isError: false })?.label ?? "";
        expect(label.trim() && !/__|:|_/.test(label) && label !== tool, `${name} shows no readable name (got ${JSON.stringify(label)}). ${FIX}`).toBeTruthy();
        if (server === "assistant" || tool in PPM_TOOLS_NAMED_ONLY) return;
        expect(ppmToolHasOwnLine(tool), `${name} shows only its humanized name "${label}". ${FIX}`).toBe(true);
      });
    }
  }
});

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

type State = "running" | "done" | "failed" | "stopped";
const EXPECTED: Record<State, string[]> = { running: ["running"], done: ["done"], failed: ["error"], stopped: ["stopped", "no-result"] };

async function draw(name: string, input: unknown, state: State) {
  const result = state === "done" ? { output: JSON.stringify([{ type: "text", text: "{}" }]), isError: false }
    : state === "failed" ? { output: "Error: the server refused it", isError: true }
      : undefined;
  view = await mount(createElement(ToolCard, {
    tool: { type: "tool_use", tool: name, input, toolUseId: "t1" } as never,
    result: result ? ({ type: "tool_result", toolUseId: "t1", ...result } as never) : undefined,
    completed: state !== "running",
  }));
  return view.container;
}

describe("the frame draws every PPM tool in each state, under both names", () => {
  for (const { server, tool } of TOOLS.filter((t) => t.server !== "assistant")) {
    for (const name of names(server, tool)) {
      it(name, async () => {
        for (const state of ["running", "done", "failed", "stopped"] as State[]) {
          // An odd input (a number where text goes) must still give a line, not "undefined".
          const c = await draw(name, inputFor(name, server, tool, { id: 7, title: 3, sessionId: "s-1" }), state);
          const text = c.textContent ?? "";
          expect(text.length, `${name} ${state}: nothing drawn`).toBeGreaterThan(0);
          expect(text, `${name} ${state}`).not.toContain("undefined");
          expect(text, `${name} ${state}: raw tool name shown`).not.toContain(name);
          const line = c.querySelector("[data-tool-status]");
          if (line) expect(EXPECTED[state], `${name} ${state}`).toContain(line.getAttribute("data-tool-status")!);
          await view!.unmount();
          view = null;
        }
      });
    }
  }
});
