/**
 * The line of the session tools that replace the `ppm` commands a chat's shell can no longer run, read from what
 * `ppm-server/src/collab/cli_tools.rs` (and its ext, worktree and session-control modules) answer: real answers, a
 * refusal and odd input, under Claude's name and Codex's.
 */
import { describe, expect, it } from "bun:test";
import { ppmToolHasOwnLine, ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";
import { CLI_TOOL_NAMES } from "../../../src/web/lib/ppm-tool-summaries-cli-tools";
import {
  CLI_REPLACEMENT_TOOLS, SESSION_COLLAB_APPROVAL, SESSION_SERVER_TOOLS, sessionCollabAnswersFor, sessionCollabApprovalInput,
} from "../../../src/shared/session-collab";

const line = (name: string, input: unknown, output?: string, isError = false) => {
  const s = ppmToolSummary(name, input, { output, isError })!;
  return `${s.label}${s.detail ? ` · ${s.detail}` : ""}${s.badge ? ` [${s.badge}]` : ""}`;
};
const linkOf = (name: string, input: unknown, output?: string, isError = false) => ppmToolSummary(name, input, { output, isError })!.session;
/** The MCP result as the chat event carries it. */
const out = (value: unknown) => JSON.stringify([{ type: "text", text: typeof value === "string" ? value : JSON.stringify(value, null, 2) }]);
const said = (text: string) => out(text);
const codex = (tool: string, args: Record<string, unknown>) => ({ server: "ppm_sessions", tool, arguments: args });

const SAID_NO = "The user said no, so nothing was done. Do not ask again in this turn.";

describe("extension tool lines", () => {
  it("ext_list counts what is installed and enabled", () => {
    const answer = { extensions: [
      { id: "ppm.git-graph", displayName: "Git Graph", version: "1.0.0", enabled: true, activated: true, commands: [] },
      { id: "demo.hello", displayName: "Hello", version: "1.2.3", enabled: false, activated: false, commands: [{ command: "demo.hello.say", title: "Say hello" }] },
    ] };
    expect(line("mcp__ppm-sessions__ext_list", {})).toBe("List extensions");
    expect(line("mcp__ppm-sessions__ext_list", {}, out(answer))).toBe("Listed extensions · 1 enabled [2 extensions]");
    expect(line("ppm_sessions:ext_list", codex("ext_list", {}), out({ extensions: [] }))).toBe("Listed extensions [0 extensions]");
    expect(line("mcp__ppm-sessions__ext_list", {}, said("PPM could not list the extensions: The route answered 500"), true)).toBe("List extensions");
  });

  it("ext_run names the command and its extension, and a declined card falls back to what was asked", () => {
    const ran = { command: "demo.hello.say", extensionId: "demo.hello", result: "hi", durationMs: 1234 };
    expect(line("mcp__ppm-sessions__ext_run", { command: "demo.hello.say" }, out(ran))).toBe("Ran extension command · demo.hello.say · demo.hello [1.2 s]");
    expect(line("ppm_sessions:ext_run", codex("ext_run", { command: "demo.hello.say", args: ["x"] }), out({ ...ran, durationMs: 40 })))
      .toBe("Ran extension command · demo.hello.say · demo.hello [40 ms]");
    expect(line("mcp__ppm-sessions__ext_run", { command: "demo.hello.say" }, said(SAID_NO), true)).toBe("Run extension command · demo.hello.say");
    expect(line("mcp__ppm-sessions__ext_run", { command: "demo.hello.say" })).toBe("Run extension command · demo.hello.say");
  });

  it("ext_install names the package, then what was installed", () => {
    const installed = { installed: { id: "ppm-ext-hello", displayName: "Hello", version: "0.3.0" }, package: "ppm-ext-hello" };
    expect(line("mcp__ppm-sessions__ext_install", { name: "ppm-ext-hello" }, out(installed))).toBe("Installed extension · Hello · v0.3.0");
    expect(line("mcp__ppm-sessions__ext_install", { name: "ppm-ext-hello" }, said(SAID_NO), true)).toBe("Install extension · ppm-ext-hello");
  });
});

describe("git_worktree lines", () => {
  const repo = "/Users/me/code/demo";
  it("names each action and what it acted on", () => {
    const listed = { ok: true, action: "list", project: "demo", repo, worktrees: [{ path: repo, isMain: true }, { path: "/Users/me/code/demo-wt", isMain: false }] };
    expect(line("mcp__ppm-sessions__git_worktree", { action: "list" }, out(listed))).toBe("Listed worktrees [2 worktrees]");
    const added = { ok: true, action: "add", project: "demo", repo, path: "/Users/me/code/demo-wt" };
    expect(line("mcp__ppm-sessions__git_worktree", { action: "add", path: "../demo-wt", new_branch: "wt" }, out(added))).toBe("Added worktree · demo-wt · wt");
    expect(line("mcp__ppm-sessions__git_worktree", { action: "remove", path: "../demo-wt" }, out({ ...added, action: "remove" }))).toBe("Removed worktree · demo-wt");
    expect(line("mcp__ppm-sessions__git_worktree", { action: "prune" }, out({ ok: true, action: "prune", result: { pruned: true } }))).toBe("Pruned worktrees");
    expect(line("ppm_sessions:git_worktree", codex("git_worktree", { action: "continue", project: "web" }), out({ ok: true, action: "continue", result: { kind: "rebase" } })))
      .toBe("Continued git operation · rebase · in web");
    expect(line("mcp__ppm-sessions__git_worktree", { action: "tag", name: "v1.2", at: "0123456789abcdef" }, out({ ok: true, action: "tag", name: "v1.2", result: {} })))
      .toBe("Tagged commit · v1.2 · 0123456789a…");
  });

  it("a refusal or declined card reads from what was asked", () => {
    expect(line("mcp__ppm-sessions__git_worktree", { action: "remove", path: "../demo-wt", force: true }, said(SAID_NO), true)).toBe("Remove worktree · demo-wt");
    expect(line("mcp__ppm-sessions__git_worktree", { action: "abort" }, said("git abort did not run: There is no operation to abort"), true)).toBe("Abandon stopped git operation");
    expect(line("mcp__ppm-sessions__git_worktree", { action: "rebase" }, said("`action` must be one of: list, add"), true)).toBe("Git worktree");
  });
});

describe("design_create line", () => {
  it("names the design and its folder", () => {
    const made = { ok: true, project: "demo", design: { slug: "landing-page", title: "Landing page", kind: "page", entry: "index.html" }, message: "Created" };
    expect(line("mcp__ppm-sessions__design_create", { title: "Landing page" }, out(made))).toBe("Created design · “Landing page” · designs/landing-page");
    expect(line("mcp__ppm-sessions__design_create", { title: "Deck", kind: "slides" })).toBe("Create design · “Deck” · slides");
    expect(line("mcp__ppm-sessions__design_create", { title: "X", project: "other" }, said("A chat works in its own project only (\"demo\"). Leave `project` out."), true))
      .toBe("Create design · “X”");
  });
});

describe("session_stop and session_delete lines", () => {
  const chat = { sessionId: "bbbbbbbb-0000-4000-8000-000000000002", project: "demo", title: "Run the e2e suite" };
  it("session_stop says how the stop went and opens the chat", () => {
    expect(line("mcp__ppm-sessions__session_stop", { session_id: chat.sessionId }, out({ outcome: "stopped", message: "Stopped.", chat })))
      .toBe("Stopped chat · “Run the e2e suite”");
    expect(linkOf("mcp__ppm-sessions__session_stop", { session_id: chat.sessionId }, out({ outcome: "stopped", chat }))).toEqual({ sessionId: chat.sessionId });
    expect(line("ppm_sessions:session_stop", codex("session_stop", { session_id: chat.sessionId }), out({ outcome: "not_running", chat }))).toBe("Chat was not running · “Run the e2e suite”");
    expect(line("mcp__ppm-sessions__session_stop", { session_id: chat.sessionId }, out({ outcome: "stop_sent", chat }))).toBe("Sent stop to chat · “Run the e2e suite” [still running]");
    const refused = "That chat was not opened by this chat or by a chat it opened, so it was left alone. Only the user stops or deletes other chats.";
    expect(line("mcp__ppm-sessions__session_stop", { session_id: chat.sessionId }, said(refused), true)).toBe("Stop chat · bbbbbbbb-00…");
  });

  it("session_delete names the chat it deleted, and opens it only while it is still there", () => {
    const deleted = out({ outcome: "deleted", chat });
    expect(line("mcp__ppm-sessions__session_delete", { session_id: chat.sessionId }, deleted)).toBe("Deleted chat · “Run the e2e suite”");
    expect(linkOf("mcp__ppm-sessions__session_delete", { session_id: chat.sessionId }, deleted)).toBeUndefined();
    const refused = said("Not deleted: This is the project's manager chat; delete it from PPM's session list, which ends that role");
    expect(line("mcp__ppm-sessions__session_delete", { session_id: chat.sessionId }, refused, true)).toBe("Delete chat · bbbbbbbb-00…");
    expect(linkOf("mcp__ppm-sessions__session_delete", { session_id: chat.sessionId }, refused, true)).toEqual({ sessionId: chat.sessionId });
  });
});

describe("every replacement tool", () => {
  it("is served by the session server and has a line of its own", () => {
    expect([...CLI_TOOL_NAMES].sort()).toEqual([...CLI_REPLACEMENT_TOOLS].sort());
    for (const tool of CLI_TOOL_NAMES) {
      expect(SESSION_SERVER_TOOLS as readonly string[]).toContain(tool);
      expect(ppmToolHasOwnLine(tool)).toBe(true);
    }
  });

  it("never shows 'undefined' or its raw name, whatever the input or output", () => {
    const odd = [undefined, "[1,2]", out({ outcome: 7, chat: "x", extensions: "no", worktrees: 3, design: [1], installed: null, durationMs: -1 }), said("Error: refused"), out("")];
    for (const tool of CLI_TOOL_NAMES) {
      for (const name of [`mcp__ppm-sessions__${tool}`, `ppm_sessions:${tool}`]) {
        for (const input of [{ id: 7, title: 3, session_id: 4, action: 9, path: null }, { action: "add" }, "nonsense"]) {
          for (const output of odd) {
            const text = line(name, name.includes(":") ? codex(tool, input as never) : input, output, output === odd[3]);
            expect(text).not.toContain("undefined");
            expect(text).not.toContain(name);
            expect(text.trim().length).toBeGreaterThan(0);
          }
        }
      }
    }
  });
});

describe("the card ext_run, ext_install and git_worktree ask on", () => {
  const card = { kind: "tool_action", tool: "git_worktree", projectName: "demo", summary: {
    headline: "Remove the worktree /w/demo-wt", facts: [{ label: "Project", value: "demo" }], warning: "Forced: changes not committed in that worktree are lost." } };
  it("is read as a session card with its summary, answered once or not at all", () => {
    const input = sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, card)!;
    expect(input.kind).toBe("tool_action");
    expect(sessionCollabAnswersFor(input)).toEqual(["allow_once", "deny"]);
    expect(sessionCollabAnswersFor("tool_action")).toEqual(["allow_once", "deny"]);
  });
  it("a card without the server's summary is not drawn", () => {
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, { kind: "tool_action", tool: "ext_run" })).toBeNull();
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, { ...card, summary: { facts: [] } })).toBeNull();
  });
});
