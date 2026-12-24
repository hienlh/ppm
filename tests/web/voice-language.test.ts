import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { browserLanguage, browserLocale, micLanguages } from "../../src/web/lib/voice-language";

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

  it("the chat mic takes the language chosen in Settings → Voice, else the browser's", () => {
    const english = { language: "en-GB" };
    expect(micLanguages("vi", english)).toEqual({ whisper: "vi", locale: "vi" });
    expect(micLanguages(null, english)).toEqual({ whisper: "en", locale: "en-GB" });
    expect(micLanguages(undefined, english)).toEqual({ whisper: "en", locale: "en-GB" });
    // "auto" is Whisper's; the browser's recogniser has no detect, so it keeps the browser's language.
    expect(micLanguages("auto", english)).toEqual({ whisper: "auto", locale: "en-GB" });
    expect(micLanguages("vi-VN", english)).toEqual({ whisper: "en", locale: "en-GB" }, "an invalid choice is no choice");
  });

  it("the chat box passes the chosen language to both mic engines", () => {
    const src = readFileSync(join(ROOT, "src/web/components/chat/message-input.tsx"), "utf8");
    expect(src).toContain("const voiceView = useVoiceMessageSettings(projectName).view;");
    expect(src).toContain("micLanguages(voiceView?.language)");
    expect(src).toContain("useVoiceInput({ lang: micLang.locale })");
    expect(src).toContain("useWhisperVoiceInput(micLang.whisper)");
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
