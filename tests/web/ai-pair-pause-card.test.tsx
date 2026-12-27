/**
 * The card two AI chats get when their loop guard pauses them (`payload.aiPair`): it lists what they
 * tried to say meanwhile, and "Let them keep talking" reopens them through the server in one press.
 * The Assistant's own pause, and a pause already lifted, show no such button.
 */
import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { BudgetCard, AI_PAIR_RESUME_LABEL } = await import("../../src/web/components/assistant/cards/outcome-card");
const { aiPairHeld } = await import("../../src/web/lib/card-handed-to");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const pause = {
  id: "11111111-2222-4333-8444-555555555555", kind: "budget", status: "open",
  title: "PPM paused QL PPM and QL Pex: they kept answering each other", body: "These two AI chats answered each other 8 times in a row without you.",
  payload: { aiPair: { key: "a|b", a: "a", b: "b", aTitle: "QL PPM", bTitle: "QL Pex", held: [{ title: "QL Pex", text: "Release S59 done", from: "s", project: "Pex", at: 1 }], heldMore: 2 } },
  projectName: null, sessionId: null, createdAt: Date.now(), updatedAt: 1, answer: null,
} as unknown as Card;

const button = (root: HTMLElement, text: string) => Array.from(root.querySelectorAll("button")).find(b => b.textContent?.includes(text));

test("the held messages are read defensively", () => {
  expect(aiPairHeld(pause.payload)).toEqual({ held: [{ title: "QL Pex", text: "Release S59 done" }], more: 2 });
  expect(aiPairHeld({ aiPair: { held: [null, { text: "" }, { text: "x" }], heldMore: "9" } })).toEqual({ held: [{ title: "AI chat", text: "x" }], more: 0 });
  expect(aiPairHeld({})).toEqual({ held: [], more: 0 });
  expect(AI_PAIR_RESUME_LABEL.toLowerCase()).not.toContain("continue");
});

test("a pause card shows what was held and its button reopens the pair", async () => {
  const calls: string[] = [];
  const changed: Card[] = [];
  installGlobal("fetch", async (url: unknown) => {
    calls.push(String(url));
    return new Response(JSON.stringify({ ok: true, data: { card: { ...pause, status: "resolved" } } }), { headers: { "Content-Type": "application/json" } });
  });
  const view = await mount(<BudgetCard card={pause} onCard={card => changed.push(card)} />);
  try {
    expect(view.container.textContent).toContain("AI chats paused");
    expect(view.container.textContent).toContain("Held while paused");
    expect(view.container.textContent).toContain("QL Pex:");
    expect(view.container.textContent).toContain("Release S59 done");
    expect(view.container.textContent).toContain("…and 2 more");
    await act(async () => {
      button(view.container, AI_PAIR_RESUME_LABEL)!.click();
      await new Promise(resolve => setTimeout(resolve, 10));
    });
    expect(calls.some(u => u.endsWith(`/api/assistant/cards/${pause.id}/resume-pair`))).toBe(true);
    expect(changed[0]?.status).toBe("resolved");
  } finally { await view.unmount(); }
});

test("no button on the Assistant's own pause or on a pause already lifted", async () => {
  for (const card of [{ ...pause, payload: {} }, { ...pause, status: "resolved" }] as Card[]) {
    const view = await mount(<BudgetCard card={card} onCard={() => {}} />);
    try {
      expect(button(view.container, AI_PAIR_RESUME_LABEL)).toBeUndefined();
      // The Assistant's own pause, still open, keeps its Dismiss; a card no longer open shows no buttons at all.
      if (card.status === "open") expect(button(view.container, "Dismiss")).toBeDefined();
    } finally { await view.unmount(); }
  }
});
