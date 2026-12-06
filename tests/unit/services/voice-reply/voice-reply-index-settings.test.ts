import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { _resetPpmDir } from "../../../../src/services/ppm-dir.ts";
import { deleteVoiceReplies, readVoiceReplies, recordVoiceReply, voiceRepliesDir } from "../../../../src/services/voice-reply/voice-reply-index.ts";
import { normalizeVoiceReplyConfig, isSpokenLanguage, voiceReplyCaption } from "../../../../src/shared/voice-reply-settings.ts";

let home: string;
const prevHome = process.env.PPM_HOME;

beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), "ppm-voice-reply-"));
  process.env.PPM_HOME = home;
  _resetPpmDir();
});

afterEach(() => {
  rmSync(home, { recursive: true, force: true });
  if (prevHome === undefined) delete process.env.PPM_HOME;
  else process.env.PPM_HOME = prevHome;
  _resetPpmDir();
});

describe("voice reply index", () => {
  const audio = () => {
    const dir = join(home, "uploads");
    mkdirSync(dir, { recursive: true });
    const p = join(dir, "abcd1234-voice-reply.ogg");
    writeFileSync(p, "ogg");
    return p;
  };

  it("records and reads a session's voice replies by turn", () => {
    const path = audio();
    recordVoiceReply("sess-1", "turn-a", { path, durationSec: 12.5, lang: "vi", sid: 0, createdAt: "2026-12-03T02:00:00Z" });
    recordVoiceReply("sess-1", "turn-b", { path, durationSec: 3, lang: "en", sid: 0, createdAt: "2026-12-03T02:01:00Z" });
    expect(Object.keys(readVoiceReplies("sess-1"))).toEqual(["turn-a", "turn-b"]);
    expect(readVoiceReplies("sess-1")["turn-a"]?.durationSec).toBe(12.5);
    expect(readVoiceReplies("other")).toEqual({});
  });

  it("drops an entry whose path is not a stored voice file", () => {
    mkdirSync(voiceRepliesDir(), { recursive: true });
    writeFileSync(join(voiceRepliesDir(), "sess-2.json"), JSON.stringify({ t: { path: "/etc/passwd", durationSec: 1, lang: "en", sid: 0, createdAt: "" } }));
    expect(readVoiceReplies("sess-2")).toEqual({});
  });

  it("never names a file outside its folder for an odd session id", () => {
    recordVoiceReply("../escape", "t", { path: audio(), durationSec: 1, lang: "en", sid: 0, createdAt: "" });
    expect(existsSync(join(home, "escape.json"))).toBe(false);
    expect(readVoiceReplies("../escape")).toEqual({});
  });

  it("deleting a session removes its index and audio", () => {
    const path = audio();
    recordVoiceReply("sess-3", "t", { path, durationSec: 1, lang: "en", sid: 0, createdAt: "" });
    deleteVoiceReplies("sess-3");
    expect(existsSync(path)).toBe(false);
    expect(readVoiceReplies("sess-3")).toEqual({});
  });

  it("deletes only audio in this PPM's own uploads folder, whatever the index names", () => {
    const elsewhere = join(home, "other", "uploads");
    mkdirSync(elsewhere, { recursive: true });
    const foreign = join(elsewhere, "abcd1234-voice-reply.ogg");
    writeFileSync(foreign, "ogg");
    recordVoiceReply("sess-4", "t", { path: foreign, durationSec: 1, lang: "en", sid: 0, createdAt: "" });
    deleteVoiceReplies("sess-4");
    expect(existsSync(foreign)).toBe(true);
    expect(readVoiceReplies("sess-4")).toEqual({});
  });
});

describe("voice reply settings", () => {
  it("defaults to off-until-chosen, after voice messages, F1, normal speed, high quality", () => {
    expect(normalizeVoiceReplyConfig(undefined)).toEqual({ when: "voice", sid: 0, speed: 1, quality: "high" });
  });

  it("keeps valid values and replaces invalid ones", () => {
    expect(normalizeVoiceReplyConfig({ enabled: true, when: "always", sid: 3, speed: 1.2, quality: "fast" }))
      .toEqual({ enabled: true, when: "always", sid: 3, speed: 1.2, quality: "fast" });
    expect(normalizeVoiceReplyConfig({ when: "sometimes", sid: 42, speed: 9, quality: "ultra", enabled: "yes" }))
      .toEqual({ when: "voice", sid: 0, speed: 1.3, quality: "high" });
    expect(normalizeVoiceReplyConfig({ speed: 0.1 }).speed).toBe(0.8);
  });

  it("knows Supertonic's languages and captions Vietnamese replies in Vietnamese", () => {
    expect(isSpokenLanguage("vi")).toBe(true);
    expect(isSpokenLanguage("en")).toBe(true);
    expect(isSpokenLanguage("zh")).toBe(false);
    expect(isSpokenLanguage(null)).toBe(false);
    expect(voiceReplyCaption("vi")).toContain("Giọng đọc AI");
    expect(voiceReplyCaption("fr")).toContain("AI voice");
  });
});
