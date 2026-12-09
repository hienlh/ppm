import { describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { createMemoryWaitNewsSource } from "../../../../src/services/assistant-wake/memory-wait-news-source.ts";
import { MEMORY_WAIT_HEADING, wakeNewsEntry } from "../../../../src/services/assistant-wake/wake-news-text.ts";
import { parseWakeNews, type WakeNewsNotice } from "../../../../src/shared/assistant-wake-news.ts";

const AT = Date.parse("2026-12-09T17:30:00Z");
const line = { key: "memwait:child-chat-1:1:1", sessionId: "child-chat-1", projectName: "demo", text: "Chat \"Build\" (child-chat-1): waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now", at: AT };

describe("memory-wait news for the Assistant", () => {
  it("is dropped while no Assistant session is bound, then queued for the main session once", () => {
    const source = createMemoryWaitNewsSource();
    source.add([line]);
    expect(source.size()).toBe(0);
    const scheduled: string[] = [];
    source.bind({ mainSession: () => "assistant-main-1", onNews: (id) => scheduled.push(id) });
    source.add([line]);
    source.add([line]);
    expect(scheduled).toEqual(["assistant-main-1", "assistant-main-1"]);
    expect(source.sessions()).toEqual(["assistant-main-1"]);
    expect(source.pending("someone-else-1")).toEqual([]);
    const items = source.pending("assistant-main-1");
    expect(items).toHaveLength(1);
    expect(items[0]!.urgent).toBeUndefined();
    expect(items[0]!.news).toEqual({ kind: "memory_wait", key: line.key, project: "demo", sessionId: "child-chat-1", at: AT, text: line.text });
    source.delivered("assistant-main-1", items, "");
    expect(source.size()).toBe(0);
    expect(source.sessions()).toEqual([]);
  });

  it("gives up a line after three failed turns", () => {
    const source = createMemoryWaitNewsSource();
    source.bind({ mainSession: () => "assistant-main-1", onNews: () => {} });
    source.add([line]);
    const items = source.pending("assistant-main-1");
    expect(source.failed("assistant-main-1", items, "x")).toBe(true);
    expect(source.failed("assistant-main-1", items, "x")).toBe(true);
    expect(source.failed("assistant-main-1", items, "x")).toBe(false);
    expect(source.size()).toBe(0);
  });

  it("crosses the chat boundary and reads as PPM's own news, apart from the managers'", () => {
    const notice: WakeNewsNotice = { kind: "memory_wait", key: line.key, project: "demo", sessionId: "child-chat-1", at: AT, text: line.text };
    expect(parseWakeNews([notice])).toEqual([notice]);
    expect(parseWakeNews([{ ...notice, text: undefined }])).toBeNull();
    const entry = wakeNewsEntry([notice])!;
    expect(entry.startsWith(MEMORY_WAIT_HEADING)).toBe(true);
    expect(entry).toContain("needs 12 GB free, 7.5 GB free now");
    expect(entry).toContain('(project "demo", at 2026-12-09T17:30:00.000Z)');
    expect(entry).not.toContain("Manager news");
  });
});
