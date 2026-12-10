/**
 * Answering a manager chat's approval or question card in PPM (Allow, Deny, an answer) makes that
 * tab the device the manager's `open_for_user` opens on, as an OK or a reply does. Only the
 * manager's own card counts: a card of another chat moves that chat's device, never the manager's.
 * A request that no longer waited moves nothing, and a tab that sends no id leaves no device.
 */
import "../../test-setup.ts";
import { beforeEach, describe, expect, it } from "bun:test";
import { createAssistantCards } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import { answerCard, type CardActionDeps } from "../../../src/services/assistant-cards/assistant-card-actions.ts";
import type { ChatControl } from "../../../src/services/chat-control/chat-control.ts";
import { createUserDeviceRegistry } from "../../../src/services/open-for-user/user-device-registry.ts";
import { createOpenForUserLimiter, openForUserCall, type OpenForUserEnv } from "../../../src/services/open-for-user/open-for-user-tool.ts";

let now = 1_700_000_000_000;
const cards = createAssistantCards({ now: () => now, projects: () => [{ name: "api", path: "/p/api" }], announce: () => {} });
let devices = createUserDeviceRegistry();
let result: "answered" | "stale" = "answered";
const control = { answerApproval: () => result } as Partial<ChatControl> as ChatControl;
const deps: CardActionDeps = {
  cards, control: () => control, now: () => now,
  answeredFrom: (sessionId, clientId) => devices.answeredFromTab(sessionId, clientId, now),
};

const approval = (sessionId = "mgr", chat?: { title: string; providerId: string }) => cards.create({
  kind: "approval", projectName: "api", projectPath: "/p/api", sessionId, title: "Bash",
  payload: { requestId: `req-${crypto.randomUUID()}`, ...(chat ? { chat } : {}), deciding: { kind: "command", title: "Bash", facts: [], text: "ls", complete: true } },
});
const question = () => cards.create({
  kind: "question", projectName: "api", projectPath: "/p/api", sessionId: "mgr", title: "Which?",
  payload: { requestId: `req-${crypto.randomUUID()}`, questions: [{ id: "q1", question: "Which?", options: [{ label: "A" }, { label: "B" }] }] },
});

/** Where the manager's `open_for_user` goes now. */
async function openedOn(): Promise<string> {
  const opened: string[] = [];
  const env: OpenForUserEnv = {
    now: () => now, isManager: (id) => id === "mgr", device: (id, at) => devices.current(id, at),
    session: () => ({ sessionId: "worker", projectPath: "/p/api", providerId: "claude", title: "Worker" }),
    resolveFile: async () => ({ ok: false, error: "no files here" }),
    openInBrowser: async (clientId) => { opened.push(clientId); return { status: "opened" }; },
    link: async () => "https://ppm.example.com/",
    sendTelegramLink: async () => true,
  };
  const out = await openForUserCall(env, createOpenForUserLimiter(), { sessionId: "mgr", projectName: "api", projectPath: "/p/api" }, { chat: "worker" }) as { content: Array<{ text: string }> };
  const status = JSON.parse(out.content[0]!.text).status as string;
  return status === "opened" ? opened[0]! : status;
}

beforeEach(() => { devices = createUserDeviceRegistry(); result = "answered"; now += 1000; });

describe("answering a manager's own card in PPM", () => {
  it("Allow from a tab: open_for_user opens on that tab", async () => {
    expect(answerCard(approval().id, { decision: "allow", clientId: "tab-allow-1234" }, deps).ok).toBe(true);
    expect(await openedOn()).toBe("tab-allow-1234");
  });

  it("Deny, and an answered question, count the same", async () => {
    expect(answerCard(approval().id, { decision: "deny", clientId: "tab-deny-12345" }, deps).ok).toBe(true);
    expect(await openedOn()).toBe("tab-deny-12345");
    expect(answerCard(question().id, { answersById: { q1: ["B"] }, clientId: "tab-ask-123456" }, deps).ok).toBe(true);
    expect(await openedOn()).toBe("tab-ask-123456");
  });

  it("a card of another chat moves that chat's device, never the manager's", async () => {
    devices.note("mgr", { kind: "browser", clientId: "tab-manager-01", at: now });
    expect(answerCard(approval("chat-x", { title: "Worker", providerId: "claude" }).id, { decision: "allow", clientId: "tab-other-1234" }, deps).ok).toBe(true);
    expect(await openedOn()).toBe("tab-manager-01");
    expect(devices.current("chat-x", now)).toMatchObject({ kind: "browser", clientId: "tab-other-1234" });
  });

  it("a request that no longer waited moves nothing", async () => {
    devices.note("mgr", { kind: "browser", clientId: "tab-manager-01", at: now });
    result = "stale";
    expect(answerCard(approval().id, { decision: "allow", clientId: "tab-late-12345" }, deps)).toMatchObject({ ok: true, stale: true });
    expect(await openedOn()).toBe("tab-manager-01");
  });

  it("a tab that sends no id leaves no device, so nothing opens on an earlier one", async () => {
    devices.note("mgr", { kind: "browser", clientId: "tab-manager-01", at: now });
    expect(answerCard(approval().id, { decision: "allow" }, deps).ok).toBe(true);
    expect(await openedOn()).toBe("no-device");
  });

  it("then answering from Telegram sends a link instead", async () => {
    expect(answerCard(approval().id, { decision: "allow", clientId: "tab-allow-1234" }, deps).ok).toBe(true);
    devices.note("mgr", { kind: "telegram", chatId: "42", at: now });
    expect(await openedOn()).toBe("link_sent");
  });
});
