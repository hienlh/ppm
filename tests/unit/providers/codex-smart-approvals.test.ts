import { describe, expect, it } from "bun:test";
import { buildThreadParams, userServersPromptConfig } from "../../../src/providers/codex-app-server/codex-thread-params.ts";
import { CodexMcpConfigUnreadableError, readCodexMcpServerNames } from "../../../src/providers/codex-app-server/codex-assistant-mcp-guard.ts";
import { isUncheckedBypass, permissionModeToCodex } from "../../../src/providers/codex-app-server/codex-permission-map.ts";
import { decideSmart } from "../../../src/services/smart-approval/smart-approval-decision.ts";
import { claudeSmartCall } from "../../../src/services/smart-approval/smart-call.ts";

describe("Codex under Smart approvals", () => {
  it("sets the user's own MCP servers to ask, never PPM's, never a name a key cannot address", () => {
    expect(userServersPromptConfig(["slack", "github-tools", "ppm_sessions", "bad name", "a.b"])).toEqual({
      "mcp_servers.slack.default_tools_approval_mode": "prompt",
      "mcp_servers.github-tools.default_tools_approval_mode": "prompt",
    });
    const params = buildThreadParams({ cwd: "/p", permission: permissionModeToCodex("acceptEdits"), promptUserServers: ["slack"] });
    expect(params.config?.["mcp_servers.slack.default_tools_approval_mode"]).toBe("prompt");
  });

  it("reads the server names from the app-server's config, and refuses the chat when it cannot", async () => {
    const client = (config: unknown) => ({ request: async () => ({ config }) }) as any;
    expect(await readCodexMcpServerNames(client({ mcp_servers: { slack: {}, "github-tools": {} } }), "/p")).toEqual(["slack", "github-tools"]);
    expect(await readCodexMcpServerNames(client({}), "/p")).toEqual([]);
    // A server PPM cannot set to ask, or a config Codex cannot report: no chat, and a reason why.
    await expect(readCodexMcpServerNames(client({ mcp_servers: { "x y": {} } }), "/p")).rejects.toThrow(CodexMcpConfigUnreadableError);
    const failing = { request: async () => { throw new Error("unknown method config/read"); } } as any;
    await expect(readCodexMcpServerNames(failing, "/p")).rejects.toThrow(/will not start this chat/);
  });

  it("asks for nothing in Bypass by default, and leaves the user's MCP servers as they are", () => {
    const bypass = permissionModeToCodex("bypassPermissions");
    expect(bypass.approvalPolicy).toBe("never");
    expect(isUncheckedBypass(bypass)).toBe(true);
    expect(isUncheckedBypass(permissionModeToCodex("bypassPermissions", { hardLimitsInBypass: true }))).toBe(false);
    expect(isUncheckedBypass(permissionModeToCodex("acceptEdits"))).toBe(false);
    expect(isUncheckedBypass(permissionModeToCodex("plan"))).toBe(false);
  });

  it("with the switch on, brings every untrusted command to PPM in Bypass, which runs those without a hard limit", () => {
    expect(permissionModeToCodex("bypassPermissions", { hardLimitsInBypass: true }).approvalPolicy).toBe("untrusted");
    const none = { hardLimits: [], readOnly: null, projectEdit: null };
    expect(decideSmart(none, "bypassPermissions", { bypassAsksForEverything: true })).toMatchObject({ action: "allow", source: "bypass" });
    expect(decideSmart({ ...none, hardLimits: [{ category: "production", reason: "x" }] }, "bypassPermissions", { bypassAsksForEverything: true }))
      .toMatchObject({ action: "ask" });
  });

  it("reads a Codex command's folder and a patch's files", () => {
    expect(claudeSmartCall("Bash", { command: "ls", cwd: "/p/sub" })).toEqual({ kind: "shell", tool: "Bash", command: "ls", cwd: "/p/sub" });
    expect(claudeSmartCall("Edit", { files: ["/p/a.ts", 3] })).toEqual({ kind: "edit", tool: "Edit", paths: ["/p/a.ts"] });
  });
});
