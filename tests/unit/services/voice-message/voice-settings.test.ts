import { afterEach, describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { configService } from "../../../../src/services/config.service.ts";
import { appendLearnedWords } from "../../../../src/services/voice-message/voice-learned-store.ts";
import {
  normalizeVoiceConfig, readVoiceSettings, updateVoiceSettings, VOICE_LIMITS, vocabularyOf, voiceMessagesEnabled,
} from "../../../../src/services/voice-message/voice-settings.ts";

const AT = "2026-11-20T10:00:00.000Z";
/**
 * A row with nothing chosen: every switch at its default, self-learning not chosen. Its language is
 * `vi` because a row with no language was saved before the setting existed, when PPM always sent
 * `vi`; a new install's row says `auto` (DEFAULT_CONFIG).
 */
const DEFAULTS = {
  review_before_send: true, transcript_fix: { composer: "hints", telegram: "hints" }, learn_auto_vocabulary: true, learn_from_cleanup: true, learn_from_chat: true,
  weekly_summary: true, vietnamese_fixes: true, words: [], projects: {}, language: "vi",
};

afterEach(() => configService.set("voice_message", { review_before_send: true, words: [], projects: {} }));

describe("voice language", () => {
  it("keeps auto or a two-letter code, and reads a row saved before the setting as vi", () => {
    expect(normalizeVoiceConfig({ language: "auto" }).language).toBe("auto");
    expect(normalizeVoiceConfig({ language: "en" }).language).toBe("en");
    expect(normalizeVoiceConfig({ language: "english" }).language).toBe("vi");
    expect(normalizeVoiceConfig({ review_before_send: false }).language).toBe("vi");
  });

  it("is changed from Settings, and a bad value changes nothing", () => {
    expect(updateVoiceSettings({ language: "auto" }).language).toBe("auto");
    expect(updateVoiceSettings({ language: "Vietnamese" }).language).toBe("auto");
    expect(updateVoiceSettings({ language: "ja" }).language).toBe("ja");
  });
});

describe("normalizeVoiceConfig", () => {
  it("gives the defaults for anything that is not an object", () => {
    for (const raw of [undefined, null, "x", 3, []]) {
      expect(normalizeVoiceConfig(raw)).toEqual(DEFAULTS);
    }
  });

  it("sends both surfaces as heard with hints unless a surface says haiku, whatever the old single switch said", () => {
    const both = { composer: "hints", telegram: "hints" };
    expect(normalizeVoiceConfig({ review_before_send: true, words: [], projects: {} }).transcript_fix).toEqual(both);
    // The old switch was written into nearly every row, so it says nothing about the user's choice now.
    expect(normalizeVoiceConfig({ cleanup_enabled: true }).transcript_fix).toEqual(both);
    expect(normalizeVoiceConfig({ transcript_fix: { telegram: "haiku", composer: "tidy", extra: "haiku" } }).transcript_fix)
      .toEqual({ composer: "hints", telegram: "haiku" });
    expect(normalizeVoiceConfig({ transcript_fix: "haiku" }).transcript_fix).toEqual(both);
  });

  it("changes one surface at a time, and the older single switch changes both", () => {
    configService.set("voice_message", {});
    expect(updateVoiceSettings({ transcriptFix: { telegram: "haiku" } }).transcript_fix).toEqual({ composer: "hints", telegram: "haiku" });
    expect(updateVoiceSettings({ cleanupEnabled: true }).transcript_fix).toEqual({ composer: "haiku", telegram: "haiku" });
    expect(updateVoiceSettings({ cleanupEnabled: false }).transcript_fix).toEqual({ composer: "hints", telegram: "hints" });
    // A value that is neither choice changes nothing.
    expect(updateVoiceSettings({ transcriptFix: { composer: "tidy" as never } }).transcript_fix.composer).toBe("hints");
  });

  it("keeps enabled only when it is a boolean, and review on unless it is false", () => {
    expect(normalizeVoiceConfig({ enabled: "yes", review_before_send: "no" })).toEqual(DEFAULTS);
    expect(normalizeVoiceConfig({ enabled: false, review_before_send: false })).toMatchObject({ enabled: false, review_before_send: false });
  });

  it("trims, dedupes without case, drops bad words and caps the global list", () => {
    const words = ["  Hono ", "hono", "", 5, "x".repeat(61), "a  b", ...Array.from({ length: 400 }, (_, i) => `w${i}`)];
    const config = normalizeVoiceConfig({ words });
    expect(config.words.slice(0, 2)).toEqual(["Hono", "a b"]);
    expect(config.words).toHaveLength(VOICE_LIMITS.globalWords);
  });

  it("caps project words and keeps the newest learned entries, dropping malformed ones", () => {
    const learned = [
      { word: "bad", from: "x", at: "not a date" },
      { word: "", from: "x", at: AT },
      ...Array.from({ length: 250 }, (_, i) => ({ word: `L${i}`, from: `l${i}`, at: AT })),
    ];
    const config = normalizeVoiceConfig({ projects: { ppm: { words: Array.from({ length: 350 }, (_, i) => `p${i}`), learned }, "": {}, bad: 3 } });
    expect(Object.keys(config.projects)).toEqual(["ppm"]);
    expect(config.projects.ppm!.words).toHaveLength(VOICE_LIMITS.projectWords);
    expect(config.projects.ppm!.learned).toHaveLength(VOICE_LIMITS.learned);
    expect(config.projects.ppm!.learned.at(-1)!.word).toBe("L249");
    expect(config.projects.ppm!.learned[0]!.word).toBe("L50");
  });

  it("looks projects up by own key only, so a project named like an Object member has no words of its own", () => {
    const config = normalizeVoiceConfig({ words: ["Bun"], projects: JSON.parse('{"__proto__": {"words": ["evil"]}, "ppm": {"words": ["Hono"]}}') });
    expect(Object.getPrototypeOf(config.projects)).toBe(Object.prototype);
    expect(Object.keys(config.projects)).toEqual(["ppm"]);
    for (const name of ["constructor", "toString", "hasOwnProperty", "__proto__"]) {
      expect(vocabularyOf(config, name)).toEqual(["Bun"]);
    }
    expect(vocabularyOf(config, "ppm")).toEqual(["Hono", "Bun"]);
  });
});

describe("reading and writing the row", () => {
  it("reads a hand-broken row safely and treats a missing answer as off", () => {
    configService.set("voice_message", { words: "nope", projects: [] } as never);
    expect(readVoiceSettings()).toEqual(DEFAULTS);
    expect(voiceMessagesEnabled()).toBe(false);
  });

  it("applies a patch and leaves out what it does not name", () => {
    updateVoiceSettings({ enabled: true, words: ["Bun"] });
    updateVoiceSettings({ project: "ppm", projectWords: ["Hono", "hono"] });
    const config = readVoiceSettings();
    expect(config).toMatchObject({ enabled: true, review_before_send: true, words: ["Bun"] });
    expect(config.projects.ppm).toEqual({ words: ["Hono"], learned: [] });
    expect(voiceMessagesEnabled()).toBe(true);
  });

  it("learns only words no list holds yet, and forgets a learned one on request", () => {
    updateVoiceSettings({ words: ["Bun"], project: "ppm", projectWords: ["Hono"] });
    const added = appendLearnedWords("ppm", [
      { word: "bun", from: "bân", at: AT },
      { word: "Zustand", from: "du tan", at: AT },
      { word: "zustand", from: "zu", at: AT },
    ]);
    expect(added.map((l) => l.word)).toEqual(["Zustand"]);
    expect(vocabularyOf(readVoiceSettings(), "ppm")).toEqual(["Hono", "Zustand", "Bun"]);
    updateVoiceSettings({ project: "ppm", removeLearned: ["ZUSTAND"] });
    expect(readVoiceSettings().projects.ppm!.learned).toEqual([]);
  });
});
