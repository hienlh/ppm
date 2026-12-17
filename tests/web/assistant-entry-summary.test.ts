/**
 * The one Assistant entry's numbers: the total capped at 99+, and the dot that is the most urgent
 * thing inside (red = an urgent card, amber = a decision waits, none = only reports and replies).
 */
import { describe, expect, it } from "bun:test";
import {
  assistantDotLevel, assistantEntryLabel, assistantEntryWords, assistantTotalText, countUrgentCards, summarizeAssistantEntry,
} from "../../src/web/lib/assistant-entry-summary";
import type { AssistantCard, AssistantWaiting } from "../../src/shared/assistant-cards";

const card = (id: string, kind: string, status = "open", createdAt = 1): AssistantCard =>
  ({ id, kind, status, createdAt, updatedAt: createdAt, projectName: "ppm", title: id, body: "", payload: {} }) as unknown as AssistantCard;
const waiting = (total: number, decisions: number, reports: number, replies = 0): AssistantWaiting =>
  ({ total, byProject: {}, decisions, reports, ...(replies ? { replies } : {}) });

describe("assistantTotalText", () => {
  it("caps the total at 99+ and leaves smaller totals exact", () => {
    expect(assistantTotalText(0)).toBe("0");
    expect(assistantTotalText(7)).toBe("7");
    expect(assistantTotalText(99)).toBe("99");
    expect(assistantTotalText(100)).toBe("99+");
    expect(assistantTotalText(120)).toBe("99+");
  });
});

describe("assistantDotLevel", () => {
  it("is red for an urgent card, amber for a decision, none for reports and replies only", () => {
    expect(assistantDotLevel(1, 1)).toBe("red");
    expect(assistantDotLevel(4, 40)).toBe("red");
    expect(assistantDotLevel(0, 2)).toBe("amber");
    expect(assistantDotLevel(0, 0)).toBe("none");
  });
});

describe("summarizeAssistantEntry", () => {
  it("reads the three-way split the other waiting surfaces read, with no new count", () => {
    const s = summarizeAssistantEntry(waiting(120, 40, 62, 18), [card("u", "urgent"), card("d", "needs_decision")], true);
    expect(s).toMatchObject({ total: 120, decisions: 40, replies: 18, reports: 62, urgent: 1, level: "red", unseen: true });
  });

  it("shows no dot and no unseen line at 0, whatever the card list still says", () => {
    const s = summarizeAssistantEntry(waiting(0, 0, 0), [card("u", "urgent")], true);
    expect(s).toMatchObject({ total: 0, urgent: 0, level: "none", unseen: false });
  });

  it("is amber with a decision and no urgent card, and none with only reports and replies", () => {
    expect(summarizeAssistantEntry(waiting(3, 2, 1), [card("d", "needs_decision")], false).level).toBe("amber");
    expect(summarizeAssistantEntry(waiting(5, 0, 3, 2), [card("r", "done")], false).level).toBe("none");
  });

  it("does not turn red for a closed urgent card, nor claim more urgent decisions than decisions", () => {
    expect(summarizeAssistantEntry(waiting(2, 2, 0), [card("u", "urgent", "dismissed")], false).level).toBe("amber");
    expect(summarizeAssistantEntry(waiting(1, 1, 0), [card("a", "urgent"), card("b", "urgent")], false).urgent).toBe(1);
    expect(countUrgentCards([card("a", "urgent"), card("b", "urgent", "answered"), card("c", "approval")])).toBe(1);
    expect(countUrgentCards(null)).toBe(0);
  });

  it("falls back to everything-is-a-decision from a server that sends no split", () => {
    const s = summarizeAssistantEntry({ total: 4, byProject: {} }, null, false);
    expect(s).toMatchObject({ total: 4, decisions: 4, reports: 0, replies: 0, level: "amber" });
  });
});

describe("labels", () => {
  it("says the counts in words, singular and plural, and adds the shortcut", () => {
    const s = summarizeAssistantEntry(waiting(5, 3, 1, 1), [card("u", "urgent")], false);
    expect(assistantEntryWords(s)).toBe("3 to decide · 1 waiting for result · 1 report");
    expect(assistantEntryLabel(s, "Ctrl+J")).toBe("PPM Assistant · 3 to decide · 1 waiting for result · 1 report · 1 urgent (Ctrl+J)");
    expect(assistantEntryLabel(summarizeAssistantEntry(waiting(0, 0, 0), null, false))).toBe("PPM Assistant");
  });
});
