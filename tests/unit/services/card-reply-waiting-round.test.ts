/**
 * A reply on a card shows on the card from the moment it is sent, waiting for the manager's answer,
 * and the answer goes into that same round when it comes. A round whose words never reached the
 * manager chat is taken off again; one that got no answer says so; one still waiting when PPM
 * stopped is settled at the next start. Rounds are written to a real (scratch) database.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { createAssistantCards } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import { settleOrphanWaitingRounds } from "../../../src/services/assistant-cards/assistant-cards-db.ts";
import { createFollowupTracker, type FollowupDropReason } from "../../../src/services/assistant-cards/card-reply-followup-tracker.ts";
import { deliverCardFollowup, recordDroppedReply, recordWaitingReply } from "../../../src/services/assistant-cards/card-reply-followup.ts";
import { turnSecretScrubber } from "../../../src/services/vault/turn-secret-scrubber.ts";
import { CARD_FOLLOWUP_ROUNDS_MAX } from "../../../src/shared/assistant-limits.ts";

let now = 1_000;
const cards = createAssistantCards({ now: () => now, projects: () => [], announce: () => {} } as never);
const dropRound = (cardId: string, roundId: string) => cards.dropFollowUpRound(cardId, roundId);

function answeredCard(): string {
  const card = cards.create({ kind: "done", projectName: null, projectPath: null, sessionId: "mgr", title: "Deploy done", body: "Done." } as never);
  cards.transition(card.id, "answered", { by: "user", channel: "ppm", at: now, note: "You replied in PPM" });
  return card.id;
}

beforeEach(() => {
  getDb().query("DELETE FROM assistant_cards").run();
  now = 1_000;
});

describe("the tracker tells the card about a reply", () => {
  it("as it is sent, and again when it is given up without an answer", () => {
    const waiting: unknown[] = [];
    const dropped: Array<{ id: string; why: FollowupDropReason }> = [];
    let clock = 0;
    const t = createFollowupTracker({
      canonical: (id) => id, isIdle: () => true, turnId: () => "turn-1", now: () => clock,
      setTimer: () => () => {}, deliver: () => {}, maxAgeMs: 100,
      onWaiting: (r) => waiting.push(r), onDropped: (r) => dropped.push({ id: r.clientMessageId, why: r.why }),
    });
    const sent = t.expect({ cardId: "c1", clientMessageId: "m1", origin: { channel: "ppm" }, sessionId: "s", reply: "Ship it?" });
    expect(waiting).toEqual([{ cardId: "c1", clientMessageId: "m1", repliedAt: 0, reply: "Ship it?" }]);
    sent.abandon();
    sent.abandon();
    expect(dropped).toEqual([{ id: "m1", why: "abandoned" }]);

    // A named turn that wrote nothing: no answer to deliver.
    t.expect({ cardId: "c1", clientMessageId: "m2", origin: { channel: "ppm" }, sessionId: "s" }).attach("started");
    t.onStream("s", { type: "turn_started", turnId: "turn-2", clientMessageId: "m2" });
    t.onTurnEnded("s");
    expect(dropped.at(-1)).toEqual({ id: "m2", why: "no-answer" });

    // Never named, and older than the tracker keeps anything.
    t.expect({ cardId: "c1", clientMessageId: "m3", origin: { channel: "ppm" }, sessionId: "s" }).attach("queued");
    clock = 500;
    t.expect({ cardId: "c1", clientMessageId: "m4", origin: { channel: "ppm" }, sessionId: "s" });
    expect(dropped.at(-1)).toEqual({ id: "m3", why: "expired" });
  });
});

describe("a reply nobody has answered yet", () => {
  it("is said to have no answer when another turn ran first, and still takes its own turn's answer later", () => {
    const dropped: FollowupDropReason[] = [];
    const delivered: string[] = [];
    const timers: Array<() => void> = [];
    let turn = "turn-1";
    const t = createFollowupTracker({
      canonical: (id) => id, isIdle: () => true, turnId: () => turn, now: () => 0,
      setTimer: (fn) => { timers.push(fn); return () => {}; }, deliver: (r) => delivered.push(r.text),
      onDropped: (r) => dropped.push(r.why),
    });
    // Pushed into the running turn; Claude never names such a reply.
    t.expect({ cardId: "c1", clientMessageId: "m1", origin: { channel: "ppm" }, sessionId: "s", reply: "and the logs?" }).attach("inserted");
    turn = "turn-2"; // a schedule's turn opened before the judgement
    t.onTurnEnded("s");
    for (const fn of timers.splice(0)) fn();
    expect(dropped).toEqual(["unanswered"]);
    expect(t.size()).toBe(1);
    // Its own turn is named after all: the answer still comes, into the same round.
    t.onStream("s", { type: "turn_started", turnId: "turn-3", clientMessageId: "m1" });
    t.onStream("s", { type: "text", content: "Logs are clean." });
    t.onTurnEnded("s");
    expect(delivered).toEqual(["Logs are clean."]);
  });

  it("is given up when it ages out, without another reply coming to prune it", () => {
    const dropped: Array<{ id: string; why: FollowupDropReason }> = [];
    const timers: Array<{ fn: () => void; ms: number; cancelled: boolean }> = [];
    let clock = 0;
    const t = createFollowupTracker({
      canonical: (id) => id, isIdle: () => true, turnId: () => "turn-1", now: () => clock, maxAgeMs: 1_000,
      setTimer: (fn, ms) => { const timer = { fn, ms, cancelled: false }; timers.push(timer); return () => { timer.cancelled = true; }; },
      deliver: () => {}, onDropped: (r) => dropped.push({ id: r.clientMessageId, why: r.why }),
    });
    t.expect({ cardId: "c1", clientMessageId: "m1", origin: { channel: "ppm" }, sessionId: "s" }).attach("queued");
    const answered = t.expect({ cardId: "c1", clientMessageId: "m2", origin: { channel: "ppm" }, sessionId: "s" });
    answered.abandon();
    expect(timers.map((x) => [x.ms, x.cancelled])).toEqual([[1_000, false], [1_000, true]]);
    clock = 1_000;
    timers[0]!.fn();
    expect(dropped).toEqual([{ id: "m2", why: "abandoned" }, { id: "m1", why: "expired" }]);
    expect(t.size()).toBe(0);
  });
});

describe("a reply's round on the card", () => {
  it("shows the reply at once, scrubbed, then takes the answer into the same round", () => {
    const id = answeredCard();
    turnSecretScrubber.hold("mgr", [{ name: "NI", value: "CANARY-T2-waiting" }]);
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "m1", reply: "Use NI CANARY-T2-waiting, then ship", repliedAt: 900 });
    now = 1_100;
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "m2", reply: "And tag it", repliedAt: 1_100 });
    let card = cards.get(id)!;
    expect(JSON.stringify(card)).not.toContain("CANARY");
    expect(card.followUps!.map((r) => [r.id, r.state, r.reply])).toEqual([
      ["m1", "waiting", "Use NI [vault:NI], then ship"],
      ["m2", "waiting", "And tag it"],
    ]);
    // Nothing answered yet: the card has no `followUp` (no "manager answered").
    expect(card.followUp).toBeUndefined();

    // The first reply's answer comes after the second reply was sent: it still lands in round one.
    now = 1_200;
    deliverCardFollowup({ cards, now: () => now, sink: () => null }, {
      cardId: id, clientMessageId: "m1", origin: { channel: "ppm" }, sessionId: "mgr", text: "Shipped.", overflow: false, newCards: [],
      repliedAt: 900, reply: "Use NI CANARY-T2-waiting, then ship",
    });
    card = cards.get(id)!;
    expect(card.followUps!.map((r) => [r.id, r.state ?? "answered", r.text])).toEqual([["m1", "answered", "Shipped."], ["m2", "waiting", ""]]);
    expect(card.followUp).toMatchObject({ id: "m1", text: "Shipped.", reply: "Use NI [vault:NI], then ship", repliedAt: 900, at: 1_200 });
  });

  it("is taken off when the words never reached the manager, and says so when no answer came", () => {
    const id = answeredCard();
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "lost", reply: "first", repliedAt: 900 });
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "quiet", reply: "second", repliedAt: 950 });
    recordDroppedReply({ cards, dropRound }, { cardId: id, clientMessageId: "lost", why: "abandoned" });
    recordDroppedReply({ cards, dropRound }, { cardId: id, clientMessageId: "quiet", why: "no-answer" });
    expect(cards.get(id)!.followUps!.map((r) => [r.id, r.state])).toEqual([["quiet", "unanswered"]]);
    // An answer already in the round is never turned back into "no answer".
    deliverCardFollowup({ cards, now: () => now, sink: () => null }, {
      cardId: id, clientMessageId: "quiet", origin: { channel: "ppm" }, sessionId: "mgr", text: "Late answer.", overflow: false, newCards: [], repliedAt: 950,
    });
    recordDroppedReply({ cards, dropRound }, { cardId: id, clientMessageId: "quiet", why: "expired" });
    expect(cards.get(id)!.followUps!.map((r) => r.state ?? "answered")).toEqual(["answered"]);
  });

  it("says the manager's turn stopped, keeping the reply, and keeps no answer for it", () => {
    const id = answeredCard();
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "m1", reply: "why?", repliedAt: 900 });
    deliverCardFollowup({ cards, now: () => now, sink: () => null }, {
      cardId: id, clientMessageId: "m1", origin: { channel: "ppm" }, sessionId: "mgr", text: "", stopped: true, overflow: false, newCards: [], repliedAt: 900, reply: "why?",
    });
    const card = cards.get(id)!;
    expect(card.followUps!.map((r) => [r.state, r.reply])).toEqual([["stopped", "why?"]]);
    expect(card.followUp).toBeUndefined();
  });

  it("keeps no round on a card that still waits (a reply that does not answer it)", () => {
    const card = cards.create({ kind: "needs_decision", projectName: null, projectPath: null, sessionId: "mgr", title: "OK?", body: "?" } as never);
    recordWaitingReply({ cards }, { cardId: card.id, clientMessageId: "m1", reply: "hmm", repliedAt: 900 });
    expect(cards.get(card.id)!.followUps).toBeUndefined();
  });

  it("outlives the card being opened again, and the cap never drops a round still waiting", () => {
    const id = answeredCard();
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "first", reply: "first reply", repliedAt: 900 });
    for (let i = 1; i < CARD_FOLLOWUP_ROUNDS_MAX + 3; i++) {
      deliverCardFollowup({ cards, now: () => now + i, sink: () => null }, {
        cardId: id, clientMessageId: `a${i}`, origin: { channel: "ppm" }, sessionId: "mgr", text: `Answer ${i}.`, overflow: false, newCards: [], repliedAt: 900 + i,
      });
    }
    const rounds = cards.get(id)!.followUps!;
    expect(rounds).toHaveLength(CARD_FOLLOWUP_ROUNDS_MAX);
    expect(rounds[0]).toMatchObject({ id: "first", state: "waiting" });
    expect(rounds.at(-1)!.text).toBe(`Answer ${CARD_FOLLOWUP_ROUNDS_MAX + 2}.`);
    // Opened again (one reply's words never arrived): the rounds stay under it.
    cards.reopen(id);
    const reopened = cards.get(id)!;
    expect(reopened.status).toBe("open");
    expect(reopened.followUps).toHaveLength(CARD_FOLLOWUP_ROUNDS_MAX);
    expect(reopened.followUp?.text).toBe(`Answer ${CARD_FOLLOWUP_ROUNDS_MAX + 2}.`);
  });

  it("is settled at start when it was still waiting as PPM stopped", () => {
    const id = answeredCard();
    recordWaitingReply({ cards }, { cardId: id, clientMessageId: "m1", reply: "still there?", repliedAt: 900 });
    expect(settleOrphanWaitingRounds(2_000)).toBe(1);
    expect(cards.get(id)!.followUps!.map((r) => r.state)).toEqual(["unanswered"]);
    expect(settleOrphanWaitingRounds(2_000)).toBe(0);
  });
});
