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
