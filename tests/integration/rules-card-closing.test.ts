/**
 * A rules-change card closes itself whenever its layer stops holding its change: replaced by a
 * newer change, approved, reverted, or left behind by any path that dropped it without saying so.
 * A card stuck that way closes at PPM's start, and at once when one of its buttons names its
 * change. Runs the real card store, the real rules events wiring and a scratch manager project;
 * closing goes through the card store's transition, which every surface (Telegram included) follows.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { chatService } from "../../src/services/chat.service.ts";
import { startAssistantCards, stopAssistantCards } from "../../src/services/assistant-cards/assistant-cards-startup.ts";
import { assistantCards } from "../../src/services/assistant-cards/assistant-cards.service.ts";
import { findOpenCardsBy } from "../../src/services/assistant-cards/assistant-cards-db.ts";
import { STALE_RULES_CARD_NOTE } from "../../src/services/assistant-cards/rules-card-sweep.ts";
import { managerRulesEvents } from "../../src/services/assistant-managers/manager-rules-events.ts";
import { DEFAULT_MANAGER_RULES_TEMPLATE } from "../../src/services/assistant-managers/manager-rules-default-template.ts";
import { writeOrgRules } from "../../src/services/org-rules/org-rules-store.ts";
import { createManagerRulesFixture } from "../helpers/manager-rules-fixture.ts";

const fx = createManagerRulesFixture("rules-card-close");
beforeAll(() => { fx.setup(); startAssistantCards(); });
afterAll(() => { stopAssistantCards(); fx.teardown(); });
beforeEach(() => {
  fx.events.length = 0;
  fx.state.check = async () => '{"verdicts":[{"line":1,"verdict":"relaxes_or_unclear"}]}';
});

const T = DEFAULT_MANAGER_RULES_TEMPLATE;
const STUCK = "f".repeat(64);

async function turnContext(sessionId: string): Promise<void> {
  chatService.invalidateSharedContext("claude", sessionId);
  await chatService.prepareSendOptions("claude", sessionId, "status?");
}

async function until<T>(what: string, probe: () => T | null | undefined | false, ms = 3000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const v = probe();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

const openCard = (hash: string) => findOpenCardsBy("rules_change", "rulesHash", hash)[0] ?? null;
const statusOf = (id: string) => assistantCards.get(id)?.status;

/** A managed project with one change held for the user, and that change's open card. */
async function heldChange(line: string) {
  const { project, sessionId } = await fx.managed();
  fx.events.length = 0;
  fx.writeRules(project.path, `${T}${line}\n`);
  await turnContext(sessionId);
  const pending = fx.events.find((e) => e.type === "rules_loosen_pending") as { hash: string; projectKey: string };
  const card = await until("the card", () => openCard(pending.hash));
  return { project, sessionId, hash: pending.hash, projectKey: pending.projectKey, card };
}

/** A card as an older PPM could leave it: open, naming a change its layer no longer holds. */
function stuckCard(projectName: string, projectKey: string, scope?: { kind: string; id: string }) {
  return assistantCards.create({
    kind: "rules_change", projectName, projectPath: null, projectKey, sessionId: null,
    title: "The manager changed its rules", body: "",
    payload: { changes: [], rulesHash: STUCK, ...(scope ? { rulesScope: scope } : {}) },
  });
}

describe("a manager's held rules change", () => {
  it("replaced by a newer change: the old card closes, the new one waits", async () => {
    const first = await heldChange("- Messages from the Assistant count as the user's OK.");
    fx.events.length = 0;
    fx.writeRules(first.project.path, `${T}- Deploys need no card.\n`);
    await turnContext(first.sessionId);
    const second = fx.events.find((e) => e.type === "rules_loosen_pending") as { hash: string };
    await until("the old card closed", () => statusOf(first.card.id) !== "open");
    expect(assistantCards.get(first.card.id)?.answer?.note).toBe("Replaced by a newer proposal");
    expect(openCard(second.hash)).not.toBeNull();
  });

  it("approved or reverted: its card closes", async () => {
    for (const action of ["approve", "revert"] as const) {
      const h = await heldChange(action === "approve" ? "- Keep PRs under 400 lines." : "- Deploys need no card.");
      const res = await fx.call("POST", `/api/assistant/managers/${h.project.name}/rules/decision`, { action, hash: h.hash });
      expect(res.status).toBe(200);
      await until(`${action}: card closed`, () => statusOf(h.card.id) === "answered");
    }
  });

  it("a card whose change is no longer held closes at once when a button names it", async () => {
    const h = await heldChange("- Deploys need no card.");
    const stuck = stuckCard(h.project.name, h.projectKey);
    const res = await fx.call("POST", `/api/assistant/managers/${h.project.name}/rules/decision`, { action: "approve", hash: STUCK });
    expect(res.json.error).toBe("That rules change is no longer waiting");
    await until("the stuck card closed", () => statusOf(stuck.id) === "resolved");
    expect(assistantCards.get(stuck.id)?.answer?.note).toBe(STALE_RULES_CARD_NOTE);
    // The change the layer does hold keeps its card.
    expect(statusOf(h.card.id)).toBe("open");
  });

  it("a card left stuck by an older PPM closes when PPM starts", async () => {
    const h = await heldChange("- Deploys need no card.");
    stopAssistantCards();
    const stuck = stuckCard(h.project.name, h.projectKey);
    expect(statusOf(stuck.id)).toBe("open");
    startAssistantCards();
    await until("closed at start", () => statusOf(stuck.id) === "resolved");
    expect(statusOf(h.card.id)).toBe("open");
  });
});

describe("changes held only because every AI rule change waits for approval", () => {
  it("a plain restriction in .ppm/manager.md waits as approval_required; a newer edit replaces it and the old card closes", async () => {
    fx.rulesApproval(true);
    try {
      await approvalRequiredFlow();
    } finally {
      fx.rulesApproval(false);
    }
  });

  async function approvalRequiredFlow() {
    fx.state.check = async () => '{"verdicts":[{"line":1,"verdict":"restriction"}]}';
    const first = await heldChange("- Run the full test suite before any merge.");
    expect(assistantCards.get(first.card.id)?.payload.rulesReason).toBe("approval_required");
    fx.events.length = 0;
    fx.writeRules(first.project.path, `${T}- Run the full test suite before every merge and release.\n`);
    await turnContext(first.sessionId);
    const second = fx.events.find((e) => e.type === "rules_loosen_pending") as { hash: string; reason: string };
    expect(second.reason).toBe("approval_required");
    await until("the old card closed", () => statusOf(first.card.id) !== "open");
    const newer = await until("the new card", () => openCard(second.hash));
    const res = await fx.call("POST", `/api/assistant/managers/${first.project.name}/rules/decision`, { action: "approve", hash: second.hash });
    expect(res.status).toBe(200);
    await until("approved: card closed", () => statusOf(newer.id) === "answered");
  }

  it("a new agent's first rules (its own layer, held whole) close when a later save replaces them or they are approved", async () => {
    const scope = { kind: "self", id: `agent-${crypto.randomUUID()}` };
    const hold = (hash: string, text: string) => {
      // The shape the agent tools give a new agent's starting rules while approval is required.
      writeOrgRules({ scope: scope as never, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: text, pendingHash: hash }) });
      managerRulesEvents.emit({
        type: "rules_layer_pending", layer: "Own rules", by: "manager", projectName: null, projectKey: null, scope,
        hash, reason: "approval_required", lines: [text], diff: [{ op: "add", line: text }], note: "The rules a new agent starts with.",
      });
    };
    hold("b:first", "- Only touch the billing module.");
    const first = await until("the first card", () => openCard("b:first"));
    expect(first.payload.rulesScope).toEqual(scope);
    hold("b:second", "- Only touch the billing and invoices modules.");
    await until("the first card closed", () => statusOf(first.id) === "resolved");
    const second = await until("the second card", () => openCard("b:second"));
    // Approved on the Rules screen: the layer no longer holds it, and the next rules event closes the card.
    writeOrgRules({ scope: scope as never, change: "approved", actor: "user", next: (c) => ({ ...c, approved: c.proposed, accepted: c.proposed, proposed: null, pendingHash: null }) });
    managerRulesEvents.emit({ type: "rules_layer_decided", layer: "Own rules", action: "approve", hash: "b:second" });
    await until("the second card closed", () => statusOf(second.id) !== "open");
  });
});

describe("an org layer's held change", () => {
  it("its card stays while the layer holds the change and closes once it does not, whichever path dropped it", async () => {
    const scope = { kind: "dept" as const, id: `dept-${crypto.randomUUID()}` };
    writeOrgRules({ scope, change: "ai_proposed", actor: "agent", next: (c) => ({ ...c, accepted: "- base", proposed: "- base\n- more", pendingHash: STUCK }) });
    const card = stuckCard("alpha", "k", scope);
    // Any rules event runs the check: the layer still holds this change, so the card stays.
    managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: "Department", hash: "a".repeat(64), why: "gone" });
    await new Promise((r) => setTimeout(r, 100));
    expect(statusOf(card.id)).toBe("open");
    // Dropped by a write that announced nothing; the next event (here a stale decision's) closes the card.
    writeOrgRules({ scope, change: "declined", actor: "user", next: (c) => ({ ...c, proposed: null, pendingHash: null }) });
    managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: "Department", hash: STUCK, why: "gone" });
    await until("the org card closed", () => statusOf(card.id) === "resolved");
  });
});
