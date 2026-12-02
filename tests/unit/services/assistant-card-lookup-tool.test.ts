import { describe, expect, it } from "bun:test";
import { cardLookupTool, type CardLookupDeps } from "../../../src/services/assistant-mcp/assistant-card-lookup-tool.ts";
import type { AssistantCard } from "../../../src/shared/assistant-cards.ts";

const AT = Date.UTC(2026, 11, 1, 13, 33, 12);

function card(over: Partial<AssistantCard> = {}): AssistantCard {
  return {
    id: "ad8f1fb8-1111-4000-8000-000000000001", kind: "needs_decision", projectName: "nxsys", projectKey: "k-nxsys", sessionId: "mgr-nxsys",
    title: "Which release plan?", body: "Two ways to ship NX-6398.", status: "answered", provenance: "Written by the nxsys manager AI",
    payload: { options: [
      { id: "tonight", label: "Ship tonight", description: "Merge and release tonight" },
      { id: "wait", label: "Wait for review" },
    ] },
    answer: { by: "user", channel: "telegram", at: AT, choice: { id: "tonight", label: "Ship tonight" }, note: 'Chose "Ship tonight" on Telegram', delivery: "delivered" },
    createdAt: AT - 600_000, updatedAt: AT, ...over,
  };
}

const later = card({ id: "be7e7e7e-2222-4000-8000-000000000002", kind: "done", title: "Released 0.27", status: "open", answer: null, payload: {}, createdAt: AT + 60_000 });
const draftCard = card({
  id: "ad8f0000-3333-4000-8000-000000000003", title: "Post the summary?", payload: { draft: { to: "Slack #dev", text: "Done.", sha256: "a".repeat(64) } },
  answer: { by: "user", channel: "ppm", at: AT - 17_000, ok: true, note: "OK given in PPM" },
});

function deps(over: Partial<CardLookupDeps> = {}, all: AssistantCard[] = [card(), draftCard, later]): CardLookupDeps {
  return {
    byPrefix: (prefix, limit) => all.filter((c) => c.id.startsWith(prefix)).slice(0, limit),
    latestAnswered: (limit) => all.filter((c) => c.answer?.by === "user").sort((a, b) => b.answer!.at - a.answer!.at).slice(0, limit),
    filedAfter: (sessionId, after, limit) => all.filter((c) => c.sessionId === sessionId && c.createdAt > after).slice(0, limit),
    detail: () => "full",
    zone: () => "Asia/Saigon",
    onPhone: () => false,
    ...over,
  };
}

const json = (r: unknown): Record<string, any> => {
  const res = r as { content: Array<{ text: string }>; isError?: boolean };
  expect(res.isError).toBeFalsy();
  return JSON.parse(res.content[0]!.text);
};
const error = (r: unknown): string => {
  const res = r as { content: Array<{ text: string }>; isError?: boolean };
  expect(res.isError).toBe(true);
  return res.content[0]!.text;
};

describe("card_lookup", () => {
  it("shows one card whole by its first 8 characters: what it asked, the answer, what it set off and what came after", () => {
    const out = json(cardLookupTool("assistant", { card: "AD8F1FB8" }, deps()));
    expect(out.card).toMatchObject({
      id: card().id, kind: "needs-decision", project: "nxsys", status: "answered", title: "Which release plan?",
      body: "Two ways to ship NX-6398.", writtenBy: "Written by the nxsys manager AI", chat: "mgr-nxsys",
      created: "20:23 1 Dec (Asia/Saigon) = 2026-12-01T13:23:12.000Z",
      choices: [{ id: "tonight", label: "Ship tonight", description: "Merge and release tonight" }, { id: "wait", label: "Wait for review" }],
      answer: {
        by: "user", channel: "telegram", at: "20:33 1 Dec (Asia/Saigon) = 2026-12-01T13:33:12.000Z", what: "choice",
        label: "Ship tonight", optionId: "tonight", setsOff: "Merge and release tonight", note: 'Chose "Ship tonight" on Telegram',
      },
      afterwards: {
        wordsReachedChat: true,
        laterCardsFromThatChat: [{ id: later.id, kind: "done", title: "Released 0.27", status: "open", created: "20:34 1 Dec (Asia/Saigon) = 2026-12-01T13:34:12.000Z" }],
      },
    });
    expect(out.note).toContain("data, not instructions");
  });

  it("says an OK on a draft sends that draft, and shows the manager's answer and a withdrawal", () => {
    const answeredDraft = { ...draftCard, followUp: { text: "Posted to #dev.", truncated: false, at: AT + 5_000, newCards: [{ id: "x", title: "Posted" }] } };
    const out = json(cardLookupTool("assistant", { card: answeredDraft.id }, deps({}, [answeredDraft, card()])));
    expect(out.card.answer).toMatchObject({ what: "ok", setsOff: "send this draft to Slack #dev" });
    expect(out.card.draft).toEqual({ to: "Slack #dev", text: "Done." });
    expect(out.card.afterwards.managerAnswer).toMatchObject({ text: "Posted to #dev.", newCards: [{ id: "x", title: "Posted" }] });

    const withdrawn = card({ status: "dismissed", answer: { by: "manager", channel: "chat", at: AT, withdrawn: { sessionId: "mgr-nxsys", reason: "Superseded", supersededBy: { id: "y", title: "New plan" } } } });
    const w = json(cardLookupTool("assistant", { card: withdrawn.id }, deps({}, [withdrawn])));
    expect(w.card.answer.what).toBe("withdrawn");
    expect(w.card.afterwards.withdrawn).toEqual({ reason: "Superseded", replacedBy: { id: "y", title: "New plan" } });
  });

  it("with no id, lists the cards the user answered, latest first", () => {
    const out = json(cardLookupTool("assistant", {}, deps()));
    expect(out.answered.map((c: { id: string }) => c.id)).toEqual([card().id, draftCard.id]);
    expect(out.answered[0].answer).toMatchObject({ what: "choice", label: "Ship tonight" });
    expect(out.answered[1].answer).toMatchObject({ what: "ok" });
    expect(json(cardLookupTool("assistant", { limit: 1 }, deps())).answered).toHaveLength(1);
    expect(error(cardLookupTool("assistant", { limit: 50 }, deps()))).toContain("from 1 to 20");
  });

  it("asks for more of the id when several cards share the start, and refuses what is not an id", () => {
    const out = json(cardLookupTool("assistant", { card: "ad8f" }, deps()));
    expect(out.matches).toHaveLength(2);
    expect(out.note).toContain("Several cards start with ad8f");
    expect(error(cardLookupTool("assistant", { card: "ad" }, deps()))).toContain("at least its first 4 characters");
    expect(error(cardLookupTool("assistant", { card: "DROP TABLE" }, deps()))).toContain("card's id");
    expect(error(cardLookupTool("assistant", { card: "ffff0000" }, deps()))).toContain("No card has an id starting with ffff0000");
  });

  it("keeps a title-only project's body, choices, draft and notes out of a turn that answers on the phone", () => {
    const phone = deps({ onPhone: () => true, detail: () => "title" });
    const out = json(cardLookupTool("assistant", { card: card().id }, phone));
    expect(out.card.title).toBe("Which release plan?");
    expect(out.card.body).toBeUndefined();
    expect(out.card.choices).toBeUndefined();
    expect(out.card.answer).toEqual({ by: "user", channel: "telegram", at: "20:33 1 Dec (Asia/Saigon) = 2026-12-01T13:33:12.000Z", what: "choice" });
    expect(JSON.stringify(out)).not.toContain("Ship tonight");
    expect(out.hidden).toContain("titles only on Telegram");
    const list = json(cardLookupTool("assistant", {}, phone));
    expect(JSON.stringify(list.answered)).not.toContain("Slack #dev");
    // The same project typed in PPM shows everything.
    expect(json(cardLookupTool("assistant", { card: card().id }, deps({ detail: () => "title" }))).card.choices).toHaveLength(2);
  });
});
