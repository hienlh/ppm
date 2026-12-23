/**
 * How a turn's calls are paired with their results and what state each is in (ppm/289): by the
 * call's own id across the messages a turn is split into, never by position, and "Stopped" only
 * from what was recorded.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import type { ChatEvent, ChatMessage } from "../../src/types/chat";

installDom();
afterAll(uninstallDom);
const { InterleavedEvents } = await import("../../src/web/components/chat/message-events");
const { groupEvents, lateResults, liveMessageIds } = await import("../../src/web/lib/chat-run");
const { CLI_INTERRUPT_NOTES, toolStatus } = await import("../../src/web/lib/tool-status");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const use = (id: string, tool = "Grep", input: unknown = { pattern: "x" }) =>
  ({ type: "tool_use", tool, toolUseId: id, input }) as ChatEvent;
const res = (id: string, output = "ok", isError = false) =>
  ({ type: "tool_result", toolUseId: id, output, isError }) as ChatEvent;
const msg = (id: string, role: ChatMessage["role"], events?: ChatEvent[], extra: Partial<ChatMessage> = {}): ChatMessage =>
  ({ id, role, content: "", events, timestamp: "2026-12-23T00:00:00Z", ...extra });
const tools = (items: ReturnType<typeof groupEvents>) => items.flatMap((i) => (i.kind === "tool" ? [i] : []));

describe("pairing a call with its result", () => {
  it("never gives a card another call's result", async () => {
    view = await mount(<InterleavedEvents events={[use("b"), res("a", "LEAKED", true)]} isStreaming={false} />);
    expect(view.container.textContent).not.toContain("LEAKED");
  });

  it("finds a result that arrived in a later message of the same turn", () => {
    const messages = [
      msg("1", "assistant", [use("a")]),
      msg("2", "user"),
      msg("3", "assistant", [res("a", "late"), use("b")]),
    ];
    const late = lateResults(messages);
    expect([...late.keys()]).toEqual(["a"]);
    expect((tools(groupEvents(messages[0]!.events!, late))[0]!.result as { output: string }).output).toBe("late");
    expect(tools(groupEvents(messages[2]!.events!, late))[0]!.result).toBeUndefined();
  });

  it("keeps the older fallbacks: a result with no id, and one the server put on the call", () => {
    const noId = { type: "tool_result", output: "o", isError: false } as ChatEvent;
    expect(tools(groupEvents([use("a"), noId]))[0]!.result).toBe(noId);
    const embedded = { ...use("a"), result: { output: "e", isError: false } } as unknown as ChatEvent;
    expect((tools(groupEvents([embedded]))[0]!.result as { output: string }).output).toBe("e");
  });

  it("says a Read finished when a later edit of the same file did", () => {
    const items = tools(groupEvents([
      use("r", "Read", { file_path: "/a" }), use("e", "Edit", { file_path: "/a" }), res("e"),
    ]));
    expect(items.map((i) => i.impliedDone)).toEqual([true, false]);
  });
});

describe("which messages belong to the turn still running", () => {
  const ids = (messages: ChatMessage[], busy: boolean) => [...liveMessageIds(messages, busy)].sort();

  it("is none once the chat is idle", () => {
    expect(ids([msg("1", "assistant", [use("a")])], false)).toEqual([]);
  });

  it("stops at the message that opened the turn", () => {
    expect(ids([msg("0", "assistant"), msg("1", "user"), msg("2", "assistant")], true)).toEqual(["2"]);
  });

  it("goes back past a message that joined the turn in the middle", () => {
    expect(ids([
      msg("0", "assistant"), msg("1", "user"),
      msg("2", "assistant", [], { splitMidTurn: true }), msg("3", "user"), msg("4", "assistant"),
    ], true)).toEqual(["2", "4"]);
  });

  it("does so after a reload, where the parts share the turn's id", () => {
    expect(ids([
      msg("1", "user", undefined, { turnId: "t1" }),
      msg("2", "assistant", [], { turnId: "t1" }), msg("3", "user", undefined, { turnId: "t1" }),
      msg("4", "assistant", [], { turnId: "t1" }),
    ], true)).toEqual(["2", "4"]);
  });
});

describe("a call's state", () => {
  const call = (over: Partial<Parameters<typeof toolStatus>[0]>) => toolStatus({ tool: use("a"), running: false, ...over });

  it("reads it from the record", () => {
    expect(call({ running: true })).toBe("running");
    expect(call({ result: res("a") })).toBe("done");
    expect(call({ result: res("a", "boom", true) })).toBe("error");
    expect(call({})).toBe("stopped");
    expect(call({ impliedDone: true })).toBe("done");
    expect(call({ answered: true })).toBe("done");
    expect(call({ bgStatus: "stopped", result: res("a") })).toBe("stopped");
    expect(call({ bgStatus: "failed" })).toBe("error");
  });

  it("says Stopped for a command the CLI records as killed by its shutdown", () => {
    // What ppm-rs' Stop leaves in the transcript (CLI 2.1.354).
    const note = "This command was cut off: it was killed while Claude Code was shutting down, so any exit code comes from the kill.";
    expect(call({ result: res("a", `Exit code 137\nstill running\n\n${note}`, true) })).toBe("stopped");
    // A command that only prints those words failed on its own.
    expect(call({ result: res("a", `Exit code 1\ngrep: ${note}`, true) })).toBe("error");
  });

  it("says Stopped for the CLI's own interrupt notes, not for a refusal", () => {
    for (const note of CLI_INTERRUPT_NOTES) {
      const status = call({ result: res("a", note, true) });
      if (note.startsWith("[Tool call result not in this copy")) expect(status).toBe("no-result");
      else if (note.startsWith("The user doesn't want")) expect(status).toBe("error");
      else expect(status).toBe("stopped");
    }
  });

  it("lists the same notes as the server", () => {
    const rust = readFileSync(join(import.meta.dir, "../../ppm-server/src/chat/claude_messages.rs"), "utf8");
    const block = rust.slice(rust.indexOf("const INTERRUPTS"), rust.indexOf("\n];", rust.indexOf("const INTERRUPTS")));
    const notes = [...block.matchAll(/^    "((?:[^"\\]|\\.)*)",$/gm)].map((m) => JSON.parse('"' + m[1] + '"'));
    expect([...CLI_INTERRUPT_NOTES]).toEqual(notes);
  });

  it("does not call a Codex item Stopped for having no result: it is only listed once it ran", () => {
    const item = use("w1", "webSearch", { type: "webSearch", id: "w1", query: "q" });
    expect(call({ tool: item })).toBe("done");
    expect(call({ tool: use("w2", "webSearch", { type: "webSearch", id: "w2", status: "failed" }) })).toBe("error");
    expect(call({ tool: use("w3", "webSearch", { type: "webSearch", id: "w3", status: "inProgress" }) })).toBe("stopped");
  });
});
