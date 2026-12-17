import { describe, expect, it } from "bun:test";
import {
  groupWaitingRows, orderedWaitingRows, rowTime, shortSpan, typeCounts, waitedLabel, waitingGroupOf, waitingShortcut, waitingSummary, isExtraKind, ACT_KEYS,
} from "../../src/web/components/assistant/waiting/waiting-inbox-model";
import { waitingView } from "../../src/web/components/assistant/waiting/window-model";
import { departureText } from "../../src/web/components/assistant/waiting/use-inbox-announcements";
import type { AssistantCard } from "../../src/shared/assistant-cards";

const NOW = 10_000_000;
const MIN = 60_000;
const card = (id: string, kind: AssistantCard["kind"], projectName: string | null, ageMin: number, extra: Partial<AssistantCard> = {}) => ({
  id, kind, projectName, status: "open", createdAt: NOW - ageMin * MIN, payload: {}, title: `Title ${id}`, ...extra,
} as AssistantCard);

describe("groups: Urgent, Needs your answer, To read — oldest first inside each", () => {
  const cards = [
    card("read-new", "done", "a", 5), card("ask-new", "needs_decision", "a", 10), card("urgent-new", "urgent", "b", 20),
    card("read-old", "failed", "b", 300), card("ask-old", "question", "a", 200), card("urgent-old", "urgent", "a", 400),
    card("rules", "rules_change", "b", 100), card("approval", "approval", "a", 150),
  ];
  it("puts urgent first, then decisions, then reports, each oldest first", () => {
    const groups = groupWaitingRows(cards);
    expect(groups.map(g => g.id)).toEqual(["urgent", "answer", "read"]);
    expect(groups[0]!.rows.map(c => c.id)).toEqual(["urgent-old", "urgent-new"]);
    expect(groups[1]!.rows.map(c => c.id)).toEqual(["ask-old", "approval", "rules", "ask-new"]);
    expect(groups[2]!.rows.map(c => c.id)).toEqual(["read-old", "read-new"]);
  });
  it("walks (↑/↓, '2 of 7') in the order the list is drawn", () => {
    expect(orderedWaitingRows(cards).map(c => c.id)).toEqual(["urgent-old", "urgent-new", "ask-old", "approval", "rules", "ask-new", "read-old", "read-new"]);
  });
  it("omits a group with nothing in it, and puts a card only waiting for a result in its own group", () => {
    const waitingForResult = card("sent", "needs_decision", "a", 3, { status: "answered", replyRequests: [{ id: "r", cardId: "sent", state: "pending", reply: "x", createdAt: 1, updatedAt: 1, unread: false }] });
    expect(waitingGroupOf(waitingForResult)).toBe("result");
    expect(groupWaitingRows([card("a", "done", null, 1), waitingForResult]).map(g => g.id)).toEqual(["read", "result"]);
    expect(groupWaitingRows([])).toEqual([]);
  });
});

describe("filter counts are the lists they open", () => {
  const cards = [card("1", "needs_decision", "alpha", 5), card("2", "done", "alpha", 4), card("3", "question", "beta", 3), card("4", "failed", "beta", 2), card("5", "urgent", "alpha", 1),
    card("6", "done", "alpha", 9, { status: "dismissed" })];
  it("All / Needs answer / Reports for the whole list and per project", () => {
    expect(typeCounts(cards, null)).toEqual({ all: 5, answer: 3, reports: 2 });
    expect(typeCounts(cards, "alpha")).toEqual({ all: 3, answer: 2, reports: 1 });
    expect(typeCounts(cards, "beta")).toEqual({ all: 2, answer: 1, reports: 1 });
    expect(typeCounts(cards, "missing")).toEqual({ all: 0, answer: 0, reports: 0 });
  });
  it("each count equals the length of the view behind its segment", () => {
    for (const project of [null, "alpha", "beta"]) {
      const counts = typeCounts(cards, project);
      expect(counts.all).toBe(waitingView(cards, project, null).length);
      expect(counts.answer).toBe(waitingView(cards, project, "decisions").length);
      expect(counts.reports).toBe(waitingView(cards, project, "reports").length);
    }
  });
  it("a kind with no segment (a link to Tasks waiting on you) is told apart", () => {
    expect(isExtraKind("tasks")).toBe(true);
    expect(isExtraKind("approvals")).toBe(true);
    expect(isExtraKind("decisions")).toBe(false);
    expect(isExtraKind("reports")).toBe(false);
    expect(isExtraKind(null)).toBe(false);
  });
  it("the header sentence", () => {
    expect(waitingSummary(cards.slice(0, 5))).toBe("3 need an answer · 2 to read");
    expect(waitingSummary([card("1", "needs_decision", null, 1), card("2", "done", null, 1)])).toBe("1 needs an answer · 1 to read");
    expect(waitingSummary([])).toBe("All caught up");
  });
});

describe("time on a row", () => {
  it("is the fewest words", () => {
    expect([0, 30_000, 20 * MIN, 59 * MIN, 60 * MIN, 5 * 60 * MIN, 24 * 60 * MIN, 3 * 24 * 60 * MIN].map(shortSpan)).toEqual(["now", "now", "20m", "59m", "1h", "5h", "1d", "3d"]);
  });
  it("a card that gives up by itself shows a red 'due' time, an older one 'overdue'", () => {
    expect(rowTime(card("a", "approval", null, 4, { payload: { expiresAt: NOW + 20 * MIN } as AssistantCard["payload"] }), NOW)).toEqual({ text: "due 20m", due: true });
    expect(rowTime(card("a", "approval", null, 4, { payload: { expiresAt: NOW - MIN } as AssistantCard["payload"] }), NOW)).toEqual({ text: "overdue", due: true });
    expect(rowTime(card("a", "needs_decision", null, 4), NOW)).toEqual({ text: "4m", due: false });
  });
  it("is written out in the detail", () => {
    expect(waitedLabel(card("a", "done", null, 30), NOW)).toBe("Waiting 30m");
    expect(waitedLabel(card("a", "approval", null, 1, { payload: { expiresAt: NOW + 2 * 60 * MIN } as AssistantCard["payload"] }), NOW)).toBe("Due in 2h");
    expect(waitedLabel(card("a", "done", null, 0), NOW)).toBe("Just now");
  });
});

describe("keyboard", () => {
  const ctx = { hasCurrent: true, isReport: false, choices: 2 };
  const press = (key: string, extra: object = {}, c = ctx) => waitingShortcut({ key, inField: false, ...extra }, c);
  it("↑/↓ and k/j move", () => {
    expect(press("ArrowDown")).toEqual({ type: "move", by: 1 });
    expect(press("j")).toEqual({ type: "move", by: 1 });
    expect(press("ArrowUp")).toEqual({ type: "move", by: -1 });
    expect(press("K")).toEqual({ type: "move", by: -1 });
  });
  it("1–9 choose that answer, only while the card offers it", () => {
    expect(press("1")).toEqual({ type: "choose", index: 0 });
    expect(press("2")).toEqual({ type: "choose", index: 1 });
    expect(press("3")).toBeNull();
    expect(press("0")).toBeNull();
    expect(press("1", {}, { ...ctx, choices: 0 })).toBeNull();
  });
  it("E marks a report read and does nothing on a decision; R opens the reply", () => {
    expect(press("e")).toBeNull();
    expect(press("e", {}, { ...ctx, isReport: true })).toEqual({ type: "read" });
    expect(press("r")).toEqual({ type: "reply" });
  });
  it("one letter per button: A approve, D decline, C ask for changes, X dismiss, O open chat", () => {
    expect(press("a")).toEqual({ type: "act", act: "approve" });
    expect(press("D")).toEqual({ type: "act", act: "decline" });
    expect(press("c")).toEqual({ type: "act", act: "changes" });
    expect(press("x")).toEqual({ type: "act", act: "dismiss" });
    expect(press("o")).toEqual({ type: "act", act: "chat" });
  });
  it("the letters never clash with moving, reading, replying, a digit or Esc", () => {
    const taken = ["arrowup", "arrowdown", "j", "k", "e", "r", "escape", "enter", ..."123456789".split("")];
    for (const letter of Object.keys(ACT_KEYS)) expect(taken).not.toContain(letter);
    expect(new Set(Object.values(ACT_KEYS)).size).toBe(Object.keys(ACT_KEYS).length);
  });
  it("nothing fires while typing, with a modifier held, or with nothing open", () => {
    for (const key of ["a", "d", "c", "x", "o"]) { expect(press(key, { inField: true })).toBeNull(); expect(press(key, { metaKey: true })).toBeNull(); expect(press(key, {}, { ...ctx, hasCurrent: false })).toBeNull(); }
    for (const key of ["j", "1", "e", "r", "ArrowDown"]) expect(press(key, { inField: true })).toBeNull();
    for (const mod of ["ctrlKey", "metaKey", "altKey"]) expect(press("r", { [mod]: true })).toBeNull();
    expect(press("j", {}, { ...ctx, hasCurrent: false })).toBeNull();
    expect(press("Enter")).toBeNull();
  });
});

describe("what the toast says after a request left", () => {
  const left = (kind: AssistantCard["kind"], status: AssistantCard["status"], answer: Partial<NonNullable<AssistantCard["answer"]>>) =>
    card("x", kind, "a", 1, { status, answer: { by: "user", channel: "ppm", at: 1, ...answer } as AssistantCard["answer"] });
  it("says what happened, and offers nothing to take it back", () => {
    expect(departureText(left("needs_decision", "dismissed", {}))).toBe("Dismissed");
    expect(departureText(left("done", "dismissed", {}))).toBe("Marked as read");
    expect(departureText(left("needs_decision", "answered", { choice: { id: "m", label: "Merge now" } }))).toBe("Answered “Merge now”");
    expect(departureText(left("approval", "answered", { approved: false }))).toBe("Denied “Title x”");
    expect(departureText(left("question", "answered", { channel: "telegram" }))).toBe("Answered “Title x” on Telegram");
  });
  it("calls words typed on a card a reply, which the manager answers with a card", () => {
    expect(departureText(left("needs_decision", "answered", { note: "You replied in PPM" }))).toBe("Reply sent");
    expect(departureText(left("done", "answered", { note: "You replied on Telegram", channel: "telegram" }))).toBe("Reply sent on Telegram");
  });  it("says nothing for what someone else did to the card", () => {
    expect(departureText(left("done", "dismissed", { by: "manager" }))).toBeNull();
    expect(departureText(left("done", "dismissed", { by: "ppm" }))).toBeNull();
    expect(departureText(left("done", "dismissed", { bulk: { batch: "b", olderThanDays: 0, by: "user" } }))).toBeNull();
  });
});
