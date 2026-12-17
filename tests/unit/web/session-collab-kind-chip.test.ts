import { describe, expect, test } from "bun:test";
import { sessionCollabToolCall, sessionCollabToolResult } from "../../../src/web/lib/session-collab-tool-call";

describe("create_session kind on the card", () => {
  test("a create's kind is read under Claude's name and under Codex's wrapped arguments", () => {
    const claude = sessionCollabToolCall("mcp__ppm-sessions__create_session", { title: "Draw", task: "t", provider: "codex", kind: "media" });
    expect(claude).toMatchObject({ tool: "create_session", kind: "media", provider: "codex" });
    const codex = sessionCollabToolCall("ppm_sessions:create_session", { server: "ppm_sessions", tool: "create_session", arguments: { title: "Fix", task: "t", kind: "code" } });
    expect(codex).toMatchObject({ tool: "create_session", kind: "code" });
  });

  test("a missing or blank kind is left out", () => {
    for (const kind of [undefined, "", "  ", 5]) {
      const call = sessionCollabToolCall("mcp__ppm-sessions__create_session", { title: "x", task: "t", kind });
      expect(call && "kind" in call).toBe(false);
    }
  });

  test("the result carries the kind and, when routed, why", () => {
    const routed = sessionCollabToolResult(JSON.stringify({
      sessionId: "s1", title: "Fix", providerId: "claude",
      routed: { from: "codex", to: "claude", reason: "Codex reserve reached: 75% of the week used." },
    }));
    expect(routed?.routed?.reason).toContain("Codex reserve reached");
    expect(routed?.providerId).toBe("claude");
    const stayed = sessionCollabToolResult(JSON.stringify({ sessionId: "s2", title: "Draw", providerId: "codex", kind: "media" }));
    expect(stayed?.kind).toBe("media");
    expect(stayed?.routed).toBeUndefined();
  });

  test("a malformed routed field is dropped, not trusted", () => {
    const result = sessionCollabToolResult(JSON.stringify({ sessionId: "s3", routed: "yes", kind: 7 }));
    expect(result?.routed).toBeUndefined();
    expect(result?.kind).toBeUndefined();
  });
});
