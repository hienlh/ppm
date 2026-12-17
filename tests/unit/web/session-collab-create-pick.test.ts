import { describe, expect, test } from "bun:test";
import { sessionCollabToolCall, sessionCollabToolResult } from "@/lib/session-collab-tool-call";

describe("create_session model and effort on the tool card", () => {
  test("reads the model and effort a create asked for, under either provider's name", () => {
    const args = { title: "T", task: "x", provider: "claude", model: "claude-sonnet-5-5", effort: "medium" };
    for (const [name, input] of [
      ["mcp__ppm-sessions__create_session", args],
      ["ppm_sessions:create_session", { server: "ppm_sessions", tool: "create_session", arguments: args }],
    ] as const) {
      const call = sessionCollabToolCall(name, input);
      expect(call).toMatchObject({ tool: "create_session", model: "claude-sonnet-5-5", effort: "medium" });
    }
  });

  test("a create that names neither carries neither", () => {
    const call = sessionCollabToolCall("mcp__ppm-sessions__create_session", { title: "T", task: "x" });
    expect(call).not.toHaveProperty("model");
    expect(call).not.toHaveProperty("effort");
  });

  test("reads the model and effort the server answered with", () => {
    const out = JSON.stringify({ sessionId: "s1", title: "T", providerId: "claude", model: "claude-sonnet-5-5", effort: "low" });
    expect(sessionCollabToolResult(out)).toMatchObject({ model: "claude-sonnet-5-5", effort: "low" });
    expect(sessionCollabToolResult(JSON.stringify({ sessionId: "s1", model: null }))).not.toHaveProperty("model");
  });
});
