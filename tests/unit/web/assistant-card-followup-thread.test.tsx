/**
 * Under a card the user replied to, each round of reply and answer reads in the order it happened:
 * the user's own words, then the manager's answer to them, and a second reply after the first
 * answer. A round kept before the reply was stored shows the answer alone, as it always did; a
 * folded card previews one line of the latest reply.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "../../helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../../src/web/components/assistant/cards/assistant-card");
const {
  FOLLOWUP_ANSWER_ALONE_LABEL, FOLLOWUP_ANSWER_LABEL, FOLLOWUP_REPLY_LABEL, FOLLOWUP_STOPPED_NOTE, FOLLOWUP_UNANSWERED_NOTE, FOLLOWUP_WAITING_NOTE,
} =
  await import("../../../src/web/components/assistant/cards/card-followup-thread");
const { AnsweredCardFold, FOLLOWUP_WAITING_LINE } = await import("../../../src/web/components/assistant/cards/answered-card-fold");
const { answeredCardPreview } = await import("../../../src/web/components/assistant/cards/answered-card-preview");
const { followUpRounds } = await import("../../../src/shared/assistant-cards");
const { useOpenCardsStore } = await import("../../../src/web/stores/assistant-open-cards-store");
type Card = import("../../../src/shared/assistant-cards").AssistantCard;
type Round = import("../../../src/shared/assistant-cards").CardFollowUp;

const at = Date.now();
const done = (rounds: Round[], over: Partial<Card> = {}): Card => ({
  id: "55555555-5555-5555-5555-555555555555", kind: "done", projectName: "Nxsys", projectKey: "k", sessionId: "mgr-1",
  title: "NX-6808 xong", body: "Merge, apply và xoá 2 stack CDK cũ.", payload: {}, status: "answered",
  answer: { by: "user", channel: "ppm", at, note: "You replied in PPM" }, provenance: null, createdAt: at, updatedAt: at,
  followUp: rounds.at(-1), followUps: rounds, ...over,
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  useOpenCardsStore.setState({ cards: null, focus: null });
});
const rounds = () => Array.from(view!.container.querySelectorAll("[data-card-followup-round]"));

describe("the replies and answers under a card", () => {
  it("shows the user's reply above the manager's answer to it", async () => {
    view = await mount(createElement(AssistantCard, { card: done([
      { reply: "Comment deploy note lên Jira rồi chuyển Done nhé", repliedAt: at - 60_000, text: "Em đã comment và chuyển **Done**.", truncated: false, at },
    ]) }));
    const [round] = rounds();
    const reply = round!.querySelector("[data-card-followup-reply]")!;
    const answer = round!.querySelector("[data-card-followup-answer]")!;
    expect(reply.textContent).toContain(FOLLOWUP_REPLY_LABEL);
    expect(reply.textContent).toContain("Comment deploy note lên Jira rồi chuyển Done nhé");
    expect(answer.textContent).toContain(FOLLOWUP_ANSWER_LABEL);
    expect(answer.textContent).toContain("Em đã comment và chuyển Done.");
    // Reply first, answer second, in the page's order.
    expect(reply.compareDocumentPosition(answer) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("shows every round in the order it happened", async () => {
    view = await mount(createElement(AssistantCard, { card: done([
      { reply: "Tốn bao nhiêu quota?", repliedAt: at - 4000, text: "Khoảng 40%.", truncated: false, at: at - 3000 },
      { reply: "OK, chạy tối nay", repliedAt: at - 2000, text: "Em hẹn 21:00.", truncated: false, at: at - 1000 },
    ]) }));
    const texts = rounds().map((r) => r.textContent ?? "");
    expect(texts).toHaveLength(2);
    expect(texts[0]).toContain("Tốn bao nhiêu quota?");
    expect(texts[0]).toContain("Khoảng 40%.");
    expect(texts[1]).toContain("OK, chạy tối nay");
    expect(texts[1]).toContain("Em hẹn 21:00.");
  });

  it("shows an answer whose reply was not kept alone, under the label it always had", async () => {
    view = await mount(createElement(AssistantCard, { card: done([{ text: "Đã xong.", truncated: false, at }]) }));
    const [round] = rounds();
    expect(round!.querySelector("[data-card-followup-reply]")).toBeNull();
    expect(round!.textContent).toContain(FOLLOWUP_ANSWER_ALONE_LABEL);
  });

  it("puts the reply above a new card the manager answered with, whose Show is a 28px text button", async () => {
    const fresh = { id: "66666666-6666-6666-6666-666666666666", title: "Chạy full regression?" };
    useOpenCardsStore.setState({ cards: [{ ...done([]), ...fresh, status: "open", answer: null, kind: "needs_decision" } as Card] });
    view = await mount(createElement(AssistantCard, { card: done([
      { reply: "Chạy luôn được không?", text: "", truncated: false, at, newCards: [fresh] },
    ]) }));
    const [round] = rounds();
    expect(round!.querySelector("[data-card-followup-reply]")?.textContent).toContain("Chạy luôn được không?");
    expect(round!.querySelector(`[data-card-followup-new-card="${fresh.id}"]`)?.textContent).toContain(fresh.title);
    const show = round!.querySelector("[data-card-followup-new-cards] button")!;
    expect(show.className).toContain("h-7");
    expect(show.className).not.toContain("min-h-11");
  });

  it("shows a reply the moment it is sent, waiting for the manager, with no answer box yet", async () => {
    view = await mount(createElement(AssistantCard, { card: done([
      { id: "m1", reply: "Tốn bao nhiêu quota?", repliedAt: at - 4000, text: "Khoảng 40%.", truncated: false, at: at - 3000 },
      { id: "m2", state: "waiting", reply: "OK, chạy tối nay", repliedAt: at, text: "", truncated: false, at },
    ], { followUp: { id: "m1", reply: "Tốn bao nhiêu quota?", text: "Khoảng 40%.", truncated: false, at: at - 3000 } }) }));
    const [, second] = rounds();
    expect(second!.getAttribute("data-card-followup-state")).toBe("waiting");
    expect(second!.querySelector("[data-card-followup-reply]")?.textContent).toContain("OK, chạy tối nay");
    expect(second!.querySelector("[data-card-followup-waiting]")?.textContent).toContain(FOLLOWUP_WAITING_NOTE);
    expect(second!.querySelector("[data-card-followup-answer]")).toBeNull();
  });

  it("says when a reply got no answer, or the manager's turn stopped, keeping the reply", async () => {
    view = await mount(createElement(AssistantCard, { card: done([
      { id: "m1", state: "stopped", reply: "why?", repliedAt: at, text: "", truncated: false, at },
      { id: "m2", state: "unanswered", reply: "still there?", repliedAt: at, text: "", truncated: false, at },
    ], { followUp: undefined }) }));
    const [stopped, unanswered] = rounds();
    expect(stopped!.textContent).toContain("why?");
    expect(stopped!.querySelector("[data-card-followup-note]")?.textContent).toBe(FOLLOWUP_STOPPED_NOTE);
    expect(unanswered!.querySelector("[data-card-followup-note]")?.textContent).toBe(FOLLOWUP_UNANSWERED_NOTE);
    expect(view.container.querySelector("[data-card-followup-waiting]")).toBeNull();
  });

  it("reads a card from an older server, which sent only followUp, as one round", () => {
    const only = { text: "Old.", truncated: false, at };
    expect(followUpRounds({ followUp: only })).toEqual([only]);
    expect(followUpRounds({})).toEqual([]);
  });
});

describe("a folded card's preview of the reply", () => {
  it("is the first line of the latest reply, as plain text", () => {
    const preview = answeredCardPreview({ followUp: {
      reply: "Anh **đồng ý**.\n\nNhưng kiểm tra lại quota nhé.", text: "Dạ.", truncated: false, at,
    } });
    expect(preview).toEqual({ reply: "Anh đồng ý. Nhưng kiểm tra lại quota nhé.", answer: "Dạ." });
  });

  it("is the latest reply, still waiting, before an older answered one", () => {
    const answered = { id: "m1", reply: "old", text: "Old answer.", truncated: false, at };
    expect(answeredCardPreview({ followUp: answered, followUps: [answered, { id: "m2", state: "waiting", reply: "new", text: "", truncated: false, at }] }))
      .toEqual({ reply: "new", answer: "", waiting: true });
    // A round that got no answer previews only its reply.
    expect(answeredCardPreview({ followUps: [{ id: "m3", state: "stopped", reply: "why?", text: "", truncated: false, at }] }))
      .toEqual({ reply: "why?", answer: "" });
  });

  it("folds with the waiting line, and without the manager-answered mark, while the latest reply waits", async () => {
    const answered = { id: "m1", reply: "old", text: "Old answer.", truncated: false, at };
    const card = done([answered, { id: "m2", state: "waiting", reply: "new one", text: "", truncated: false, at }], {
      kind: "needs_decision", followUp: answered,
    });
    view = await mount(createElement(AnsweredCardFold, { card }));
    expect(view.container.querySelector("[data-answered-reply]")?.textContent).toBe("You: new one");
    expect(view.container.querySelector("[data-answered-waiting]")?.textContent).toBe(FOLLOWUP_WAITING_LINE);
    expect(view.container.querySelector("[data-answered-answer]")).toBeNull();
    expect(view.container.querySelector("[data-answered-followup]")).toBeNull();
  });
});
