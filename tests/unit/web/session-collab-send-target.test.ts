import { describe, expect, test } from "bun:test";
import { messageExcerpt } from "../../../src/web/lib/session-collab-tool-call";

describe("messageExcerpt: what a waiting send card shows of the message", () => {
  test("only the first non-empty line, whitespace collapsed", () => {
    expect(messageExcerpt("\n\n  Please   review\tthe fix \nSecond line")).toBe("Please review the fix");
    expect(messageExcerpt("a\r\nb")).toBe("a");
  });

  test("a long line is cut to the limit with an ellipsis", () => {
    const out = messageExcerpt("x".repeat(300), 20);
    expect(out).toHaveLength(20);
    expect(out.endsWith("…")).toBe(true);
    expect(messageExcerpt("short", 20)).toBe("short");
  });

  test("a blank message has no excerpt", () => {
    expect(messageExcerpt("")).toBe("");
    expect(messageExcerpt(" \n \t")).toBe("");
  });
});
