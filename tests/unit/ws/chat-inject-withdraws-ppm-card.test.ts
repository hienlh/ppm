/**
 * The 03/12/2026 incident, at the door every Assistant and chat-to-chat message goes through: a
 * manager chat's turn waits on one of PPM's own cards, and the Assistant writes to it. The card is
 * withdrawn (nothing done, the waiting call returns saying so), the message goes into the running
 * turn, and every device showing the chat sees the card leave. Before, the message sat "queued"
 * until the user answered a card they could not reach.
 */
import { afterAll, afterEach, beforeAll, expect, it, spyOn } from "bun:test";
import "../../test-setup.ts";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chatService } from "../../../src/services/chat.service.ts";
import { configService } from "../../../src/services/config.service.ts";
import { chatWebSocket } from "../../../src/server/ws/chat.ts";
import { deliverToSession } from "../../../src/server/ws/chat-inject.ts";
import { resetCardWithdrawals } from "../../../src/server/ws/chat-ppm-card-withdrawal.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { collabApprovalBroker } from "../../../src/services/session-collab/collab-approval-broker.ts";
import type { FromSessionReference } from "../../../src/shared/chat-from-session.ts";
import type { SessionCollabApprovalInput } from "../../../src/shared/session-collab.ts";

let root: string;
let savedProjects: unknown;
beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), "ppm-withdraw-door-"));
  savedProjects = configService.get("projects");
  configService.set("projects", [{ name: "web", path: root }]);
});
afterAll(() => {
  configService.set("projects", savedProjects as never);
  // On Windows the project folder can still be held open (a watcher, the chat's cwd) as the file ends.
  try { rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch { /* left in the temp folder */ }
});

const cleanups: Array<() => void> = [];
afterEach(() => { for (const c of cleanups.splice(0)) c(); resetCardWithdrawals(); });
const until = async (check: () => boolean) => { for (let i = 0; i < 200 && !check(); i++) await Bun.sleep(5); };

const ASSISTANT: FromSessionReference = {
  version: 1, sessionId: "a0000000-0000-4000-8000-0000000000aa", providerId: "claude", projectName: "__assistant__",
  title: "Ops", sentAt: new Date().toISOString(), kind: "assistant",
};
const CARD = { kind: "pair_limit", grant: 5, sessionTitle: "Other chat" } as unknown as SessionCollabApprovalInput;

/** A chat whose turn runs until the test ends, a device showing it, and a provider that takes pushes. */
async function runningChat() {
  const s = await chatService.createSession("mock", {});
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  const send = spyOn(chatService, "sendMessage").mockImplementation(async function* () {
    yield { type: "text", content: "on it" } as any;
    await gate;
    yield { type: "done", sessionId: s.id } as any;
  } as any);
  // The mock provider takes no mid-turn message; a real one (Claude, Codex) does.
  const provider = providerRegistry.get("mock") as unknown as Record<string, unknown>;
  const hadPush = "pushMessage" in provider;
  if (!hadPush) provider.pushMessage = () => true;
  const pushed: string[] = [];
  const push = spyOn(chatService, "pushMessage").mockImplementation(async (_p: string, _s: string, content: string) => { pushed.push(content); return true; });
  const messages: any[] = [];
  const socket = { data: { sessionId: s.id, projectName: "web" }, send: (json: string) => messages.push(JSON.parse(json)) };
  chatWebSocket.open(socket as any);
  cleanups.push(() => {
    collabApprovalBroker.cancelSession(s.id, "test over");
    release();
    send.mockRestore();
    push.mockRestore();
    if (!hadPush) delete provider.pushMessage;
    chatWebSocket.close(socket as any);
  });
  await chatWebSocket.message(socket as any, JSON.stringify({ type: "message", content: "start the review queue watch" }));
  await until(() => messages.some((m) => m.type === "text"));
  return { id: s.id, pushed, of: (type: string) => messages.filter((m) => m.type === type) };
}

const fromAssistant = (id: string, body: string) => deliverToSession({
  targetSessionId: id, providerId: "mock", projectName: "web", projectPath: root, body, fromSession: { ...ASSISTANT, sentAt: new Date().toISOString() },
});

it("a message from the Assistant withdraws the card the chat waits on and goes straight into its turn", async () => {
  const chat = await runningChat();
  const outcome = collabApprovalBroker.request(chat.id, CARD);
  await until(() => chat.of("approval_request").length === 1);
  const requestId = chat.of("approval_request")[0].requestId;

  const res = await fromAssistant(chat.id, "Status of the review queue?");

  const out = await outcome;
  expect(out).toMatchObject({ allowed: false, reason: "cancelled" });
  expect((out as { message: string }).message).toContain("NOTHING was done");
  // Read at the turn's next step, not held behind the card.
  expect(res.delivered).toBe("inserted");
  expect(res.waitingBehindCard).toBeUndefined();
  expect(chat.pushed).toHaveLength(1);
  await until(() => chat.of("approval_resolved").length === 1);
  expect(chat.of("approval_resolved")[0]).toMatchObject({ requestId, approved: false });
});

it("never withdraws for a message PPM itself started (the morning digest), and says what the message waits behind", async () => {
  const chat = await runningChat();
  const outcome = collabApprovalBroker.request(chat.id, CARD);
  await until(() => chat.of("approval_request").length === 1);
  const res = await deliverToSession({
    targetSessionId: chat.id, providerId: "mock", projectName: "web", projectPath: root, body: "Morning: anything I should ask the user?",
    fromSession: { ...ASSISTANT, sentAt: new Date().toISOString() },
    provenance: { startedBy: "ppm", untrusted: false, reason: "morning_digest" },
  });
  // The card still waits: the digest is not a message anyone wrote.
  expect(collabApprovalBroker.pendingEvent(chat.id)).not.toBeNull();
  expect(res.delivered).toBe("queued");
  expect(res.waitingBehindCard).toContain("waits on the user's answer");
  collabApprovalBroker.cancelSession(chat.id, "test over");
  await outcome;
});

it("keeps the card the third time the same request is withdrawn in ten minutes, and says why the message waits", async () => {
  const chat = await runningChat();
  for (let i = 0; i < 2; i++) {
    const outcome = collabApprovalBroker.request(chat.id, CARD);
    await fromAssistant(chat.id, `ping ${i}`);
    await outcome;
  }
  const third = collabApprovalBroker.request(chat.id, CARD);
  const res = await fromAssistant(chat.id, "ping again");
  expect(res.waitingBehindCard).toContain("withdrawn 2 times");
  expect(collabApprovalBroker.pendingEvent(chat.id)).not.toBeNull();
  collabApprovalBroker.cancelSession(chat.id, "test over");
  await third;
});
