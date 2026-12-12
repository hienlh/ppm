/**
 * The chat card of the PPM Assistant's `settings_run` (a one-off Settings button): it reads which action was asked,
 * titles the card before and after, and reads the tool's `done` answer.
 */
import { describe, expect, it } from "bun:test";
import { settingsToolCall, settingsToolResult, settingsToolTitle } from "../../src/web/lib/settings-tool-call";

describe("settings_run card", () => {
  it("names the action, before and after it ran", () => {
    const call = settingsToolCall("mcp__ppm-assistant__settings_run", { action: "query_log_clear" });
    expect(call?.action).toBe("query_log_clear");
    expect(settingsToolTitle(call!, null)).toBe("Run query log clear");
    const done = settingsToolResult(JSON.stringify({ outcome: "done", approval: "card", action: "Storage → Clear all query logs", changes: [] }));
    expect(done?.outcome).toBe("done");
    expect(settingsToolTitle(call!, done)).toBe("Ran query log clear");
  });

  it("reads Codex's name for the tool and an odd input without breaking", () => {
    const call = settingsToolCall("ppm_assistant:settings_run", { server: "ppm_assistant", tool: "settings_run", arguments: { action: 5 } });
    expect(call?.action ?? null).toBeNull();
    expect(settingsToolTitle(call!, null)).toBe("Run a Settings action");
  });
});
