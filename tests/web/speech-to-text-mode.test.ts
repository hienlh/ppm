/**
 * The web mic's default (ppm/156, the user's rule on card d5d6c1f8): the browser's recogniser for
 * every device with no saved choice, even with voice messages on; a saved choice always wins; the
 * Android app and Telegram voice messages are the server's and never read this device setting.
 */
import { describe, expect, it } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { initialVoiceEngine, micRecordsVoiceMessage } from "../../src/web/lib/speech-to-text-mode.ts";

describe("speech to text on the web", () => {
  it("dictates with the browser on a device with no saved choice, voice messages on or off", () => {
    const engine = initialVoiceEngine(undefined);
    expect(engine).toBe("browser");
    expect(micRecordsVoiceMessage({ voiceMessagesOn: true, engine, browserRecognizer: true })).toBe(false);
    expect(micRecordsVoiceMessage({ voiceMessagesOn: false, engine, browserRecognizer: true })).toBe(false);
    expect(initialVoiceEngine(null)).toBe("browser");
    expect(initialVoiceEngine("something old")).toBe("browser");
  });

  it("keeps a saved choice: PPM on this computer records a voice message for Whisper", () => {
    const engine = initialVoiceEngine("whisper");
    expect(engine).toBe("whisper");
    expect(micRecordsVoiceMessage({ voiceMessagesOn: true, engine, browserRecognizer: true })).toBe(true);
    expect(initialVoiceEngine("browser")).toBe("browser");
  });

  it("records for Whisper where the browser has no recogniser (Firefox), and never without voice messages", () => {
    expect(micRecordsVoiceMessage({ voiceMessagesOn: true, engine: "browser", browserRecognizer: false })).toBe(true);
    expect(micRecordsVoiceMessage({ voiceMessagesOn: false, engine: "whisper", browserRecognizer: true })).toBe(false);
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
  });
});
