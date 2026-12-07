import { describe, expect, it } from "bun:test";
import { runChatTarget, scheduleChatOf } from "../../../src/web/lib/schedules/schedule-chat-targets";

const base = { provider_id: "claude", target_session_id: null, created_by_session_id: null, session_id: null };

describe("scheduleChatOf", () => {
  it("opens the chat a reminder sends into", () => {
    expect(scheduleChatOf({ ...base, kind: "session", target_session_id: "chat-a", created_by_session_id: "chat-b" }))
      .toEqual({ sessionId: "chat-a", role: "reminder", providerId: "claude", assistant: false });
    expect(scheduleChatOf({ ...base, kind: "session" })).toBeNull();
  });

  it("opens a script's owner, and nothing for a script nobody owns", () => {
    expect(scheduleChatOf({ ...base, kind: "script", created_by_session_id: "owner" }))
      .toEqual({ sessionId: "owner", role: "owner", providerId: "claude", assistant: false });
    // A script's ticks run as a process: no chat to fall back to.
    expect(scheduleChatOf({ ...base, kind: "script", session_id: "stale" })).toBeNull();
  });

  it("opens an owner with its own provider, and an Assistant owner in the Assistant", () => {
    expect(scheduleChatOf({ ...base, kind: "script", created_by_session_id: "codex-chat", owner_provider_id: "codex" }))
      .toMatchObject({ sessionId: "codex-chat", providerId: "codex", assistant: false });
    expect(scheduleChatOf({ ...base, kind: "prompt", created_by_session_id: "assistant-chat", owner_provider_id: "claude", owner_is_assistant: true }))
      .toMatchObject({ sessionId: "assistant-chat", role: "owner", assistant: true });
    // No provider recorded for the owner: the schedule's is the best guess there is.
    expect(scheduleChatOf({ ...base, kind: "script", created_by_session_id: "owner", owner_provider_id: null })!.providerId).toBe("claude");
  });

  it("opens a prompt schedule's owner first, else the chat its runs go into", () => {
    expect(scheduleChatOf({ ...base, kind: "prompt", created_by_session_id: "owner", session_id: "runs" })).toMatchObject({ sessionId: "owner", role: "owner" });
    expect(scheduleChatOf({ ...base, kind: "prompt", session_id: "runs" })).toMatchObject({ sessionId: "runs", role: "runs" });
    expect(scheduleChatOf({ ...base, kind: "prompt" })).toBeNull();
  });
});

describe("runChatTarget", () => {
  it("opens the run's own turn when it was recorded", () => {
    expect(runChatTarget({ session_id: "chat", turn_id: "turn-7", status: "done" })).toEqual({ sessionId: "chat", turnId: "turn-7" });
    expect(runChatTarget({ session_id: "chat", turn_id: "turn-8", status: "running" })).toEqual({ sessionId: "chat", turnId: "turn-8" });
  });

  it("opens only the chat for an older run with no turn", () => {
    expect(runChatTarget({ session_id: "chat", turn_id: null, status: "error" })).toEqual({ sessionId: "chat" });
    expect(runChatTarget({ session_id: "chat", status: "done" })).toEqual({ sessionId: "chat" });
  });

  it("offers nothing for a run with no chat (a script tick) or one that never ran (skipped)", () => {
    expect(runChatTarget({ session_id: null, turn_id: null, status: "done" })).toBeNull();
    expect(runChatTarget({ session_id: null, turn_id: "orphan", status: "done" })).toBeNull();
    expect(runChatTarget({ session_id: "chat", turn_id: null, status: "skipped" })).toBeNull();
  });

  it("never sends a rotated run to the fresh chat that replaced it", () => {
    const run = { session_id: "old", rotated_to_session_id: "fresh", turn_id: "turn-3", status: "done" as const };
    expect(runChatTarget(run)).toEqual({ sessionId: "old", turnId: "turn-3" });
  });
});
