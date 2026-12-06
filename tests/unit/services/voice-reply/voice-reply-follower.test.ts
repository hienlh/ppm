import { beforeEach, describe, expect, it } from "bun:test";
import { createChatLifecycle, type ChatLifecycle } from "../../../../src/services/chat-control/chat-lifecycle.ts";
import { startVoiceReplyFollower } from "../../../../src/services/voice-reply/voice-reply-follower.ts";
import { encodeVoicePart } from "../../../../src/shared/voice-message.ts";
import { encodeUserWords } from "../../../../src/shared/user-words-block.ts";
import type { VoiceReplyConfig } from "../../../../src/shared/voice-reply-settings.ts";
import { voiceReplyKeyForText, type VoiceReplyReadyEvent } from "../../../../src/shared/voice-reply-events.ts";

const SESSION = "s-1";
const VOICE_PATH = "/home/u/.ppm/uploads/ab12cd34-telegram-voice.ogg";
const voiceMessage = (transcript = "em xem giúp anh") => encodeVoicePart({ path: VOICE_PATH, durationSec: 4, transcript });

let lifecycle: ChatLifecycle;
let config: VoiceReplyConfig;
let built: Array<{ answer: string; hintLang?: string }>;
let emitted: VoiceReplyReadyEvent[];
let records: Array<{ key: string }>;
let synthCalls: number;

beforeEach(() => {
  lifecycle = createChatLifecycle();
  config = { enabled: true, when: "voice", sid: 0, speed: 1, quality: "high" };
  built = [];
  emitted = [];
  records = [];
  synthCalls = 0;
  startVoiceReplyFollower({
    lifecycle,
    settings: () => config,
    installed: () => true,
    build: async (input) => { built.push(input); return { lang: "vi", text: "Dạ anh, em xong rồi.", via: "direct" }; },
    synth: async () => { synthCalls++; return { path: "/home/u/.ppm/uploads/99887766-voice-reply.ogg", mime: "audio/ogg", durationSec: 3.24, synthMs: 700 }; },
    steps: () => 8,
    spokenLanguage: () => "vi",
    resolveTurnId: async () => "turn-42",
    record: (_s, key) => { records.push({ key }); },
    emit: (e) => { emitted.push(e); },
    defer: (work) => work(),
    now: () => new Date("2026-12-03T03:00:00Z"),
  });
});

async function turn(text: string, opts: { origin?: "ws" | "telegram" | "schedule"; outcome?: "done" | "stopped"; answer?: string[]; traceOrigin?: "scheduler" } = {}) {
  lifecycle.emit("user_message", {
    sessionId: SESSION, text, origin: opts.origin ?? "telegram", imageCount: 0, projectName: "__assistant__", providerId: "claude",
    ...(opts.traceOrigin ? { traceOrigin: opts.traceOrigin } : {}),
  });
  for (const content of opts.answer ?? ["Dạ anh, ", "em xong rồi."]) lifecycle.emit("stream", { sessionId: SESSION, event: { type: "text", content } });
  lifecycle.emit("stream", { sessionId: SESSION, event: { type: "text", content: "subagent says hi", parentToolUseId: "t1" } });
  lifecycle.emit("turn_ended", { sessionId: SESSION, outcome: opts.outcome ?? "done", projectName: "__assistant__", providerId: "claude" });
  await Bun.sleep(5);
}

describe("voice reply follower", () => {
  it("reads the answer to the user's voice message aloud and announces it under both keys", async () => {
    await turn(voiceMessage());
    expect(built).toEqual([{ answer: "Dạ anh, em xong rồi.", sessionId: SESSION, hintLang: "vi" } as never]);
    expect(records.map((r) => r.key)).toEqual([`voice:${VOICE_PATH}`, "turn:turn-42", voiceReplyKeyForText("Dạ anh, em xong rồi.")]);
    expect(emitted).toHaveLength(1);
    expect(emitted[0]).toMatchObject({ sessionId: SESSION, source: "telegram", telegramReady: true, lang: "vi", durationSec: 3.2, sid: 0 });
  });

  it("says nothing after a typed message unless set to every message", async () => {
    await turn("just typed");
    expect(synthCalls).toBe(0);
    config = { ...config, when: "always" };
    await turn("just typed", { origin: "ws" });
    expect(synthCalls).toBe(1);
    expect(emitted[0]!.source).toBe("ws");
    expect(records.map((r) => r.key)).toEqual(["turn:turn-42", voiceReplyKeyForText("Dạ anh, em xong rồi.")]);
  });

  it("stores a typed message's reply under a key the answer still on screen can work out", async () => {
    // The answer streamed in two text pieces; the chat shows them as two messages joined by a blank
    // line and has no turn id until history is read back. Before the text key, this reply was only
    // under `turn:` and appeared after a reload.
    config = { ...config, when: "always" };
    await turn("typed on a plane", { origin: "ws", answer: ["Dạ anh,", " em xong rồi."] });
    const onScreen = ["Dạ anh,", "em xong rồi."].join("\n\n");
    expect(records.map((r) => r.key)).toContain(voiceReplyKeyForText(onScreen));
    expect(emitted[0]!.keys).toContain(voiceReplyKeyForText(onScreen));
  });

  it("never reads a stopped turn, a schedule's prompt, a script's message or a forwarded card reply", async () => {
    await turn(voiceMessage(), { outcome: "stopped" });
    await turn(voiceMessage(), { origin: "schedule" });
    await turn(voiceMessage(), { origin: "ws", traceOrigin: "scheduler" });
    config = { ...config, when: "always" };
    await turn(encodeUserWords("OK, làm đi", { channel: "telegram", at: "2026-12-03T02:59:00Z" }));
    expect(synthCalls).toBe(0);
  });

  it("does nothing while switched off or not installed", async () => {
    config = { ...config, enabled: false };
    await turn(voiceMessage());
    expect(synthCalls).toBe(0);
  });

  it("follows only a message that opens a turn in an idle chat", async () => {
    lifecycle.emit("user_message", { sessionId: SESSION, text: "first", origin: "ws", imageCount: 0, projectName: "p", providerId: "claude" });
    lifecycle.emit("stream", { sessionId: SESSION, event: { type: "text", content: "working…" } });
    // A voice message arriving mid-turn joins the running turn: its answer is not its own.
    lifecycle.emit("user_message", { sessionId: SESSION, text: voiceMessage(), origin: "telegram", imageCount: 0, projectName: "p", providerId: "claude" });
    lifecycle.emit("turn_ended", { sessionId: SESSION, outcome: "done", projectName: "p", providerId: "claude" });
    await Bun.sleep(5);
    expect(synthCalls).toBe(0);
  });
});

describe("voice reply follower: read piece by piece", () => {
  it("announces the stream once, passes each piece on, and a Listen press meanwhile follows the same stream", async () => {
    const lc = createChatLifecycle();
    const started: Array<{ streamId: string; keys: string[] }> = [];
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    startVoiceReplyFollower({
      lifecycle: lc,
      settings: () => ({ enabled: true, when: "always", sid: 0, speed: 1, quality: "high" }),
      installed: () => true,
      build: async () => ({ lang: "vi", text: "Câu một. Câu hai.", via: "direct" }),
      synth: async (input) => {
        input.onChunk?.(new Uint8Array([1, 0]), 44100);
        await gate;
        input.onChunk?.(new Uint8Array([2, 0]), 44100);
        return { path: "/u/uploads/14-voice-reply.ogg", mime: "audio/ogg", durationSec: 2, synthMs: 1, firstChunkMs: 300 };
      },
      steps: () => 8,
      spokenLanguage: () => undefined,
      record: () => {},
      emit: () => {},
      emitStarted: (e) => started.push(e),
      defer: (work) => work(),
    });
    lc.emit("user_message", { sessionId: "s-stream", text: "đọc giúp anh", origin: "ws", imageCount: 0, projectName: "p", providerId: "claude" });
    lc.emit("stream", { sessionId: "s-stream", event: { type: "text", content: "Câu một. Câu hai." } });
    lc.emit("turn_ended", { sessionId: "s-stream", outcome: "done", projectName: "p", providerId: "claude" });
    await Bun.sleep(5);
    expect(started).toHaveLength(1);
    expect(started[0]!.keys).toContain(voiceReplyKeyForText("Câu một. Câu hai."));
    // Listen pressed now: the route asks for this answer's stream and gets the running one.
    const { startReplyStream } = await import("../../../../src/services/voice-reply/voice-reply-stream.ts");
    const pressed = startReplyStream("s-stream", voiceReplyKeyForText("Câu một. Câu hai."), async () => null);
    expect(pressed.isNew).toBe(false);
    expect(pressed.stream.id).toBe(started[0]!.streamId);
    release();
    expect(await pressed.stream.result).toMatchObject({ entry: { path: "/u/uploads/14-voice-reply.ogg" } });
  });
});

describe("voice reply follower: the text key and what was already made", () => {
  function follower(opts: { existing?: boolean } = {}) {
    const lc = createChatLifecycle();
    const keys: string[] = [];
    const answers: string[] = [];
    let made = 0;
    startVoiceReplyFollower({
      lifecycle: lc,
      settings: () => ({ enabled: true, when: "always", sid: 0, speed: 1, quality: "high" }),
      installed: () => true,
      build: async (input) => { answers.push(input.answer); return { lang: "vi", text: "Dạ.", via: "direct" }; },
      synth: async () => { made++; return { path: "/u/uploads/13-voice-reply.ogg", mime: "audio/ogg", durationSec: 1, synthMs: 1 }; },
      steps: () => 8,
      spokenLanguage: () => undefined,
      record: (_s, key) => { keys.push(key); },
      existing: () => (opts.existing ? { path: "/u/uploads/pressed.ogg", durationSec: 1, lang: "vi", sid: 0, createdAt: "" } : undefined),
      emit: () => {},
      defer: (work) => work(),
    });
    const send = (text: string) => lc.emit("user_message", { sessionId: SESSION, text, origin: "ws", imageCount: 0, projectName: "p", providerId: "claude" });
    const say = (content: string) => lc.emit("stream", { sessionId: SESSION, event: { type: "text", content } });
    const end = () => lc.emit("turn_ended", { sessionId: SESSION, outcome: "done", projectName: "p", providerId: "claude" });
    return { keys, answers, made: () => made, send, say, end };
  }

  it("keys a long answer by all of it, as the chat does, and reads only its first 12,000 characters", async () => {
    const f = follower();
    const long = "Một câu trả lời rất dài. ".repeat(800); // ~20,000 characters
    f.send("tóm tắt giúp anh");
    f.say(long);
    f.end();
    await Bun.sleep(5);
    expect(f.keys).toContain(voiceReplyKeyForText(long));
    expect(f.answers[0]!.length).toBeLessThanOrEqual(12_000);
  });

  it("after a message pushed into the running turn, keys only the answer shown under it", async () => {
    const f = follower();
    f.send("việc một");
    f.say("Phần trả lời việc một.");
    f.send("thêm việc hai");
    f.say("Phần trả lời việc hai.");
    f.end();
    await Bun.sleep(5);
    expect(f.keys).toContain(voiceReplyKeyForText("Phần trả lời việc hai."));
  });

  it("makes nothing when Listen already made this answer's reply", async () => {
    const f = follower({ existing: true });
    f.send("gõ tay");
    f.say("Dạ anh.");
    f.end();
    await Bun.sleep(5);
    expect(f.made()).toBe(0);
  });
});

describe("voice reply follower: which answer a reply belongs to", () => {
  it("names the turn and the Telegram answer as the turn ends, not once the audio exists", async () => {
    const lc = createChatLifecycle();
    let newestTurn = "turn-A";
    let releaseSynth!: () => void;
    const synthGate = new Promise<void>((r) => { releaseSynth = r; });
    const got: VoiceReplyReadyEvent[] = [];
    const keys: string[] = [];
    startVoiceReplyFollower({
      lifecycle: lc,
      settings: () => ({ enabled: true, when: "voice", sid: 0, speed: 1, quality: "high" }),
      installed: () => true,
      build: async () => ({ lang: "vi", text: "Dạ.", via: "direct" }),
      synth: async () => { await synthGate; return { path: "/u/uploads/11-voice-reply.ogg", mime: "audio/ogg", durationSec: 1, synthMs: 1 }; },
      steps: () => 8,
      spokenLanguage: () => undefined,
      resolveTurnId: async () => newestTurn,
      captureAnchor: (sessionId) => `anchor-of-${sessionId}-${newestTurn}`,
      record: (_s, key) => { keys.push(key); },
      emit: (e) => { got.push(e); },
      defer: (work) => work(),
    });
    lc.emit("user_message", { sessionId: SESSION, text: voiceMessage(), origin: "telegram", imageCount: 0, projectName: "p", providerId: "claude" });
    lc.emit("stream", { sessionId: SESSION, event: { type: "text", content: "Dạ anh." } });
    lc.emit("turn_ended", { sessionId: SESSION, outcome: "done", projectName: "p", providerId: "claude" });
    // The user's next message has a turn of its own before the first reply is read aloud.
    newestTurn = "turn-B";
    releaseSynth();
    await Bun.sleep(5);
    expect(keys).toEqual([`voice:${VOICE_PATH}`, "turn:turn-A", voiceReplyKeyForText("Dạ anh.")]);
    expect(got[0]!.anchor).toBe(`anchor-of-${SESSION}-turn-A`);
  });

  it("a message that never got a turn going stops blocking the next one after a while", async () => {
    const lc = createChatLifecycle();
    let clock = Date.parse("2026-12-03T03:00:00Z");
    let calls = 0;
    startVoiceReplyFollower({
      lifecycle: lc,
      settings: () => ({ enabled: true, when: "voice", sid: 0, speed: 1, quality: "high" }),
      installed: () => true,
      build: async () => ({ lang: "vi", text: "Dạ.", via: "direct" }),
      synth: async () => { calls++; return { path: "/u/uploads/12-voice-reply.ogg", mime: "audio/ogg", durationSec: 1, synthMs: 1 }; },
      steps: () => 8,
      spokenLanguage: () => undefined,
      record: () => {},
      emit: () => {},
      defer: (work) => work(),
      now: () => new Date(clock),
    });
    // Refused: no stream, no turn end.
    lc.emit("user_message", { sessionId: SESSION, text: "refused", origin: "ws", imageCount: 0, projectName: "p", providerId: "claude" });
    clock += 3 * 60 * 1000;
    lc.emit("user_message", { sessionId: SESSION, text: voiceMessage(), origin: "telegram", imageCount: 0, projectName: "p", providerId: "claude" });
    lc.emit("stream", { sessionId: SESSION, event: { type: "text", content: "Dạ anh." } });
    lc.emit("turn_ended", { sessionId: SESSION, outcome: "done", projectName: "p", providerId: "claude" });
    await Bun.sleep(5);
    expect(calls).toBe(1);
  });
});
