/**
 * Allow or Deny on a card asking to run a tool, and a card the user dismissed, in the Assistant's
 * "Cards the user answered": noted once from the card store's own changes, on every surface (PPM's
 * card, Telegram's buttons), and written with the tool and the chat the card named — never its
 * command or arguments.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { getDb } from "../../../../src/services/db.service.ts";
import { createAssistantCards } from "../../../../src/services/assistant-cards/assistant-cards.service.ts";
import { listUserAnsweredCardRows } from "../../../../src/services/assistant-cards/assistant-cards-db.ts";
import { noteFromCardChange, startCardAnswerNotes } from "../../../../src/services/assistant-cards/card-answer-notes-listener.ts";
import { _clearCardAnswerNotes, noteCardAnswered, takeCardAnswerNotes, type CardAnswerNote } from "../../../../src/services/assistant-cards/card-answer-notes.ts";
import { cardAnswersEntry, type CardAnswerNotesDeps } from "../../../../src/services/assistant-cards/card-answer-notes-text.ts";
import type { AssistantCard } from "../../../../src/shared/assistant-cards.ts";

const AT = Date.UTC(2026, 11, 1, 15, 40, 0);
const SECRET_COMMAND = "curl -H 'Authorization: Bearer SECRET-TOKEN-123' https://deploy.example.invalid";

function approval(over: Partial<AssistantCard> = {}): AssistantCard {
  return {
    id: "a990a990-0000-4000-8000-000000000001", kind: "approval", projectName: "nxsys", projectKey: "k-nxsys", sessionId: "mgr",
    title: "Bash", body: "", status: "answered",
    payload: {
      requestId: "req-1",
      deciding: { kind: "command", title: "Bash", facts: [{ label: "Folder", value: "/srv/app" }], text: SECRET_COMMAND, complete: true },
    },
    answer: { by: "user", channel: "ppm", at: AT, approved: true }, provenance: null, createdAt: AT - 60_000, updatedAt: AT, ...over,
  };
}

describe("which card changes are noted", () => {
  it("notes Allow in PPM and Deny on Telegram, with the chat the card came from", () => {
    expect(noteFromCardChange(approval(), "changed")).toEqual({
      kind: "card", cardId: approval().id, at: AT, channel: "ppm", projectName: "nxsys", to: "manager",
      answer: { type: "decision", approved: true },
    });
    // Telegram's buttons end a tool card as `resolved`, by the user.
    const telegram = approval({
      status: "resolved", payload: { ...approval().payload, chat: { title: "Fix NX-6398", providerId: "claude" } },
      answer: { by: "user", channel: "telegram", at: AT, approved: false, note: "Answered on Telegram" },
    });
    expect(noteFromCardChange(telegram, "changed")).toMatchObject({ channel: "telegram", to: "chat", answer: { type: "decision", approved: false } });
  });

  it("notes a card the user dismissed, but not one its author withdrew", () => {
    const done = approval({ kind: "done", title: "Released 0.27", status: "dismissed", answer: { by: "user", channel: "ppm", at: AT } });
    expect(noteFromCardChange(done, "changed")).toMatchObject({ answer: { type: "dismissed" }, channel: "ppm" });
    const withdrawn = approval({ kind: "done", status: "dismissed", answer: { by: "user", channel: "ppm", at: AT, withdrawn: { sessionId: "mgr", reason: "x" } } });
    expect(noteFromCardChange(withdrawn, "changed")).toBeNull();
  });

  it("leaves out what was not the user pressing the card: an answer typed in the chat, PPM's own, another change", () => {
    expect(noteFromCardChange(approval({ status: "resolved", answer: { by: "user", channel: "chat", at: AT, approved: true } }), "changed")).toBeNull();
    expect(noteFromCardChange(approval({ status: "resolved", answer: { by: "ppm", channel: "ppm", at: AT, note: "No longer waiting" } }), "changed")).toBeNull();
    expect(noteFromCardChange(approval(), "created")).toBeNull();
    expect(noteFromCardChange(approval({ status: "open", answer: null }), "shown")).toBeNull();
    // An OK, a choice or a reply is noted by the word-forwarding path, not here.
    expect(noteFromCardChange(approval({ kind: "needs_decision", answer: { by: "user", channel: "ppm", at: AT, ok: true } }), "changed")).toBeNull();
  });
});

describe("noted once", () => {
  beforeEach(() => _clearCardAnswerNotes());

  it("tells the same answer once however often its change is heard", () => {
    const note = noteFromCardChange(approval(), "changed")!;
    noteCardAnswered("assistant-main", note);
    noteCardAnswered("assistant-main", { ...note });
    expect(takeCardAnswerNotes("assistant-main")).toHaveLength(1);
    expect(takeCardAnswerNotes("assistant-main")).toHaveLength(0);
  });

  it("is fed by the card store's own changes", () => {
    getDb().query("DELETE FROM assistant_cards").run();
    const cards = createAssistantCards({ now: () => AT, projects: () => [{ name: "nxsys", path: "/p/nxsys" }], announce: () => {} });
    const stop = startCardAnswerNotes(cards, () => "assistant-main");
    const card = cards.create({ kind: "approval", projectName: "nxsys", projectPath: "/p/nxsys", sessionId: "mgr", title: "Bash", payload: { requestId: "r-2" } });
    cards.transition(card.id, "answered", { by: "user", channel: "ppm", at: AT, approved: false });
    const report = cards.create({ kind: "done", projectName: "nxsys", projectPath: "/p/nxsys", sessionId: "mgr", title: "Released" });
    cards.transition(report.id, "dismissed", { by: "user", channel: "ppm", at: AT + 1 });
    stop();
    expect(takeCardAnswerNotes("assistant-main").map((n) => (n.kind === "card" ? [n.cardId, n.answer.type] : null)))
      .toEqual([[card.id, "decision"], [report.id, "dismissed"]]);
    // card_lookup's list of latest answers reads Telegram's `resolved` too.
    const tg = cards.create({ kind: "approval", projectName: "nxsys", projectPath: "/p/nxsys", sessionId: "mgr", title: "Write", payload: { requestId: "r-3" } });
    cards.transition(tg.id, "resolved", { by: "user", channel: "telegram", at: AT + 2, approved: true });
    expect(listUserAnsweredCardRows(10).map((r) => r.id)).toEqual([tg.id, report.id, card.id]);
  });
});

describe("how they read in the entry", () => {
  const chatCard = approval({ id: "c4a7c4a7-0000-4000-8000-000000000003", payload: { ...approval().payload, chat: { title: "Fix NX-6398", providerId: "claude" } } });
  const done = approval({ id: "d0d0d0d0-0000-4000-8000-000000000002", kind: "done", title: "Released 0.27", status: "dismissed", payload: {} });
  const cards = new Map([chatCard, done].map((c) => [c.id, c]));
  const deps = (over: Partial<CardAnswerNotesDeps> = {}): CardAnswerNotesDeps => ({
    card: (id) => cards.get(id) ?? null, detail: () => "full", zone: "Asia/Saigon", onPhone: false, ...over,
  });
  const allow: CardAnswerNote = { kind: "card", cardId: chatCard.id, at: AT, channel: "telegram", projectName: "nxsys", to: "chat", answer: { type: "decision", approved: true } };
  const deny: CardAnswerNote = { ...allow, at: AT + 1000, channel: "ppm", to: "manager", cardId: approval().id, answer: { type: "decision", approved: false } };
  const dismissed: CardAnswerNote = { kind: "card", cardId: done.id, at: AT + 2000, channel: "ppm", projectName: "nxsys", to: "manager", answer: { type: "dismissed" } };

  it("names the tool, the chat, Allow or Deny, the time and the channel, and never the command", () => {
    const text = cardAnswersEntry([allow, deny, dismissed], deps({ card: (id) => (id === approval().id ? approval() : cards.get(id) ?? null) }))!.text;
    expect(text).toContain(`#3 22:40 1 Dec (Asia/Saigon) = 2026-12-01T15:40:00.000Z, on Telegram: approval card c4a7c4a7`);
    expect(text).toContain('Answer: pressed Allow on the chat "Fix NX-6398"\'s request to use "Bash". Only the tool or step the card named is listed here');
    expect(text).toContain("PPM gave the answer to the chat that asked at once; it went ahead.");
    expect(text).toContain('Answer: pressed Deny on that project\'s manager chat\'s request to use "Bash".');
    expect(text).toContain("it was told no.");
    expect(text).toContain('Title: "Released 0.27"');
    expect(text).toContain("Answer: dismissed the card.");
    expect(text).toContain("Nothing was sent to its chat.");
    expect(text).not.toContain("SECRET-TOKEN-123");
    expect(text).not.toContain("/srv/app");
  });

  it("keeps a title-only project's chat name out of a turn that can reach the phone", () => {
    const text = cardAnswersEntry([allow], deps({ onPhone: true, detail: () => "title" }))!.text;
    expect(text).toContain('Title: "Bash"');
    expect(text).toContain("Answer: pressed Allow. The chat's name is left out");
    expect(text).not.toContain("Fix NX-6398");
  });
});
