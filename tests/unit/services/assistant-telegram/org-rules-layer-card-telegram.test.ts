/**
 * A change an agent held for a layer of its rules (not a managed project's) reaches the user's
 * phone as one card with one decision: Approve change and Revert, whole change shown or Revert only.
 * The buttons keep the layer on the server behind a short code, and a press decides that layer the
 * way the Rules screen does — while a manager's own change keeps deciding through its project.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import { formatManagerCard } from "../../../../src/services/assistant-telegram/assistant-telegram-card-kinds.ts";
import { AssistantTelegramManagerCards } from "../../../../src/services/assistant-telegram/assistant-telegram-manager-cards.ts";
import { AssistantTelegramCardReplies } from "../../../../src/services/assistant-telegram/assistant-telegram-card-replies.ts";
import { ButtonCodes } from "../../../../src/services/assistant-telegram/assistant-telegram-button-codes.ts";
import type { BridgeAction } from "../../../../src/services/assistant-telegram/assistant-telegram-actions.ts";
import { heldChangePayload } from "../../../../src/services/assistant-cards/assistant-event-cards.ts";
import { getDb } from "../../../../src/services/db.service.ts";
import type { AssistantCard } from "../../../../src/shared/assistant-cards.ts";
import { clientFor, connectChat, freshChat, queueFor, useFakeTelegram } from "./bridge-test-kit.ts";

const fake = useFakeTelegram();
const client = clientFor(fake);
beforeEach(() => { getDb().query("DELETE FROM clawbot_paired_chats").run(); });

const HASH = "a".repeat(64);
const SCOPE = { kind: "self", id: "agent-session-1" };

function layerCard(over: Partial<AssistantCard> = {}): AssistantCard {
  return {
    id: crypto.randomUUID(), kind: "rules_change", projectName: "alpha", projectKey: "k", sessionId: null,
    title: "An agent proposed a change to its rules (Own)", body: "The check did not call every added line a restriction. Its reason: “saves time”",
    status: "open", answer: null, provenance: null, createdAt: 1, updatedAt: 1,
    payload: {
      ...heldChangePayload([{ op: "remove", line: "- ask before deleting" }, { op: "add", line: "- be brief" }]),
      rulesHash: HASH, rulesReason: "relaxes_or_unclear", rulesScope: SCOPE,
    },
    ...over,
  };
}

describe("the card as Telegram gets it", () => {
  it("shows the whole change with Approve change and Revert, one decision", () => {
    const f = formatManagerCard(layerCard(), "full");
    expect(f.buttons.map((b) => b.op)).toEqual(["approve", "revert"]);
    expect(f.html).toContain("- - ask before deleting");
    expect(f.html).toContain("+ - be brief");
  });

  it("offers only Revert where the change is not on the card whole or the project shows titles only", () => {
    const partial = layerCard({ payload: { ...layerCard().payload, rulesComplete: false } });
    expect(formatManagerCard(partial, "full").buttons.map((b) => b.op)).toEqual(["revert"]);
    expect(formatManagerCard(layerCard(), "title").buttons.map((b) => b.op)).toEqual(["revert"]);
  });
});

describe("sending and pressing", () => {
  it("keeps the layer behind the button's code, on the server", async () => {
    const chat = connectChat(freshChat());
    const codes = new ButtonCodes<BridgeAction>();
    const card = layerCard();
    const queue = queueFor(client);
    new AssistantTelegramManagerCards({
      queue, codes,
      chatLink: async () => "http://localhost:8080/x", sessionLink: async () => "http://localhost:8080/assistant",
      relayCard: () => {}, isShowing: () => false, recipients: () => [chat], detailOf: () => "full", isOpen: () => true,
    }).send([card]);
    await fake.waitFor(() => fake.sent(Number(chat)).length === 1);
    await queue.whenIdle();
    const [m] = fake.sent(Number(chat));
    const buttons = m!.reply_markup!.inline_keyboard.flat().filter((b) => /Approve|Revert/.test(b.text));
    expect(buttons.map((b) => b.text)).toEqual(["Approve change", "Revert"]);
    for (const b of buttons) {
      expect(b.callback_data).toMatch(/^a:[A-Za-z0-9_-]{16}$/);
      expect(b.callback_data).not.toContain(SCOPE.id);
      expect(codes.peek(b.callback_data!, chat)).toMatchObject({ ok: true, action: { kind: "mcard", rulesHash: HASH, rulesScope: SCOPE } });
    }
  });

  it("decides the layer, not a project, when the card names one", async () => {
    const codes = new ButtonCodes<BridgeAction>();
    const layers: unknown[] = [];
    const projects: unknown[] = [];
    const replies = new AssistantTelegramCardReplies({
      codes, reply: () => {},
      decideLayer: async (scope, op, hash) => { layers.push([scope, op, hash]); },
      decideRules: async (name, op, hash) => { projects.push([name, op, hash]); },
    });
    const press = (action: BridgeAction) => replies.press("42", action as Extract<BridgeAction, { kind: "mcard" }>, "g");
    expect(await press({ kind: "mcard", cardId: "c1", op: "approve", rulesHash: HASH, projectName: "alpha", rulesScope: SCOPE })).toBe("Change approved.");
    expect(await press({ kind: "mcard", cardId: "c1", op: "revert", rulesHash: HASH, projectName: "", rulesScope: SCOPE })).toBe("Change reverted.");
    expect(layers).toEqual([[SCOPE, "approve", HASH], [SCOPE, "revert", HASH]]);
    // A manager's own change has no layer on its card and still goes through its project.
    expect(await press({ kind: "mcard", cardId: "c2", op: "revert", rulesHash: HASH, projectName: "alpha" })).toBe("Change reverted.");
    expect(projects).toEqual([["alpha", "revert", HASH]]);
  });

  it("says why when the change is no longer waiting", async () => {
    const codes = new ButtonCodes<BridgeAction>();
    const replies = new AssistantTelegramCardReplies({
      codes, reply: () => {},
      decideLayer: async () => { throw new Error("That rules change is no longer waiting"); },
    });
    const toast = await replies.press("42", { kind: "mcard", cardId: "c1", op: "approve", rulesHash: HASH, projectName: "", rulesScope: SCOPE }, "g");
    expect(toast).toBe("That rules change is no longer waiting");
  });
});
