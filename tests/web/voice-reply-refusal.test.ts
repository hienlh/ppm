/**
 * What Listen shows when no installed voice model reads an answer (ppm/177). The server ends the
 * stream with `{ error, status: 422, reason: "language", lang }` whoever opened it, so a Listen
 * that joined Auto-listen's reading gets the same line and the same message.
 */
import { describe, expect, it } from "bun:test";
import { languageName, streamErrorMessage } from "../../src/shared/voice-reply-events.ts";

describe("a stream that ends refused", () => {
  it("names the language no installed voice reads", () => {
    const line = { error: "No installed voice reads this answer's language (zh)", status: 422, reason: "language" as const, lang: "zh" };
    expect(streamErrorMessage(line)).toBe("No installed voice reads Chinese");
  });

  it("keeps the server's words for every other ending", () => {
    expect(streamErrorMessage({ error: "The answer could not be read aloud" })).toBe("The answer could not be read aloud");
    expect(streamErrorMessage({ error: "Voice replies are not installed on this host", reason: "not_installed", lang: "vi" }))
      .toBe("Voice replies are not installed on this host");
    expect(streamErrorMessage({ error: "x", reason: "language" })).toBe("x");
  });

  it("falls back to the code when the browser has no name for it", () => {
    expect(languageName("ja")).toBe("Japanese");
    expect(languageName("not a code")).toBe("not a code");
  });
});
