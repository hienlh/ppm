/**
 * The next-message suggestion on Telegram, end to end: a fake Bot API plays the phone, the real
 * chat layer and the real suggestion service run the Assistant session, and a scripted provider
 * answers both the chat and the suggestion one-shot.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { providerRegistry } from "../../src/providers/registry.ts";
import { getDb, upsertApprovedPairing } from "../../src/services/db.service.ts";
import { configService } from "../../src/services/config.service.ts";
import { getTelegramBinding } from "../../src/services/assistant-hub/assistant-hub-db.ts";
import { chatControl } from "../../src/services/chat-control/chat-control.ts";
import { chatLifecycle } from "../../src/services/chat-control/chat-lifecycle.ts";
import { nextMessageSuggestions } from "../../src/services/next-message-suggestions/next-message-suggestions-runtime.ts";
import { TELEGRAM_API_BASE_ENV } from "../../src/services/telegram/telegram-api-base.ts";
import { AssistantTelegramBridge } from "../../src/services/assistant-telegram/assistant-telegram.service.ts";
import { unbindChat } from "../../src/services/assistant-telegram/assistant-telegram-binding.ts";
import {
  SUGGESTION_LABEL_MAX, SUGGESTION_OUT_OF_DATE, SUGGESTION_SENT, suggestionLabel, withoutButton,
} from "../../src/services/assistant-telegram/assistant-telegram-suggestion-parts.ts";
import { ASSISTANT_PROJECT_NAME } from "../../src/shared/assistant-project.ts";
import { startFakeTelegram } from "../helpers/fake-telegram-bot-api.ts";
import type { AIProvider, ChatEvent } from "../../src/types/chat.ts";

const fake = startFakeTelegram();
process.env[TELEGRAM_API_BASE_ENV] = fake.url;

// ── A scripted Assistant provider that also answers the suggestion one-shot ──
const P = "stub-telegram-suggestion";
const received: Array<{ sessionId: string; message: string }> = [];
/** What the next suggestion one-shot answers; empty means no suggestion. */
let nextSuggestion = "";

providerRegistry.register({
  id: P, name: "Suggestion stub", supportsAssistantSessions: true, supportsSharedContext: true,
  async createSession() { return { id: `tgs-${crypto.randomUUID()}`, providerId: P, title: "", createdAt: new Date().toISOString() }; },
  async resumeSession(id: string) { return { id, providerId: P, title: "", createdAt: "" }; },
  async listSessions() { return []; },
  async deleteSession() {},
  async *sendMessage(sessionId: string, message: string): AsyncIterable<ChatEvent> {
    received.push({ sessionId, message });
    yield { type: "text", content: `Echo: ${message}` };
    yield { type: "done", sessionId };
  },
  async completeOnce() {
    return { text: nextSuggestion, inputTokens: 10, outputTokens: 5, costUsd: 0 };
  },
} as unknown as AIProvider);

const originalAssistant = configService.get("assistant");
const originalAi = configService.get("ai");
const userMessages: Array<{ sessionId: string; text: string; origin: string }> = [];
const offUserMessages = chatLifecycle.on("user_message", (p) => { userMessages.push({ sessionId: p.sessionId, text: p.text, origin: p.origin }); });

beforeAll(async () => {
  // The fake bot shares its token with other test files: start from its first update.
  getDb().query("DELETE FROM config WHERE key = 'assistant_telegram_state'").run();
  configService.set("assistant", { ...originalAssistant, default_provider: P });
  configService.set("ai", {
    ...originalAi,
    // A one-shot is refused under the memory guard's block threshold: off, so the host's free memory cannot decide.
    memory_block_free_gb: 0,
    next_message_suggestions: { enabled: true, provider: P, model: "stub-suggest", telegram: true },
  });
  // Registers chatControl and starts the suggestion service.
  await import("../../src/server/ws/chat.ts");
});

afterAll(() => {
  offUserMessages();
  fake.stop();
  delete process.env[TELEGRAM_API_BASE_ENV];
  configService.set("assistant", originalAssistant);
  configService.set("ai", originalAi);
});

let nextChat = 8_700_000;
function phone(): number {
  const id = nextChat++;
  upsertApprovedPairing(String(id), String(id), `Phone ${id}`);
  return id;
}

const bridgeOptions = {
  token: fake.token,
  client: { editIntervalMs: 0, sleep: async () => {} },
  debounceMs: 30,
  pollTimeoutS: 1,
  scaleDelay: (ms: number) => ms / 1000,
  sessionLink: async (providerId: string, sessionId: string) => `http://localhost:8080/assistant?session=${providerId}/${sessionId}`,
};

const texts = (chat: number) => fake.sent(chat).map((m) => m.text);
const until = <T>(check: () => T | undefined | null | false, ms = 5000) => fake.waitFor(check, ms);
const answerOf = (chat: number, said: string) => fake.sent(chat).find((m) => m.text === `Echo: ${said}`);
const markupEdits = (chat: number) => fake.calls.filter((c) => c.method === "editMessageReplyMarkup" && String(c.body.chat_id) === String(chat));
const sessionOf = (chat: number) => getTelegramBinding(String(chat))?.sessionId;
const idle = (sessionId: string) => until(() => chatControl()?.liveState(sessionId)?.phase === "idle");

/** A turn typed on the phone that ends with `suggestion` offered; the answer message it was put under. */
async function turnWithSuggestion(chat: number, said: string, suggestion: string) {
  nextSuggestion = suggestion;
  fake.pushText(chat, chat, said);
  const answer = await until(() => answerOf(chat, said));
  const sessionId = await until(() => sessionOf(chat));
  await until(() => nextMessageSuggestions()?.current(sessionId)?.text === suggestion);
  const button = await until(() => fake.buttons(chat, answer.message_id).flat().find((b) => b.text === suggestionLabel(suggestion)));
  nextSuggestion = "";
  return { answer, sessionId, button };
}

describe("suggestion labels", () => {
  it("are one line, at most 40 characters, cut with an ellipsis", () => {
    expect(suggestionLabel("Ship it")).toBe("Ship it");
    const long = suggestionLabel("Please also update the changelog for this release and the docs");
    expect([...long].length).toBe(SUGGESTION_LABEL_MAX);
    expect(long.endsWith("…")).toBe(true);
    expect(suggestionLabel("two\nlines")).toBe("two lines");
  });

  it("are removed alone, keeping the message's other buttons", () => {
    const rows = [[{ text: "Open", callback_data: "a:x" }], [{ text: "Next", callback_data: "a:s" }]];
    expect(withoutButton(rows, "a:s")).toEqual({ inline_keyboard: [[{ text: "Open", callback_data: "a:x" }]] });
    expect(withoutButton([[{ text: "Next", callback_data: "a:s" }]], "a:s")).toBeNull();
  });
});

describe("the next-message suggestion under the Assistant's answer on Telegram", () => {
  const bridge = new AssistantTelegramBridge();
  beforeAll(() => bridge.start(bridgeOptions));
  afterAll(() => bridge.stop());

  it("puts one button with the suggestion on the answer's last message", async () => {
    const chat = phone();
    const suggestion = "Please also update the changelog for this release";
    const { answer, button } = await turnWithSuggestion(chat, "plan the release", suggestion);
    expect(fake.buttons(chat, answer.message_id)).toEqual([[button]]);
    expect([...button.text].length).toBeLessThanOrEqual(SUGGESTION_LABEL_MAX);
    // On the answer only: no other message of the chat carries it.
    expect(fake.sent(chat).filter((m) => m.reply_markup).map((m) => m.message_id)).toEqual([answer.message_id]);
  });

  it("sends the suggestion as the user's message when pressed, then takes the button away", async () => {
    const chat = phone();
    const suggestion = "Run the parser tests now";
    const { answer, sessionId, button } = await turnWithSuggestion(chat, "fix the parser", suggestion);
    await idle(sessionId);
    fake.pressButton(chat, chat, answer.message_id, button.callback_data!);
    await until(() => answerOf(chat, suggestion));
    expect(received.some((r) => r.sessionId === sessionId && r.message.includes(suggestion))).toBe(true);
    const sent = userMessages.find((m) => m.sessionId === sessionId && m.text.includes(suggestion));
    expect(sent?.origin).toBe("telegram");
    expect(texts(chat)).toContain(`↳ ${suggestion}`);
    expect(fake.answers.some((a) => a.text === SUGGESTION_SENT)).toBe(true);
    await until(() => fake.buttons(chat, answer.message_id).length === 0);
  });

  it("refuses a button left from before the chat moved on, and sends nothing", async () => {
    const chat = phone();
    const suggestion = "Merge the branch into main";
    const { answer, sessionId, button } = await turnWithSuggestion(chat, "review the branch", suggestion);
    // A newer message withdraws the suggestion, and its button goes with it.
    fake.pushText(chat, chat, "something else first");
    await until(() => answerOf(chat, "something else first"));
    await until(() => fake.buttons(chat, answer.message_id).length === 0);
    await idle(sessionId);
    const before = received.length;
    fake.pressButton(chat, chat, answer.message_id, button.callback_data!, { stale: true });
    await until(() => fake.answers.some((a) => a.text === SUGGESTION_OUT_OF_DATE));
    await Bun.sleep(300);
    expect(received.length).toBe(before);
    expect(userMessages.some((m) => m.sessionId === sessionId && m.text.includes(suggestion))).toBe(false);
    expect(texts(chat)).not.toContain(`↳ ${suggestion}`);
  });

  it("puts no button anywhere for a chat no Telegram chat is bound to", async () => {
    const chat = phone();
    fake.pushText(chat, chat, "hello");
    await until(() => answerOf(chat, "hello"));
    const sessionId = (await until(() => sessionOf(chat)))!;
    await idle(sessionId);
    expect(unbindChat(String(chat))).toBe(true);
    const edits = markupEdits(chat).length;
    const shown = fake.sent(chat).length;
    nextSuggestion = "Write the release notes";
    const result = await chatControl()!.sendUserMessage(sessionId, "now off the phone", {
      origin: "telegram", channel: "telegram", projectName: ASSISTANT_PROJECT_NAME, providerId: P,
    });
    expect(result.ok).toBe(true);
    // The suggestion is offered (a PPM screen would show it), but nothing reaches the phone.
    await until(() => nextMessageSuggestions()?.current(sessionId)?.text === "Write the release notes");
    nextSuggestion = "";
    await Bun.sleep(300);
    expect(markupEdits(chat).length).toBe(edits);
    expect(fake.sent(chat).length).toBe(shown);
  });

  it("never attaches a suggestion withdrawn before the answer's last page was sent", async () => {
    const chat = phone();
    // A first turn binds the chat, with no suggestion.
    fake.pushText(chat, chat, "warm up");
    await until(() => answerOf(chat, "warm up"));
    const sessionId = (await until(() => sessionOf(chat)))!;
    await idle(sessionId);
    const edits = markupEdits(chat).length;
    // The answer's next edit is held, so its last page's message is not known for a while.
    fake.delayNextAnswer("editMessageText", 2500);
    nextSuggestion = "Deploy to staging";
    fake.pushText(chat, chat, "hold the page");
    await until(() => nextMessageSuggestions()?.current(sessionId)?.text === "Deploy to staging");
    nextSuggestion = "";
    // The precondition: the suggestion is in, the answer's final page is not.
    expect(answerOf(chat, "hold the page")).toBeUndefined();
    // Withdrawn while the page is still on its way.
    fake.pushText(chat, chat, "moving on");
    await until(() => answerOf(chat, "moving on"), 8000);
    await until(() => answerOf(chat, "hold the page"), 8000);
    await idle(sessionId);
    await Bun.sleep(300);
    expect(markupEdits(chat).length).toBe(edits);
    expect(fake.sent(chat).some((m) => m.reply_markup)).toBe(false);
  });
});
