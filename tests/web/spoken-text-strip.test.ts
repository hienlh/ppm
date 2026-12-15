/** TS `tests/unit/services/voice-reply/spoken-text.test.ts`, the `stripForSpeech` half: the rules moved to `src/shared/` so the browser voice reads by them too. */
import { describe, expect, it } from "bun:test";
import { leadingSentences, looksVietnamese, readableAsIs, stripForSpeech } from "../../src/shared/spoken-text-strip.ts";

describe("stripForSpeech", () => {
  it("drops code, tables, links' targets, paths, tool lines and PPM blocks", () => {
    const md = [
      "Hiểu là: BPM → PPM",
      "",
      "## Kết quả",
      "Dạ anh, em đã sửa xong **lỗi** trong `src/services/x.ts`. Xem [PR](https://github.com/a/b/pull/1).",
      "",
      "```ts",
      "const secret = 1;",
      "```",
      "| Cột | Giá trị |",
      "|---|---|",
      "| a | 1 |",
      "🔧 `read_file`",
      "<ppm-voice-hints-v1>misheard</ppm-voice-hints-v1>",
      "- Một việc nữa: chạy lại test ở C:\\Users\\PC\\ppm.",
    ].join("\n");
    const out = stripForSpeech(md);
    expect(out).not.toContain("Hiểu là");
    expect(out).not.toContain("const secret");
    expect(out).not.toContain("Giá trị");
    expect(out).not.toContain("read_file");
    expect(out).not.toContain("misheard");
    expect(out).not.toContain("https://");
    expect(out).not.toContain("src/services");
    expect(out).not.toContain("C:\\Users");
    expect(out).not.toContain("**");
    expect(out).toContain("Kết quả");
    expect(out).toContain("Dạ anh, em đã sửa xong lỗi trong");
    expect(out).toContain("Xem PR.");
    expect(out).toContain("Một việc nữa: chạy lại test ở");
  });

  it("reads an answer as it is only when short and free of digits and acronyms", () => {
    expect(readableAsIs("Dạ anh, em làm xong rồi ạ.")).toBe(true);
    expect(readableAsIs("PPM đã chạy lại.")).toBe(false);
    expect(readableAsIs("Còn 3 việc.")).toBe(false);
    expect(readableAsIs("a ".repeat(200))).toBe(false);
    expect(readableAsIs("")).toBe(false);
  });

  it("takes the opening sentences up to a limit, ending on a sentence", () => {
    const text = "Câu một ngắn. Câu hai dài hơn một chút nữa. Câu ba thì rất là dài và còn tiếp tục mãi không dừng lại.";
    expect(leadingSentences(text, 50)).toBe("Câu một ngắn. Câu hai dài hơn một chút nữa.");
    expect(leadingSentences("ngắn", 50)).toBe("ngắn");
  });

  it("tells Vietnamese by the letters only it uses", () => {
    expect(looksVietnamese("Dạ anh, em đã xong")).toBe(true);
    expect(looksVietnamese("Hello there, all done")).toBe(false);
    expect(looksVietnamese("C'est déjà fini")).toBe(false);
  });
});
