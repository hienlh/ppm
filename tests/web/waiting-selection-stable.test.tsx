import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { useAssistantCardsStore } = await import("../../src/web/stores/assistant-cards-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const MIN = 60_000;
const card = (id: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind: "needs_decision", title: `Title ${id}`, body: `Body of ${id}`, projectName: "alpha", projectKey: null, sessionId: "manager",
  status: "open", okOffered: true, createdAt: NOW - ageMin * MIN, updatedAt: NOW - ageMin * MIN, answer: null,
  payload: { options: [{ id: "a", label: "Yes" }, { id: "b", label: "No" }], rev: 1 }, ...extra,
}) as unknown as Card;

async function open(cards: Card[], first: string) {
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards, card: cards[0] } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards, error: null, departed: null });
  useAssistantCardsStore.setState({ cards: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: first, waitingRequest: Math.random() }} />);
  const shown = () => view.container.querySelector("[data-waiting-detail]")?.getAttribute("data-waiting-detail");
  const set = async (next: Card[]) => { await act(async () => { useOpenCardsStore.setState({ cards: next }); }); };
  return { view, shown, set };
}

test("a card that arrives, even an urgent one sorting to the top, never takes the screen from the one being read", async () => {
  const a = card("a", 30), b = card("b", 20), c = card("c", 10);
  const h = await open([a, b, c], "b");
  try {
    expect(h.shown()).toBe("b");
    await h.set([card("urgent", 1, { kind: "urgent" }), a, b, c]);
    expect(h.shown()).toBe("b");
    // an older card turning up (a reopened one) sorts above everything and still changes nothing on screen
    await h.set([card("old", 90), card("urgent", 1, { kind: "urgent" }), a, b, c]);
    expect(h.shown()).toBe("b");
  } finally { await h.view.unmount() }
});

test("when the open request leaves, the next one in the walking order opens, not the top and not a card that just arrived", async () => {
  const a = card("a", 40), b = card("b", 30), c = card("c", 20), d = card("d", 10);
  const h = await open([a, b, c, d], "b");
  try {
    expect(h.shown()).toBe("b");
    // while the user reads b, a (the oldest) leaves and a new card arrives
    await h.set([b, c, d, card("fresh", 1)]);
    expect(h.shown()).toBe("b");
    // b is answered and leaves: c opens, the neighbour it had
    await h.set([c, d, card("fresh", 1)]);
    expect(h.shown()).toBe("c");
  } finally { await h.view.unmount() }
});

test("answering the last card of the list opens the one before it", async () => {
  const a = card("a", 30), b = card("b", 20), c = card("c", 10);
  const h = await open([a, b, c], "c");
  try {
    expect(h.shown()).toBe("c");
    await h.set([a, b]);
    expect(h.shown()).toBe("b");
  } finally { await h.view.unmount() }
});

test("an answered card leaves at once and the next one opens; the same card coming back later does not pull the screen back", async () => {
  const a = card("a", 30), b = card("b", 20), c = card("c", 10);
  const h = await open([a, b, c], "a");
  try {
    expect(h.shown()).toBe("a");
    // the user sends a: the server takes it, a leaves the list, b (its neighbour) opens
    await h.set([b, c]);
    expect(h.shown()).toBe("b");
    // a comes back (the server reopened it, or it was restored) and a new card arrives: b stays
    await h.set([a, b, c, card("late", 2)]);
    expect(h.shown()).toBe("b");
  } finally { await h.view.unmount() }
});
test("the open request keeps its scroll position while another card updates", async () => {
  const a = card("a", 30, { body: "line\n\n".repeat(80) }), b = card("b", 20);
  const h = await open([a, b], "a");
  try {
    const scroller = () => h.view.container.querySelector<HTMLElement>("[data-waiting-detail] [data-waiting-scroll]")!;
    scroller().scrollTop = 120;
    await h.set([a, card("b", 20, { title: "Title b, updated", updatedAt: NOW + 5 }), card("n", 1)]);
    expect(h.shown()).toBe("a");
    expect(scroller().scrollTop).toBe(120);
  } finally { await h.view.unmount() }
});
