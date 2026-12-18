import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { browserLanguage, browserLocale } from "../../src/web/lib/voice-language";

const ROOT = join(import.meta.dir, "../..");

describe("the chat mic listens for the browser's language", () => {
  it("turns the browser's language into a Whisper code, or auto", () => {
    expect(browserLanguage({ language: "en-GB" })).toBe("en");
    expect(browserLanguage({ language: "vi-VN" })).toBe("vi");
    expect(browserLanguage({ language: "fr" })).toBe("fr");
    expect(browserLanguage({ language: "" })).toBe("auto");
    expect(browserLanguage({})).toBe("auto");
    expect(browserLanguage(undefined)).toBe("auto");
  });

  it("keeps the browser's own tag for its recogniser, en-US when it names none", () => {
    expect(browserLocale({ language: "vi-VN" })).toBe("vi-VN");
    expect(browserLocale({ language: "zh-Hant-TW" })).toBe("zh-Hant-TW");
    expect(browserLocale({ language: "" })).toBe("en-US");
    expect(browserLocale(undefined)).toBe("en-US");
  });

  it("no mic or voice setting falls back to one person's language", () => {
    for (const file of [
      "src/web/hooks/use-voice-input.ts",
      "src/web/hooks/use-whisper-voice-input.ts",
      "src/web/lib/voice-message-client.ts",
      "src/web/components/settings/whisper-test-panel.tsx",
    ]) {
      const src = readFileSync(join(ROOT, file), "utf8");
      expect(src).not.toContain('"vi-VN"');
      expect(src).not.toMatch(/(=|\?\?|:)\s*"vi"/);
    }
  });
});
