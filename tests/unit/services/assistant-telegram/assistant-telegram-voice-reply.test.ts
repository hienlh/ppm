import { afterEach, describe, expect, it } from "bun:test";
import { deliverTelegramVoiceReply } from "../../../../src/services/assistant-telegram/assistant-telegram-voice-reply.ts";
import { clearOwnAnswers, recordAnswerMessage } from "../../../../src/services/assistant-telegram/assistant-telegram-own-answers.ts";
import type { VoiceReplyReadyEvent } from "../../../../src/shared/voice-reply-events.ts";
import type { SendTask } from "../../../../src/services/assistant-telegram/assistant-telegram-send-queue.ts";

const event = (over: Partial<VoiceReplyReadyEvent> = {}): VoiceReplyReadyEvent => ({
  path: "/x/uploads/aa-voice-reply.ogg", durationSec: 12.4, lang: "vi", sid: 0, createdAt: "", sessionId: "s1",
  keys: ["voice:/x"], source: "telegram", telegramReady: true, ...over,
});

function fakeQueue() {
  const tasks: Array<{ chatId: string; task: SendTask }> = [];
  return { tasks, queue: { enqueue: (chatId: string, task: SendTask) => tasks.push({ chatId, task }) } as never };
}

afterEach(() => clearOwnAnswers());

describe("Telegram voice replies", () => {
  it("sends the reply as a silent voice note under the answer's newest message, captioned as AI speech", async () => {
    recordAnswerMessage("chat-1", 501, { sessionId: "s1", trusted: true });
    recordAnswerMessage("chat-1", 507, { sessionId: "s1", trusted: true });
    const { tasks, queue } = fakeQueue();
    expect(deliverTelegramVoiceReply(event(), { queue, chatsFor: () => ["chat-1"], readAudio: () => new Uint8Array([1, 2, 3]) })).toBe(1);
    const calls: unknown[] = [];
    const client = { sendVoice: async (...args: unknown[]) => { calls.push(args); return { ok: true, result: { message_id: 600 } }; } };
    expect(await tasks[0]!.task.run(client as never)).toEqual({ kind: "done" });
    const [chatId, voice, options] = calls[0] as [string, { durationSec: number; caption: string; filename: string }, { replyTo: number; silent: boolean }];
    expect(chatId).toBe("chat-1");
    expect(voice.durationSec).toBe(12.4);
    expect(voice.caption).toContain("Giọng đọc AI");
    expect(voice.filename).toBe("aa-voice-reply.ogg");
    expect(options).toEqual({ silent: true, replyTo: 507 });
  });

  it("sends nothing for a reply to a message typed in PPM, or one with no Ogg file", () => {
    const { tasks, queue } = fakeQueue();
    deliverTelegramVoiceReply(event({ source: "ws" }), { queue, chatsFor: () => ["chat-1"], readAudio: () => new Uint8Array([1]) });
    deliverTelegramVoiceReply(event({ telegramReady: false }), { queue, chatsFor: () => ["chat-1"], readAudio: () => new Uint8Array([1]) });
    expect(tasks).toHaveLength(0);
  });

  it("never sends a voice note twice when Telegram may already have it", async () => {
    const { tasks, queue } = fakeQueue();
    deliverTelegramVoiceReply(event(), { queue, chatsFor: () => ["chat-1"], readAudio: () => new Uint8Array([1]) });
    const client = { sendVoice: async () => ({ ok: false, errorCode: null, description: "timeout", maybeSent: true }) };
    expect((await tasks[0]!.task.run(client as never)).kind).toBe("failed");
  });
});
