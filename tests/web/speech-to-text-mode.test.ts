/**
 * The web mic's default: chosen by the machine unless the device chose. Whisper on the host when it is installed,
 * the browser's recogniser (with a hint to install Whisper) when it is not, the device's saved choice always.
 * The Android app and Telegram voice messages are the server's and never read this device setting.
 */
import { describe, expect, it } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import {
  effectiveVoiceEngine, micRecordsVoiceMessage, savedVoiceEngine, shouldSuggestWhisper, type MicFacts,
} from "../../src/web/lib/speech-to-text-mode.ts";

const facts = (f: Partial<MicFacts>): MicFacts => ({ saved: null, whisperReady: undefined, browserRecognizer: true, ...f });

describe("speech to text on the web", () => {
  it("uses Whisper on the host when it is installed and the device never chose", () => {
    const f = facts({ whisperReady: true });
    expect(effectiveVoiceEngine(f)).toBe("whisper");
    expect(micRecordsVoiceMessage({ voiceMessagesOn: true, engine: effectiveVoiceEngine(f) })).toBe(true);
    expect(micRecordsVoiceMessage({ voiceMessagesOn: false, engine: effectiveVoiceEngine(f) })).toBe(false);
    expect(shouldSuggestWhisper(f)).toBe(false);
  });

  it("dictates with the browser, and suggests Whisper, when it is not installed and the device never chose", () => {
    const f = facts({ whisperReady: false });
    expect(effectiveVoiceEngine(f)).toBe("browser");
    expect(micRecordsVoiceMessage({ voiceMessagesOn: true, engine: effectiveVoiceEngine(f) })).toBe(false);
    expect(shouldSuggestWhisper(f)).toBe(true);
    // Until the host has answered nothing is known: the browser dictates and no hint is shown yet.
    expect(effectiveVoiceEngine(facts({}))).toBe("browser");
    expect(shouldSuggestWhisper(facts({}))).toBe(false);
  });

  it("keeps what the device chose, whatever the machine has", () => {
    expect(effectiveVoiceEngine(facts({ saved: "browser", whisperReady: true }))).toBe("browser");
    expect(effectiveVoiceEngine(facts({ saved: "whisper", whisperReady: true }))).toBe("whisper");
    expect(shouldSuggestWhisper(facts({ saved: "browser", whisperReady: false }))).toBe(false);
    expect(savedVoiceEngine("whisper")).toBe("whisper");
    expect(savedVoiceEngine("browser")).toBe("browser");
    expect(savedVoiceEngine(undefined)).toBeNull();
    expect(savedVoiceEngine("something old")).toBeNull();
  });

  it("falls back to the engine that can work", () => {
    // Firefox: no recogniser, so it records for Whisper, chosen or not, and there is no browser engine to suggest away from.
    expect(effectiveVoiceEngine(facts({ browserRecognizer: false }))).toBe("whisper");
    expect(effectiveVoiceEngine(facts({ saved: "browser", browserRecognizer: false, whisperReady: true }))).toBe("whisper");
    expect(shouldSuggestWhisper(facts({ browserRecognizer: false, whisperReady: false }))).toBe(false);
    // A saved "PPM on this computer" whose Whisper was removed dictates with the browser until it is back.
    expect(effectiveVoiceEngine(facts({ saved: "whisper", whisperReady: false }))).toBe("browser");
    expect(effectiveVoiceEngine(facts({ saved: "whisper", whisperReady: undefined }))).toBe("whisper");
  });

  it("is a browser setting only: the server (Android app, Telegram voice messages) never reads it", () => {
    const root = join(import.meta.dir, "../../ppm-server/src");
    const hits: string[] = [];
    const walk = (dir: string) => {
      for (const name of readdirSync(dir)) {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) walk(path);
        else if (name.endsWith(".rs") && /voiceEngine|voice_engine/.test(readFileSync(path, "utf8"))) hits.push(path);
      }
    };
    walk(root);
    expect(hits).toEqual([]);
    // Walks every Rust source file: slow on a busy disk.
  }, 60_000);
});
