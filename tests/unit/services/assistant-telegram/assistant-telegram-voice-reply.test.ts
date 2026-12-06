import { afterEach, describe, expect, it } from "bun:test";
import { deliverTelegramVoiceReply } from "../../../../src/services/assistant-telegram/assistant-telegram-voice-reply.ts";
import {
  anchorAnswerTurn, clearOwnAnswers, noteAnswerTurn, recordAnswerMessage, type AnswerTurn,
} from "../../../../src/services/assistant-telegram/assistant-telegram-own-answers.ts";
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
  it("sends the reply as a silent voice note under its answer's newest message, captioned as AI speech", async () => {
    const turn: AnswerTurn = { sessionId: "s1", trusted: true };
    noteAnswerTurn(turn);
    recordAnswerMessage("chat-1", 501, turn);
    const anchor = anchorAnswerTurn("s1", Date.now());
    // The answer's last page goes out after its turn ended; the next turn's answer after that.
    recordAnswerMessage("chat-1", 507, turn);
    const next: AnswerTurn = { sessionId: "s1", trusted: true };
    noteAnswerTurn(next);
    recordAnswerMessage("chat-1", 512, next);
    const { tasks, queue } = fakeQueue();
    expect(deliverTelegramVoiceReply(event({ anchor }), { queue, chatsFor: () => ["chat-1"], readAudio: () => new Uint8Array([1, 2, 3]) })).toBe(1);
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
    // A 5xx page may have been delivered as well; a rate limit is waited out.
    const bad = { sendVoice: async () => ({ ok: false, errorCode: 502, description: "Bad Gateway" }) };
    expect((await tasks[0]!.task.run(bad as never)).kind).toBe("failed");
    const limited = { sendVoice: async () => ({ ok: false, errorCode: 429, description: "Too Many Requests", retryAfter: 2 }) };
    expect((await tasks[0]!.task.run(limited as never)).kind).toBe("retry");
  });

  it("sends unthreaded rather than under another answer when its own is unknown", async () => {
    const other: AnswerTurn = { sessionId: "s1", trusted: true, createdAt: Date.now() - 60_000 };
    noteAnswerTurn(other);
    recordAnswerMessage("chat-1", 400, other);
    // That answer turn began before this turn's message: it is not this turn's.
    expect(anchorAnswerTurn("s1", Date.now())).toBeUndefined();
    const { tasks, queue } = fakeQueue();
    deliverTelegramVoiceReply(event(), { queue, chatsFor: () => ["chat-1"], readAudio: () => new Uint8Array([1]) });
    const calls: unknown[] = [];
    const client = { sendVoice: async (...args: unknown[]) => { calls.push(args); return { ok: true, result: { message_id: 1 } }; } };
    await tasks[0]!.task.run(client as never);
    expect((calls[0] as unknown[])[2]).toEqual({ silent: true });
  });
});
