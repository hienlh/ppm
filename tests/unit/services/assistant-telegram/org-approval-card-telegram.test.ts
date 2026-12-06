/**
 * An agent create or change, asked on a card in the chat that made the call, reaches the user's
 * phone as well, and the user can answer from either place: the Assistant's mirror of the card is an
 * ordinary approval card with the whole deciding input, Telegram shows the same card with Allow and
 * Deny (never "for this session"), and an answer on one surface settles the same broker request,
 * which ends the card on the other.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { clientFor, connectChat, freshChat, memoryState, queueFor, useFakeTelegram } from "./bridge-test-kit.ts";
import { chatControl, setChatControl, type ChatControl, type LiveApprovalCard } from "../../../../src/services/chat-control/chat-control.ts";
import type { ChatLifecycleEvents } from "../../../../src/services/chat-control/chat-lifecycle.ts";
import { AssistantTelegramCards } from "../../../../src/services/assistant-telegram/assistant-telegram-cards.ts";
import { ButtonCodes } from "../../../../src/services/assistant-telegram/assistant-telegram-button-codes.ts";
import type { BridgeAction } from "../../../../src/services/assistant-telegram/assistant-telegram-actions.ts";
import {
  collabApprovalBroker, currentCollabApprovalChat, setCollabApprovalChat,
} from "../../../../src/services/session-collab/collab-approval-broker.ts";
import { settleCollabApprovalFromServer } from "../../../../src/server/ws/chat-collab-approval-relay.ts";
import { mirrorCardInput } from "../../../../src/services/assistant-cards/chat-waiting-card-signals.ts";
import { answerCard } from "../../../../src/services/assistant-cards/assistant-card-actions.ts";
import { createAgentSummary, updateMemberSummary } from "../../../../src/services/org/org-agent-cards.ts";
import { SESSION_COLLAB_APPROVAL, type SessionCollabApprovalInput } from "../../../../src/shared/session-collab.ts";
import type { AssistantCard } from "../../../../src/shared/assistant-cards.ts";
import type { TelegramCallbackQuery } from "../../../../src/services/telegram/telegram-types.ts";

const fake = useFakeTelegram();
const client = clientFor(fake);

const CHAT = "org-asking-chat";
const create: SessionCollabApprovalInput = {
  kind: "org", action: "create_agent",
  summary: createAgentSummary({
    projectName: "app", title: "Mail manager", icon: "send", department: null, reportsTo: "QL app", askedBy: "QL app",
    providerId: "claude", permissionMode: "default", task: "Go through the inbox.", rules: "- never send without asking",
  }),
};
const update: SessionCollabApprovalInput = {
  kind: "org", action: "update_member",
  summary: updateMemberSummary({ projectName: "app", agent: "Reviewer", askedBy: "QL app", changes: [{ label: "Title", from: "Reviewer", to: "Release manager" }] }),
};

const ended: Array<{ requestId: string; answer: unknown }> = [];
let cards!: AssistantTelegramCards;
const previous = chatControl();
// The chat socket layer's registration, when another file loaded it first; put back after, not cleared.
let registered: ReturnType<typeof currentCollabApprovalChat>;
beforeAll(() => {
  registered = currentCollabApprovalChat();
  // The broker's chat: shows every card, and says when one ended.
  setCollabApprovalChat({ announce: () => true, resolved: (_s, requestId, answer) => { ended.push({ requestId, answer }); } });
  setChatControl({
    liveState: () => null,
    // As the chat registry does: a press off PPM's own screen settles the broker's request.
    answerApproval(sessionId, requestId, answer, origin) {
      const result = settleCollabApprovalFromServer(sessionId, requestId, answer.approved, origin ?? "ws");
      if (result === "answered") cards.resolved({ sessionId, requestId, approved: answer.approved, reason: "answered", by: origin === "telegram" ? "telegram" : undefined });
      return result;
    },
  } as Partial<ChatControl> as ChatControl);
});
afterAll(() => {
  setCollabApprovalChat(registered.chat, registered.canonical);
  setChatControl(previous);
});

function setup() {
  const chat = connectChat(freshChat());
  const queue = queueFor(client);
  const codes = new ButtonCodes<BridgeAction>();
  cards = new AssistantTelegramCards({ queue, state: memoryState(), codes, now: Date.now, sessionLink: async () => "http://localhost:8080/chat" });
  /** The card the chat shows, as the listeners are told it, and the request the tool waits on. */
  const ask = async (input: SessionCollabApprovalInput) => {
    const outcome = collabApprovalBroker.request(CHAT, input, undefined, 60_000);
    const pending = collabApprovalBroker.pendingEvent(CHAT)!;
    const card: LiveApprovalCard = { requestId: pending.requestId, tool: SESSION_COLLAB_APPROVAL, input, isQuestion: false };
    const payload: ChatLifecycleEvents["approval_shown"] = { sessionId: CHAT, card, projectName: "app", providerId: "claude" };
    const before = fake.sent(Number(chat)).length;
    cards.shown(chat, payload);
    const message = await fake.waitFor(() => fake.sent(Number(chat))[before]);
    await queue.whenIdle();
    return { outcome, card, message };
  };
  const press = (messageId: number, text: string) => {
    const data = fake.buttons(Number(chat), messageId).flat().find((b) => b.text === text)?.callback_data;
    const found = codes.peek(data, chat);
    if (!found.ok || found.action.kind !== "card") return "no such button";
    return cards.press(chat, found.action, found.group, {} as TelegramCallbackQuery);
  };
  return { chat, ask, press };
}

describe("the Assistant's mirror of the card", () => {
  it("is an approval card with the whole role, answerable, one decision", async () => {
    const t = setup();
    const { outcome, card } = await t.ask(create);
    const mirror = mirrorCardInput({ projectName: "app", projectPath: "/work/app", sessionId: CHAT, chat: { title: "QL app", providerId: "claude" } }, card, CHAT, {});
    expect(mirror.kind).toBe("approval");
    expect(mirror.payload).toMatchObject({ requestId: card.requestId, deciding: { kind: "endpoint", complete: true } });
    expect(mirror.payload?.deciding?.text).toContain("never send without asking");
    expect(mirror.title).toContain("Mail manager");
    // Answered from the mirror in PPM, it settles the very request the tool waits on.
    const stored = { ...mirror, id: "c1", status: "open", answer: null, provenance: null, createdAt: 1, updatedAt: 1 } as unknown as AssistantCard;
    const result = answerCard("c1", { decision: "allow" }, {
      cards: { get: () => stored, transition: (_id: string, status: string) => ({ ok: true, card: { ...stored, status } }) } as never,
      control: chatControl, now: () => 1,
    });
    expect(result.ok).toBe(true);
    expect(await outcome).toEqual({ allowed: true, answer: "allow_once" });
  });
});

describe("the card on Telegram", () => {
  it("shows the role and offers Allow and Deny only, and Allow settles the tool's request", async () => {
    const t = setup();
    const { outcome, message } = await t.ask(create);
    expect(message.text).toContain("Mail manager");
    expect(message.text).toContain("never send without asking");
    expect(fake.buttons(Number(t.chat), message.message_id).flat().map((b) => b.text)).toEqual(["Allow", "Deny"]);
    expect(t.press(message.message_id, "Allow")).toBeTruthy();
    expect(await outcome).toEqual({ allowed: true, answer: "allow_once" });
  });

  it("Deny says no for a change to an agent, and nothing is allowed", async () => {
    const t = setup();
    const { outcome, message } = await t.ask(update);
    expect(message.text).toContain("Release manager");
    t.press(message.message_id, "Deny");
    expect(await outcome).toMatchObject({ allowed: false, reason: "denied" });
  });

  it("is ended on the phone when the user answers in PPM instead", async () => {
    const t = setup();
    const { outcome, card, message } = await t.ask(update);
    expect(chatControl()!.answerApproval(CHAT, card.requestId, { approved: true }, "assistant_card")).toBe("answered");
    expect(await outcome).toEqual({ allowed: true, answer: "allow_once" });
    // A press left on the phone copy finds nothing waiting.
    expect(chatControl()!.answerApproval(CHAT, card.requestId, { approved: false }, "telegram")).toBe("stale");
  });
});
