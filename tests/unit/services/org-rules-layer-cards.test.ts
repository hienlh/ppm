/**
 * What PPM tells the user when an agent writes its own rules: cautious lines as a note, a held
 * change as one card naming the layer its buttons decide, the agent's own reason quoted on it, and
 * the card closed when any surface decides the change.
 */
import { describe, expect, it } from "bun:test";
import { rulesEventCard, type EventCardsDeps } from "../../../src/services/assistant-cards/assistant-event-cards.ts";
import type { CardRow } from "../../../src/services/assistant-cards/assistant-cards-db.ts";
import type { NewCard } from "../../../src/services/assistant-cards/assistant-cards.service.ts";
import type { ManagerRulesEvent } from "../../../src/services/assistant-managers/manager-rules-events.ts";

function harness(open: CardRow[] = []) {
  const created: NewCard[] = [];
  const transitions: Array<{ id: string; to: string; note?: string }> = [];
  const deps = {
    cards: {
      create: (c: NewCard) => { created.push(c); },
      transition: (id: string, to: string, by: { note?: string }) => { transitions.push({ id, to, note: by.note }); return { ok: true }; },
    },
    now: () => 1,
    openBy: (_kind: string, _field: string, value: string) => open.filter((r) => r.payload.rulesHash === value),
  } as unknown as EventCardsDeps;
  return { deps, created, transitions };
}

const pending: Extract<ManagerRulesEvent, { type: "rules_layer_pending" }> = {
  type: "rules_layer_pending", layer: "Own", by: "agent", projectName: "alpha", projectKey: "k", scope: { kind: "self", id: "s1" },
  hash: "h".repeat(64), reason: "relaxes_or_unclear", lines: ["- skip reviews"], diff: [{ op: "add", line: "- skip reviews" }], note: "saves time",
};

describe("a change an AI made, in force already", () => {
  it("raises a note naming the chat, the layer, the lines and its reason, with the way to undo it", () => {
    const h = harness();
    rulesEventCard(h.deps, {
      type: "rules_layer_changed", layer: "Project alpha", by: "manager", byChat: "QL PPM", projectName: "alpha", projectKey: "k",
      added: ["- never force push", "- run tests"], removed: ["- old line"], note: "the old line was wrong",
    });
    expect(h.created).toHaveLength(1);
    expect(h.created[0]).toMatchObject({
      kind: "rules_note", projectName: "alpha",
      payload: { added: ["- never force push", "- run tests"], removed: ["- old line"], openRules: { project: "alpha" } },
    });
    expect(h.created[0]!.title).toBe("QL PPM added 2 lines and removed 1 line in Project alpha");
    expect(h.created[0]!.body).toContain("restore an earlier version from the layer's History");
    expect(h.created[0]!.body).toContain("the old line was wrong");
  });
});

describe("a change held for a layer", () => {
  it("raises one rules-change card carrying the layer, the hash, the whole change and the agent's reason", () => {
    const h = harness();
    rulesEventCard(h.deps, pending);
    expect(h.created).toHaveLength(1);
    const card = h.created[0]!;
    expect(card).toMatchObject({ kind: "rules_change", projectName: "alpha", projectKey: "k", sessionId: null });
    expect(card.title).toBe("An agent proposed a change to its rules (Own)");
    expect(card.body).toBe("The check did not call every added line a restriction. Its reason: “saves time”");
    expect(card.payload).toMatchObject({
      rulesHash: pending.hash, rulesReason: "relaxes_or_unclear", rulesScope: { kind: "self", id: "s1" },
      changes: [{ op: "add", line: "- skip reviews" }], rulesComplete: true,
    });
  });

  it("says the size limit itself when that is why the change waits, and words a removal as the agent's", () => {
    const h = harness();
    rulesEventCard(h.deps, { ...pending, reason: "over_org_limit", detail: "That layer would be 5.1 KB.", note: undefined });
    expect(h.created[0]!.body).toBe("That layer would be 5.1 KB. The change waits for you.");
    rulesEventCard(h.deps, { ...pending, hash: "i".repeat(64), reason: "removed", note: undefined });
    expect(h.created[1]!.body).toBe("An agent removed or changed lines.");
  });

  it("raises no second card for a change that already has one open", () => {
    const open = [{ id: "c0", payload: { rulesHash: pending.hash } } as unknown as CardRow];
    const h = harness(open);
    rulesEventCard(h.deps, pending);
    expect(h.created).toHaveLength(0);
  });

  it("closes its card when the change is approved or kept out from any surface", () => {
    const open = [{ id: "c0", payload: { rulesHash: pending.hash } } as unknown as CardRow];
    const approved = harness(open);
    rulesEventCard(approved.deps, { type: "rules_layer_decided", layer: "Own", action: "approve", hash: pending.hash });
    expect(approved.transitions).toEqual([{ id: "c0", to: "answered", note: "Change approved" }]);
    const kept = harness(open);
    rulesEventCard(kept.deps, { type: "rules_layer_decided", layer: "Own", action: "revert", hash: pending.hash });
    expect(kept.transitions).toEqual([{ id: "c0", to: "answered", note: "Change reverted" }]);
  });
});

describe("a card whose change has nothing left to decide", () => {
  it("is closed, not answered, when a newer proposal replaced it or the user wrote the layer", () => {
    const open = [{ id: "c0", payload: { rulesHash: pending.hash } } as unknown as CardRow];
    for (const [why, note] of [["replaced", "Replaced by a newer proposal"], ["edited", "The rules were edited, so there is nothing left to decide"]] as const) {
      const h = harness(open);
      rulesEventCard(h.deps, { type: "rules_change_withdrawn", layer: "Own", hash: pending.hash, why });
      expect(h.transitions).toEqual([{ id: "c0", to: "resolved", note }]);
    }
  });

  it("leaves another layer's card with a different hash alone", () => {
    const other = [{ id: "c9", payload: { rulesHash: "z".repeat(64) } } as unknown as CardRow];
    const h = harness(other);
    rulesEventCard(h.deps, { type: "rules_change_withdrawn", layer: "Own", hash: pending.hash, why: "replaced" });
    expect(h.transitions).toEqual([]);
  });

  it("quotes the whole of an agent's reason, up to what a proposal may carry", () => {
    const h = harness();
    const reason = "r".repeat(400);
    rulesEventCard(h.deps, { ...pending, note: reason });
    expect(h.created[0]!.body).toContain(`“${reason}”`);
  });

  it("says a held duty is one", () => {
    const h = harness();
    rulesEventCard(h.deps, { ...pending, reason: "duty", note: undefined });
    expect(h.created[0]!.body).toBe("An added line orders an action, and these rules are read by other chats as PPM's own.");
  });
});

describe("a manager's own held change", () => {
  it("quotes the reason the manager gave through the tool, and keeps deciding through its project", () => {
    const h = harness();
    rulesEventCard(h.deps, {
      type: "rules_loosen_pending", projectKey: "k", projectName: "alpha", sessionId: "m1", hash: "j".repeat(64),
      reason: "removed", lines: ["- x"], diff: [{ op: "remove", line: "- x" }], note: "obsolete",
    });
    expect(h.created[0]!.body).toBe("The manager removed or changed lines. Its reason: “obsolete”");
    expect(h.created[0]!.payload?.rulesScope).toBeUndefined();
  });
});
