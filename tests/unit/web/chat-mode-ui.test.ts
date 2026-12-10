import { describe, expect, it } from "bun:test";
import { ppmToolIcon, ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";
import { storedPermissionToAdopt } from "../../../src/web/lib/session-permission";
import { newChatPermissionMode } from "../../../src/shared/chat-preparation-settings";

const blocks = (text: string) => JSON.stringify([{ type: "text", text }]);
const TOOL = "mcp__ppm-sessions__session_set_mode";

describe("session_set_mode's card", () => {
  it("names the chat and both modes, says the user allowed a raise, and opens the chat", () => {
    const answer = JSON.stringify({
      ok: true, session_id: "s-1", provider: "claude", title: "Fix the build", project: "app", from: "plan", to: "bypassPermissions",
      changed: true, approved_by_user: true, takes_effect: "next_turn", message: "…",
    });
    const summary = ppmToolSummary(TOOL, { session_id: "s-1", mode: "bypassPermissions" }, { output: blocks(answer), isError: false });
    expect(summary).toEqual({
      label: "Changed chat mode", detail: "Fix the build · Plan → Bypass · you allowed it", badge: "next turn",
      session: { sessionId: "s-1", providerId: "claude" },
    });
    expect(ppmToolIcon(TOOL)).toBe("mode");
    expect(ppmToolIcon("ppm_sessions:session_set_mode")).toBe("mode");
  });

  it("badges a change that waits: a pause for a Codex chat, the next turn for the fallback; none when it applied at once", () => {
    const badge = (takes_effect: string) => ppmToolSummary(TOOL, { session_id: "s-3", mode: "plan" }, {
      output: blocks(JSON.stringify({ ok: true, session_id: "s-3", title: "Fix", from: "acceptEdits", to: "plan", changed: true, takes_effect })), isError: false,
    })?.badge;
    expect(badge("now")).toBeUndefined();
    expect(badge("after_pause")).toBe("after a pause");
    expect(badge("next_turn")).toBe("next turn");
  });

  it("says when Bypass was already allowed for the project", () => {
    const answer = JSON.stringify({ ok: true, session_id: "s-2", title: "Docs", from: "default", to: "bypassPermissions", changed: true, approved_by_user: false, bypass_allowed_for_project: true });
    expect(ppmToolSummary(TOOL, { session_id: "s-2", mode: "bypassPermissions" }, { output: blocks(answer), isError: false })?.detail)
      .toBe("Docs · Ask → Bypass · Bypass allowed for this project");
  });

  it("reads the request while it runs, a refusal, an unchanged chat and odd output", () => {
    expect(ppmToolSummary(TOOL, { session_id: "s-1", mode: "plan" }, { isError: false }))
      .toEqual({ label: "Change chat mode", detail: "→ Plan", session: { sessionId: "s-1" } });
    const denied = JSON.stringify({ ok: false, session_id: "s-1", provider: "codex", title: "Fix", from: "default", to: "bypassPermissions", refused: "not_allowed", message: "no" });
    expect(ppmToolSummary(TOOL, { session_id: "s-1", mode: "bypassPermissions" }, { output: blocks(denied), isError: true }))
      .toMatchObject({ label: "Change chat mode", detail: "Fix · Ask → Bypass · not changed" });
    const same = JSON.stringify({ ok: true, session_id: "s-1", title: "Fix", from: "plan", to: "plan", changed: false });
    expect(ppmToolSummary(TOOL, { session_id: "s-1", mode: "plan" }, { output: blocks(same), isError: false }))
      .toMatchObject({ label: "Chat mode unchanged", detail: "Fix · already Plan" });
    expect(ppmToolSummary(TOOL, { session_id: "s-1", mode: "acceptEdits" }, { output: "Only PPM Assistant and a project's manager chat…", isError: true }))
      .toMatchObject({ label: "Change chat mode", detail: "→ Smart" });
  });
});

describe("a mode changed outside the tab", () => {
  it("is taken over even after a mode was picked in the tab, unlike a reconnect's greeting", () => {
    const greeting = { sessionId: "s1", stored: "default" };
    expect(storedPermissionToAdopt(greeting, "s1", "bypassPermissions", "s1")).toBeNull();
    expect(storedPermissionToAdopt({ ...greeting, changedElsewhere: true }, "s1", "bypassPermissions", "s1")).toBe("default");
  });
});

describe("a new chat's mode from /chat/prepare", () => {
  it("is the project's when it sets one, else the provider's", () => {
    const settings = { default_provider: "claude", providers: { claude: { permission_mode: "default" } } };
    expect(newChatPermissionMode(settings, "claude")).toBe("default");
    expect(newChatPermissionMode({ ...settings, project_permission_mode: "bypassPermissions" }, "claude")).toBe("bypassPermissions");
    expect(newChatPermissionMode(settings, "codex")).toBeUndefined();
  });
});
