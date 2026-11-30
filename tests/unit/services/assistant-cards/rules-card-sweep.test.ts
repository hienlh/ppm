/**
 * The sweep that closes a rules card whose layer no longer holds its change: closed whatever path
 * dropped the change, left alone while its change still waits or when the layer cannot be read.
 */
import { describe, expect, it } from "bun:test";
import { STALE_RULES_CARD_NOTE, sweepStaleRulesCards } from "../../../../src/services/assistant-cards/rules-card-sweep.ts";
import { rulesEventCard, type EventCardsDeps } from "../../../../src/services/assistant-cards/assistant-event-cards.ts";
import type { AssistantCard } from "../../../../src/shared/assistant-cards.ts";
import type { CardRow } from "../../../../src/services/assistant-cards/assistant-cards-db.ts";

const card = (id: string, rulesHash: string | undefined, scope?: { kind: string; id: string }): AssistantCard => ({
  id, kind: "rules_change", projectName: "alpha", projectKey: "k", sessionId: null, title: "t", body: "", status: "open",
  answer: null, provenance: null, createdAt: 1, updatedAt: 1,
  payload: { changes: [], ...(rulesHash ? { rulesHash } : {}), ...(scope ? { rulesScope: scope } : {}) },
});

function run(cards: AssistantCard[], held: (c: AssistantCard) => string | null | undefined) {
  const closed: Array<{ id: string; note: string }> = [];
  const n = sweepStaleRulesCards({ openRulesCards: () => cards, heldHash: held, close: (id, note) => closed.push({ id, note }) });
  return { n, closed };
}

describe("sweepStaleRulesCards", () => {
  it("closes a card whose layer holds another change (replaced) or none (approved, reverted, edited, manager gone)", () => {
    const { n, closed } = run([card("replaced", "a"), card("decided", "b"), card("waiting", "c")], (c) =>
      c.id === "replaced" ? "z" : c.id === "decided" ? null : "c");
    expect(n).toBe(2);
    expect(closed).toEqual([{ id: "replaced", note: STALE_RULES_CARD_NOTE }, { id: "decided", note: STALE_RULES_CARD_NOTE }]);
  });

  it("asks the card's own layer, an org layer's included", () => {
    const asked: string[] = [];
    run([card("own", "a", { kind: "self", id: "agent-1" })], (c) => { asked.push(c.payload.rulesScope?.id ?? "project"); return "a"; });
    expect(asked).toEqual(["agent-1"]);
  });

  it("never closes by guess: a layer it cannot look up or read, or a card with no hash, stays", () => {
    const { closed } = run([card("unknown", "a"), card("broken", "b"), card("nohash", undefined)], (c) => {
      if (c.id === "broken") throw new Error("database busy");
      return undefined;
    });
    expect(closed).toEqual([]);
  });
});

describe("a decision that named a change no longer held", () => {
  it("closes nothing by hash alone (the sweep checks the card's own layer), while a replacement still closes its card", () => {
    const transitions: string[] = [];
    const open = [{ id: "c0", payload: { rulesHash: "h" } } as unknown as CardRow];
    const deps = {
      cards: { create: () => {}, transition: (id: string) => { transitions.push(id); return { ok: true }; } },
      now: () => 1, openBy: (_k: string, _f: string, v: string) => open.filter((r) => r.payload.rulesHash === v),
    } as unknown as EventCardsDeps;
    rulesEventCard(deps, { type: "rules_change_withdrawn", layer: "Project alpha", hash: "h", why: "gone" });
    expect(transitions).toEqual([]);
    rulesEventCard(deps, { type: "rules_change_withdrawn", layer: "Project alpha", hash: "h", why: "replaced" });
    expect(transitions).toEqual(["c0"]);
  });
});
