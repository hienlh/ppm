import { describe, expect, it } from "bun:test";
import type { AssistantCard } from "../../src/shared/assistant-cards";
import { applyOpenCard, waitingSplit } from "../../src/web/stores/assistant-open-cards-store";
import { waitingView } from "../../src/web/components/assistant/waiting/window-model";
import { ppmToolHasOwnLine, ppmToolSummary } from "../../src/web/lib/ppm-tool-call";

const card = (state: "pending" | "result" | "closed"): AssistantCard => ({
  id: "card", kind: "needs_decision", status: "answered", title: "Review draft", projectName: "project",
  createdAt: 1, payload: {}, answer: { approved: false },
  replyRequests: [{ id: "reply", cardId: "card", reply: "Please revise", state, result: "Revised", unread: true, createdAt: 2, updatedAt: 3 }],
} as unknown as AssistantCard);

describe("Durable replies in Waiting", () => {
  it("closed cards leave Waiting for every reply state; history does not reopen decisions", () => {
    for (const status of ["answered", "dismissed", "resolved"] as const) {
      for (const state of ["pending", "result", "blocked", "closed"] as const) {
        const c = { ...card(state as "pending"), status } as AssistantCard;
        expect(applyOpenCard([c], c)).toEqual([]);
        expect(waitingView([c], null, null)).toEqual([]);
        expect(waitingSplit([c])).toEqual({ decisions: 0, reports: 0 });
      }
    }
    const report = { ...card("result"), status: "open", kind: "done" } as AssistantCard;
    expect(waitingSplit([report])).toEqual({ decisions: 0, reports: 1 });
    expect(applyOpenCard([], report)).toEqual([report]);
    const decision = { ...card("closed"), status: "open" } as AssistantCard;
    expect(applyOpenCard([], decision)).toEqual([decision]);
  });
  it("provides a readable tool card in running, done and failed states", () => {
    expect(ppmToolHasOwnLine("report_reply")).toBe(true);
    for (const state of [{ isError: false }, { output: '{"changed":true}', isError: false }, { output: "No such reply", isError: true }]) {
      const summary = ppmToolSummary("mcp__ppm-sessions__report_reply", { card: "abcdef123", body: "Revised draft ready", outcome: "result" }, state);
      expect(summary?.label).toMatch(/Repl/);
      expect(summary?.detail).toContain("abcdef12");
      expect(summary?.detail).toContain("Revised draft ready");
    }
  });
});
