import { describe, expect, test } from "bun:test";
import { resolve } from "node:path";
import {
  buildToolHooks,
  FILE_WRITE_TOOLS_MATCHER,
  fileWriteTarget,
  PERMISSION_HOOK_TIMEOUT_SECONDS,
  preToolUseDecision,
  SHELL_TOOLS_MATCHER,
  shellHookCall,
} from "../../../src/providers/claude-agent-sdk-query-options.ts";

const preToolUse = async () => ({});
const fileWrite = async () => ({});
const shellCommand = async () => ({});

describe("buildToolHooks", () => {
  test("bypass mode runs the file-write and shell captures from the one hook, with no permission check", async () => {
    const log: string[] = [];
    const hooks = buildToolHooks({
      bypass: () => true,
      preToolUse: async () => { log.push("permission"); return {}; },
      fileWrite: async (input: { tool_name: string }) => { log.push(`write:${input.tool_name}`); return {}; },
      shellCommand: async (input: { tool_name: string }) => { log.push(`shell:${input.tool_name}`); return {}; },
    });
    expect(hooks.PreToolUse.map((m) => m.matcher)).toEqual([".*"]);
    expect(hooks.PostToolUse).toEqual([{ matcher: SHELL_TOOLS_MATCHER, hooks: [expect.any(Function)] }, { matcher: FILE_WRITE_TOOLS_MATCHER, hooks: [expect.any(Function)] }]);
    const gate = hooks.PreToolUse[0]!.hooks[0]!;
    expect(await gate({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_use_id: "t1", tool_input: { command: "ls" } })).toEqual({});
    expect(await gate({ hook_event_name: "PreToolUse", tool_name: "Edit", tool_use_id: "t2", tool_input: { file_path: "/p/a.ts" } })).toEqual({});
    expect(await gate({ hook_event_name: "PreToolUse", tool_name: "Read", tool_use_id: "t3", tool_input: { file_path: "/p/a.ts" } })).toEqual({});
    expect(log).toEqual(["shell:Bash", "write:Edit"]);
  });

  test("the chain follows the mode on every call, so a mode changed while the CLI runs decides the next call", async () => {
    const log: string[] = [];
    let bypass = false;
    const hooks = buildToolHooks({
      bypass: () => bypass,
      preToolUse: async () => { log.push("permission"); return preToolUseDecision("allow"); },
      fileWrite: async () => ({}),
      shellCommand: async () => { log.push("shell"); return {}; },
    });
    const gate = hooks.PreToolUse[0]!.hooks[0]!;
    const bash = { hook_event_name: "PreToolUse", tool_name: "Bash", tool_use_id: "t1", tool_input: { command: "ls" } };
    await gate(bash);
    bypass = true;
    await gate(bash);
    bypass = false;
    await gate(bash);
    expect(log).toEqual(["permission", "shell", "shell", "permission", "shell"]);
  });

  test("in bypass, the always-ask limit check comes first, and a call it refuses records nothing", async () => {
    const log: string[] = [];
    let verdict: unknown = {};
    const hooks = buildToolHooks({
      bypass: () => true,
      preToolUse: async () => ({}),
      fileWrite: async () => { log.push("write"); return {}; },
      shellCommand: async () => { log.push("shell"); return {}; },
      hardLimit: async () => { log.push("limit"); return verdict; },
    });
    const gate = hooks.PreToolUse[0]!.hooks[0]!;
    const bash = { hook_event_name: "PreToolUse", tool_name: "Bash", tool_use_id: "t1", tool_input: { command: "npm publish" } };
    expect(await gate(bash)).toEqual({});
    verdict = preToolUseDecision("deny", "User denied tool execution");
    expect(await gate(bash)).toBe(verdict);
    expect(log).toEqual(["limit", "shell", "limit"]);
  });

  test("other modes run the shell and file-write hooks from the permission hook, once the call is allowed", async () => {
    const log: string[] = [];
    let verdict: unknown = preToolUseDecision("allow");
    const hooks = buildToolHooks({
      bypass: () => false,
      preToolUse: async (input: { tool_name: string }) => { log.push(`permission:${input.tool_name}`); return verdict; },
      fileWrite: async (input: { tool_name: string }) => { log.push(`write:${input.tool_name}`); return {}; },
      shellCommand: async (input: { tool_name: string }) => { log.push(`shell:${input.tool_name}`); return {}; },
    });
    expect(hooks.PreToolUse.map((m) => m.matcher)).toEqual([".*"]);
    // The CLI's ten-minute default would cut an approval the user has not answered yet.
    expect(hooks.PreToolUse[0]).toMatchObject({ timeout: PERMISSION_HOOK_TIMEOUT_SECONDS });
    expect(PERMISSION_HOOK_TIMEOUT_SECONDS * 1000).toBeLessThanOrEqual(2 ** 31 - 1);
    expect(PERMISSION_HOOK_TIMEOUT_SECONDS).toBeGreaterThan(24 * 3600);
    expect(hooks.PostToolUse.map((m) => m.matcher)).toEqual([SHELL_TOOLS_MATCHER, FILE_WRITE_TOOLS_MATCHER]);
    const gate = hooks.PreToolUse[0]!.hooks[0]!;
    const bash = { hook_event_name: "PreToolUse", tool_name: "Bash", tool_use_id: "toolu_1", tool_input: { command: "ls" } };
    const edit = { hook_event_name: "PreToolUse", tool_name: "Edit", tool_use_id: "toolu_2", tool_input: { file_path: "/p/a.ts" } };

    expect(await gate(bash)).toBe(verdict);
    expect(await gate(edit)).toBe(verdict);
    expect(log).toEqual(["permission:Bash", "shell:Bash", "permission:Edit", "write:Edit"]);

    log.length = 0;
    await gate({ ...bash, tool_name: "Read" });
    expect(log).toEqual(["permission:Read"]);

    log.length = 0;
    verdict = preToolUseDecision("deny", "User denied tool execution");
    expect(await gate(bash)).toBe(verdict);
    expect(await gate(edit)).toBe(verdict);
    expect(log).toEqual(["permission:Bash", "permission:Edit"]);
  });

  test("the matcher names every tool the change rollup counts as a file write", () => {
    expect(FILE_WRITE_TOOLS_MATCHER.split("|").sort()).toEqual(["Edit", "MultiEdit", "NotebookEdit", "Write"]);
  });
});

describe("shellHookCall", () => {
  const base = { tool_name: "Bash", tool_use_id: "toolu_9", tool_input: { command: "cp a b" }, cwd: "/p" };

  test("starts a command before it runs and ends it however it ended", () => {
    expect(shellHookCall({ ...base, hook_event_name: "PreToolUse" })).toEqual({ phase: "begin", toolUseId: "toolu_9", cwd: "/p", command: "cp a b" });
    expect(shellHookCall({ ...base, hook_event_name: "PostToolUse" })?.phase).toBe("end");
    expect(shellHookCall({ ...base, hook_event_name: "PostToolUseFailure", tool_name: "PowerShell" })?.phase).toBe("end");
  });

  test("is null for any other tool, event, or a call without an id", () => {
    expect(shellHookCall({ ...base, hook_event_name: "PreToolUse", tool_name: "Edit" })).toBeNull();
    expect(shellHookCall({ ...base, hook_event_name: "Stop" })).toBeNull();
    expect(shellHookCall({ ...base, hook_event_name: "PreToolUse", tool_use_id: undefined })).toBeNull();
    expect(shellHookCall(null)).toBeNull();
  });
});

describe("fileWriteTarget", () => {
  test("reads the path each file tool names", () => {
    expect(fileWriteTarget("Write", { file_path: "/p/a.ts", content: "" })).toBe("/p/a.ts");
    expect(fileWriteTarget("Edit", { file_path: "/p/b.ts" })).toBe("/p/b.ts");
    expect(fileWriteTarget("MultiEdit", { file_path: "/p/c.ts", edits: [] })).toBe("/p/c.ts");
    expect(fileWriteTarget("NotebookEdit", { notebook_path: "/p/n.ipynb" })).toBe("/p/n.ipynb");
  });

  test("is null for any other tool or a call without a path", () => {
    expect(fileWriteTarget("Bash", { command: "rm -rf x", file_path: "/p/a.ts" })).toBeNull();
    expect(fileWriteTarget("NotebookEdit", { file_path: "/p/n.ipynb" })).toBeNull();
    expect(fileWriteTarget("Edit", {})).toBeNull();
    expect(fileWriteTarget("Edit", null)).toBeNull();
  });

  test("resolves a relative path against the session's directory", () => {
    expect(fileWriteTarget("Edit", { file_path: "src/a.ts" }, "/proj")).toBe(resolve("/proj", "src/a.ts"));
  });
});
