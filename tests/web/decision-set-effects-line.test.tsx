/**
 * "Changes in Settings: …" (PPM's line about what a press changes) shows wherever a card is answered: the decision
 * set and the "Waiting on you" view, not only the card itself (ppm/327).
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement, createRef } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const store = await import("../../src/web/stores/assistant-open-cards-store");
const { DecisionSet } = await import("../../src/web/components/assistant/cards/decision-set/decision-set");
const { WaitingDecisionView } = await import("../../src/web/components/assistant/waiting/waiting-decision-view");
const { api } = await import("../../src/web/lib/api-client");
const { resetDecisionSet } = await import("../../src/web/stores/decision-set-store");
const { act } = await import("react");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const card = (payload: Card["payload"]): Card => ({
  id: "00000327-1111-1111-1111-111111111111", kind: "needs_decision", projectName: "demo", projectKey: "/p/demo", sessionId: "mgr-1",
  title: "Which time zone?", body: "", payload, okOffered: true, status: "open", answer: null, provenance: null, createdAt: 1_000, updatedAt: 1_000,
});
const CHOICES = card({ options: [
  { id: "london", label: "Move to London", effectsText: "Changes in Settings: Time zone → Europe/London." },
  { id: "stay", label: "Stay" },
] });
const OK = card({ effectsText: "Changes in Settings: Theme → Dark." });
const DRAFT = card({ draft: { to: "a@example.com", text: "Hi", sha256: "a".repeat(64) }, effectsText: "Changes in Settings: Theme → Dark." } as Card["payload"]);

let openList: Card[] = [];
let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
beforeEach(() => {
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
    if (url.startsWith("/api/assistant/cards/open")) return { cards: openList };
    if (url.startsWith("/api/assistant/managers")) return { managers: [] };
    return { cards: [], nextBefore: null };
  }) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
  await act(async () => { store.useOpenCardsStore.setState({ cards: null }); });
  resetDecisionSet();
});

const lines = () => [...view!.container.querySelectorAll("[data-question-option]")]
  .map((tile) => tile.querySelector("[data-card-choice-effects]")?.textContent ?? null);

const surfaces: Array<[string, (c: Card) => Promise<void>]> = [
  ["the decision set", async (c) => {
    openList = [c];
    view = await mount(createElement(DecisionSet));
    await act(async () => { store.resyncOpenCards(); await new Promise((r) => setTimeout(r, 0)); });
  }],
  ["Waiting on you", async (c) => {
    view = await mount(createElement(WaitingDecisionView, {
      card: c, answer: undefined, replyRef: createRef<HTMLTextAreaElement>(), busy: false,
      onSelect: () => {}, onSendSelected: () => {}, onReplyChange: () => {}, onSendReply: () => {}, onConfirm: () => {},
    } as never));
  }],
];

describe.each(surfaces)("the settings line in %s", (_name, show) => {
  it("sits under the choice that changes a setting, and no other", async () => {
    await show(CHOICES);
    expect(lines()).toEqual(["Changes in Settings: Time zone → Europe/London.", null]);
  });

  it("sits under the card's OK, with or without a draft", async () => {
    await show(OK);
    expect(lines()).toEqual(["Changes in Settings: Theme → Dark."]);
    await view!.unmount();
    await act(async () => { store.useOpenCardsStore.setState({ cards: null }); });
    resetDecisionSet();
    await show(DRAFT);
    expect(lines()).toEqual(["Changes in Settings: Theme → Dark."]);
  });
});
