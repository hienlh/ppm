import { describe, expect, it } from "bun:test";
import { waitingView, waitingLink, WAITING_FILTERS, type WaitingKind } from "../../src/web/components/assistant/waiting/window-model";
import { waitingSplit, isReportCard } from "../../src/web/stores/assistant-open-cards-store";
import type { AssistantCard } from "../../src/shared/assistant-cards";

const card = (id: string, kind: AssistantCard["kind"], projectName: string | null, status: AssistantCard["status"] = "open") => ({
  id, kind, projectName, status, createdAt: Number(id), payload: {}, title: id,
} as AssistantCard);
describe("Waiting window source and filters", () => {
  const cards = [card("1", "done", "alpha"), card("2", "needs_decision", "alpha"), card("3", "question", "beta"),
    card("4", "rules_change", "beta"), card("5", "urgent", null), card("6", "failed", null), card("7", "done", "alpha", "dismissed"),
    { ...card("8", "needs_decision", "alpha"), payload: { aboutTask: { taskId: "task" } } } as AssistantCard];
  it("each count equals exactly the matching view, across projects and kinds", () => {
    for (const project of [null, "alpha", "beta", "missing"]) {
      const all = waitingView(cards, project, null);
      const split = waitingSplit(all);
      expect(waitingView(cards, project, "decisions").length).toBe(split.decisions);
      expect(waitingView(cards, project, "reports").length).toBe(split.reports);
      for (const kind of Object.keys(WAITING_FILTERS) as WaitingKind[]) {
        const view = waitingView(cards, project, kind), parts = waitingSplit(view);
        expect(parts.decisions + parts.reports).toBe(view.length);
        expect(parts.reports).toBe(view.filter(isReportCard).length);
      }
    }
    expect(waitingView(cards, null, "tasks").map(c => c.id)).toEqual(["8"]);
    expect(waitingView(cards, null, null).map(c => c.id)).toEqual(["5", "1", "2", "3", "4", "6", "8"]);
  });
  it("deep links preserve project names and validate kind", () => {
    expect(waitingLink("/waiting", "?project=A+%26+B&kind=reports&card=abc")).toEqual({ project: "A & B", kind: "reports", card: "abc" });
    expect(waitingLink("/waiting", "?kind=unknown")?.kind).toBeNull();
    expect(waitingLink("/waiting/other", "")).toBeNull();
  });
});

// New arrivals must not bump older non-urgent work just because they are decisions.
it("urgent first, then oldest regardless of report or decision kind", () => {
  expect(waitingView([card("4", "urgent", "alpha"), card("2", "done", "alpha"), card("3", "needs_decision", "alpha"), card("1", "urgent", "alpha")], null, null).map(c => c.id)).toEqual(["1", "4", "2", "3"]);
});
