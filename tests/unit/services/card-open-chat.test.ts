/**
 * Which chat a manager's report card opens ("Open chat" on the card, the link on Telegram): the
 * chat the report named before the chat working on its task, never the manager's own chat, never
 * a chat of another project, and nothing for a card that names neither.
 */
import "../../test-setup.ts";
import { describe, expect, it } from "bun:test";
import { resolveCardOpenChat, type CardOpenChatEnv } from "../../../src/services/assistant-cards/card-open-chat.ts";
import { pickCardOpenChat, type AssistantCardKind, type AssistantCardPayload } from "../../../src/shared/assistant-cards.ts";

const sessions: Record<string, { sessionId: string; projectKey: string; providerId: string; title: string }> = {
  manager: { sessionId: "manager", projectKey: "p1", providerId: "claude", title: "ppm · manager" },
  worker: { sessionId: "worker", projectKey: "p1", providerId: "codex", title: "Fix the login" },
  named: { sessionId: "named", projectKey: "p1", providerId: "claude", title: "Review PR 12" },
  other: { sessionId: "other", projectKey: "p2", providerId: "claude", title: "Someone else's chat" },
  // A Codex chat renamed during its first turn: found under the id it goes by now.
  "old-id": { sessionId: "worker", projectKey: "p1", providerId: "codex", title: "Fix the login" },
};
const tasks: Record<string, { projectKey: string; workingSessionId: string | null }> = {
  t1: { projectKey: "p1", workingSessionId: "worker" },
  t2: { projectKey: "p1", workingSessionId: null },
  t3: { projectKey: "p1", workingSessionId: "manager" },
  t4: { projectKey: "p2", workingSessionId: "other" },
  t5: { projectKey: "p1", workingSessionId: "old-id" },
};
const env: CardOpenChatEnv = { session: (id) => sessions[id] ?? null, task: (id) => tasks[id] ?? null };

const row = (payload: AssistantCardPayload, kind: AssistantCardKind = "needs_decision") =>
  ({ kind, sessionId: "manager", projectKey: "p1", payload });

describe("resolveCardOpenChat", () => {
  it("opens the chat working on the card's task, under that chat's provider", () => {
    expect(resolveCardOpenChat(row({ aboutTask: { taskId: "t1", ref: "ppm/12" } }), env)).toEqual({
      sessionId: "worker", providerId: "codex", title: "Fix the login", via: "task", taskRef: "ppm/12",
    });
  });

  it("opens the chat the report named, before the task's chat", () => {
    expect(resolveCardOpenChat(row({ aboutChat: { sessionId: "named" }, aboutTask: { taskId: "t1", ref: "ppm/12" } }), env)).toEqual({
      sessionId: "named", providerId: "claude", title: "Review PR 12", via: "chat",
    });
  });

  it("falls back to the task's chat when the named chat is gone or of another project", () => {
    for (const named of ["gone", "other"]) {
      expect(resolveCardOpenChat(row({ aboutChat: { sessionId: named }, aboutTask: { taskId: "t1", ref: "ppm/12" } }), env)?.sessionId).toBe("worker");
    }
  });

  it("has no chat for a card that names neither, or only the manager, or a task with no chat", () => {
    expect(resolveCardOpenChat(row({}), env)).toBeNull();
    expect(resolveCardOpenChat(row({ aboutChat: { sessionId: "manager" } }), env)).toBeNull();
    expect(resolveCardOpenChat(row({ aboutTask: { taskId: "t2", ref: "ppm/2" } }), env)).toBeNull();
    expect(resolveCardOpenChat(row({ aboutTask: { taskId: "t3", ref: "ppm/3" } }), env)).toBeNull();
    expect(resolveCardOpenChat(row({ aboutTask: { taskId: "gone", ref: "ppm/9" } }), env)).toBeNull();
  });

  it("never opens a chat of another project, even through a task of that project", () => {
    expect(resolveCardOpenChat(row({ aboutTask: { taskId: "t4", ref: "x/4" } }), env)).toBeNull();
    expect(resolveCardOpenChat({ ...row({ aboutTask: { taskId: "t1", ref: "ppm/12" } }), projectKey: null }, env)).toBeNull();
  });

  it("follows a renamed chat to the id it goes by now", () => {
    expect(resolveCardOpenChat(row({ aboutTask: { taskId: "t5", ref: "ppm/5" } }), env)?.sessionId).toBe("worker");
  });

  it("is offered on every report kind, done and failed included, and on no other card", () => {
    const payload = { aboutTask: { taskId: "t1", ref: "ppm/12" } };
    for (const kind of ["needs_decision", "urgent", "done", "failed"] as const) expect(resolveCardOpenChat(row(payload, kind), env)).not.toBeNull();
    for (const kind of ["approval", "question", "digest", "rules_note", "budget"] as const) expect(resolveCardOpenChat(row(payload, kind), env)).toBeNull();
  });
});

describe("pickCardOpenChat", () => {
  const a = { sessionId: "a", providerId: "claude", title: "A" };
  const b = { sessionId: "b", providerId: "claude", title: "B" };
  it("prefers the named chat and drops the manager's own", () => {
    expect(pickCardOpenChat({ kind: "urgent", sessionId: "m" }, a, b)?.sessionId).toBe("a");
    expect(pickCardOpenChat({ kind: "urgent", sessionId: "a" }, a, b)?.sessionId).toBe("b");
    expect(pickCardOpenChat({ kind: "urgent", sessionId: "a" }, a, { ...b, sessionId: "a" })).toBeNull();
    expect(pickCardOpenChat({ kind: "done", sessionId: "m" }, null, null)).toBeNull();
  });
});
