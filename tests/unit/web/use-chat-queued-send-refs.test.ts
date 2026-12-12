import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * `sendMessage` sends a chat message two ways: at once when the AI is idle, and queued (`queued: true`) while it works.
 * The composer clears its task chips on either, so a path that leaves `taskRefs` out drops them with no word; and an
 * Assistant chat reads what the device shows (`uiSummary`) with every message. Both payloads must carry both.
 */
describe("use-chat sendMessage payloads", () => {
  const source = readFileSync(join(import.meta.dir, "../../../src/web/hooks/use-chat.ts"), "utf8");
  const start = source.indexOf("const sendMessage = useCallback(");
  const body = source.slice(start, source.indexOf("const sendSuggestionFeedback", start));
  const payloads = body.split('type: "message",').slice(1).map((rest) => rest.slice(0, rest.indexOf("}));")));

  test("there are the two sends, queued and immediate", () => {
    expect(start).toBeGreaterThan(-1);
    expect(payloads.length).toBe(2);
    expect(payloads.filter((p) => p.includes("queued: true")).length).toBe(1);
  });

  test("both carry the task chips and the Assistant's screen summary", () => {
    for (const payload of payloads) {
      expect(payload).toContain("...(taskRefs ? { taskRefs } : {})");
      expect(payload).toContain("uiSummary: readUiSummary()");
      expect(payload).toContain("...(turnRefs ? { turnRefs } : {})");
    }
  });
});
