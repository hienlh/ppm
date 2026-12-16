/**
 * A card that waits on the user shows in the Assistant's stream as a compact row that opens the
 * Waiting window on it; it turns into its finished form the moment it stops waiting, whoever
 * ended it. The Waiting chip carries a dot while a card arrived after the window was last opened.
 */
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act, useEffect } = await import("react");
const { streamCards, cardNode, useAssistantStreamTimeline } = await import("../../src/web/components/assistant/use-assistant-stream-timeline");
const { waitingRowAction } = await import("../../src/web/components/assistant/cards/waiting-stream-row");
const { useAssistantCardsStore, applyAssistantCard } = await import("../../src/web/stores/assistant-cards-store");
const { useOpenCardsStore, applyOpenCardResult } = await import("../../src/web/stores/assistant-open-cards-store");
const { useAssistantWaitingStore } = await import("../../src/web/stores/assistant-waiting-store");
const { hasUnseenWaitingCards, markWaitingSeen, useWaitingSeenAt } = await import("../../src/web/stores/waiting-unseen-store");
const { AssistantWaitingChip } = await import("../../src/web/components/assistant/assistant-waiting-cards");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
type Item = import("../../src/web/components/chat/chat-timeline-extension").ChatTimelineItem;

afterAll(uninstallDom);

const card = (id: string, kind: Card["kind"], createdAt: number, extra: Partial<Card> = {}): Card => ({
  id, kind, projectName: "ppm", projectKey: "/p/ppm", sessionId: "mgr", title: `Card ${id}`, body: "", payload: {},
  status: "open", answer: null, createdAt, updatedAt: createdAt, ...extra,
} as unknown as Card);

const settle = () => act(async () => { await new Promise(r => setTimeout(r, 20)); });

/** Mounts the real timeline hook and hands back the items it builds, as they would be drawn. */
function Harness({ onItems }: { onItems: (items: Item[]) => void }) {
  const ext = useAssistantStreamTimeline();
  const items = ext.build([]).items;
  useEffect(() => onItems(items));
  return <div data-harness="">{items.map(i => <div key={i.key} data-item={i.key}>{i.node}</div>)}</div>;
}

describe("the stream's cards", () => {
  it("adds every waiting card the loaded pages do not hold, and honours the project filter", () => {
    const loaded = [card("old", "done", 1, { status: "dismissed" })];
    const open = [card("a", "needs_decision", 5), card("b", "needs_decision", 6, { projectName: "other" })];
    expect(streamCards(loaded, open, null).map(c => c.id).sort()).toEqual(["a", "b", "old"]);
    expect(streamCards(loaded, open, "ppm").map(c => c.id).sort()).toEqual(["a", "old"]);
  });

  it("takes a card held by both from whichever saw it change last", () => {
    const waiting = card("x", "needs_decision", 1);
    const answered = { ...waiting, status: "answered", updatedAt: 9 } as Card;
    expect(streamCards([waiting], [answered], null)[0]!.status).toBe("answered");
    expect(streamCards([answered], [waiting], null)[0]!.status).toBe("answered");
  });

  it("draws a waiting card as a row and a card that stopped waiting in its finished form", async () => {
    const draw = async (c: Card) => { const v = await mount(<>{cardNode(c)}</>); return v; };
    const waiting = await draw(card("w", "needs_decision", 1));
    expect(waiting.container.querySelector("[data-waiting-stream-row='w']")).not.toBeNull();
    expect(waiting.container.querySelector("[data-answered-card]")).toBeNull();
    await waiting.unmount();
    for (const status of ["answered", "dismissed"] as const) {
      const done = await draw(card("w", "needs_decision", 1, { status }));
      expect(done.container.querySelector("[data-waiting-stream-row]")).toBeNull();
      expect(done.container.querySelector("[data-answered-card='w']")).not.toBeNull();
      await done.unmount();
    }
    const report = await draw(card("r", "done", 1, { status: "dismissed" }));
    expect(report.container.querySelector("[data-waiting-stream-row]")).toBeNull();
    expect(report.container.querySelector("[data-assistant-card]")).not.toBeNull();
    await report.unmount();
  });

  it("names what the button does, and says nothing is answered in the stream", async () => {
    expect(waitingRowAction(card("a", "needs_decision", 1))).toBe("Answer");
    expect(waitingRowAction(card("b", "rules_change", 1))).toBe("Review");
    expect(waitingRowAction(card("c", "failed", 1))).toBe("Read");
    const view = await mount(<>{cardNode(card("a", "urgent", 1))}</>);
    try {
      const row = view.container.querySelector("[data-waiting-stream-row='a']")!;
      expect(row.textContent).toContain("Card a");
      expect(row.textContent).toContain("ppm");
      expect(row.textContent).toContain("Urgent decision");
      // One button: the answer is given in the Waiting window, never inline.
      expect(row.querySelectorAll("button").length).toBe(1);
      expect(row.querySelector("textarea, input")).toBeNull();
    } finally { await view.unmount(); }
  });

  it("the button opens the Waiting window on that card", async () => {
    const view = await mount(<>{cardNode(card("target", "needs_decision", Date.now()))}</>);
    try {
      (view.container.querySelector("[data-waiting-stream-open]") as HTMLButtonElement).click();
      const tab = Object.values(usePanelStore.getState().panels).flatMap(p => p.tabs).find(t => t.type === "waiting");
      expect(tab?.metadata?.waitingCard).toBe("target");
    } finally { await view.unmount(); }
  });
});

describe("a row follows its card", () => {
  beforeEach(() => {
    installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: [], nextBefore: null } }), { headers: { "Content-Type": "application/json" } }));
    useAssistantCardsStore.setState({ cards: [], filter: null, nextBefore: null });
    useOpenCardsStore.setState({ cards: [] });
  });

  const rows = (view: { container: HTMLElement }) => ({
    waiting: Array.from(view.container.querySelectorAll("[data-waiting-stream-row]")).map(e => e.getAttribute("data-waiting-stream-row")).sort(),
    finished: Array.from(view.container.querySelectorAll("[data-answered-card]")).map(e => e.getAttribute("data-answered-card")).sort(),
  });

  it("appears when a card arrives, and turns finished on an answer, a dismissal or an update from outside", async () => {
    const view = await mount(<Harness onItems={() => {}} />);
    try {
      await settle();
      const a = card("a", "needs_decision", Date.now()), b = card("b", "approval", Date.now() + 1), c = card("c", "question", Date.now() + 2);
      await act(async () => { for (const x of [a, b, c]) { applyAssistantCard(x); applyOpenCardResult(x); } });
      expect(rows(view)).toEqual({ waiting: ["c", "b", "a"].sort(), finished: [] });

      // Answered in the Waiting window: both stores take the card the action returned.
      const answered = { ...a, status: "answered", updatedAt: a.updatedAt + 10 } as Card;
      await act(async () => { applyAssistantCard(answered); applyOpenCardResult(answered); });
      // Dismissed there too.
      const dismissed = { ...b, status: "dismissed", updatedAt: b.updatedAt + 10 } as Card;
      await act(async () => { applyAssistantCard(dismissed); applyOpenCardResult(dismissed); });
      expect(rows(view).waiting).toEqual(["c"]);
      expect(rows(view).finished.sort()).toEqual(["a", "b"]);

      // Answered on Telegram or another device: only the server's `assistant:card` event arrives.
      const outside = { ...c, status: "answered", updatedAt: c.updatedAt + 10 } as Card;
      await act(async () => { window.dispatchEvent(new CustomEvent("assistant:card", { detail: { card: outside } })); });
      await settle();
      expect(rows(view).waiting).toEqual([]);
      expect(rows(view).finished.sort()).toEqual(["a", "b", "c"]);
    } finally { await view.unmount(); }
  });

  it("draws an open card that is older than the loaded history", async () => {
    const view = await mount(<Harness onItems={() => {}} />);
    try {
      await settle();
      await act(async () => { useOpenCardsStore.setState({ cards: [card("ancient", "needs_decision", 1)] }); });
      expect(rows(view).waiting).toEqual(["ancient"]);
    } finally { await view.unmount(); }
  });
});

describe("the unseen dot", () => {
  const dot = (view: { container: HTMLElement }) => view.container.querySelector("[data-waiting-unseen-dot]");

  it("counts only waiting cards that arrived after the last look", () => {
    const seenAt = 1000;
    expect(hasUnseenWaitingCards([card("old", "needs_decision", 900)], seenAt)).toBe(false);
    expect(hasUnseenWaitingCards([card("old", "needs_decision", 1000)], seenAt)).toBe(false);
    expect(hasUnseenWaitingCards([card("new", "needs_decision", 1001)], seenAt)).toBe(true);
    expect(hasUnseenWaitingCards([card("new", "needs_decision", 2000, { status: "answered" })], seenAt)).toBe(false);
    expect(hasUnseenWaitingCards([], seenAt)).toBe(false);
    expect(hasUnseenWaitingCards(null, seenAt)).toBe(false);
  });

  it("is set by a new card, cleared by opening the window, and left alone by old cards", async () => {
    installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: [] } }), { headers: { "Content-Type": "application/json" } }));
    const start = Date.now() - 60_000;
    useWaitingSeenAt.setState({ seenAt: start });
    useAssistantWaitingStore.setState({ total: 1, decisions: 1, reports: 0, byProject: {}, loaded: true });
    useOpenCardsStore.setState({ cards: [card("before", "needs_decision", start - 5)] });
    const view = await mount(<AssistantWaitingChip />);
    try {
      await settle();
      expect(dot(view)).toBeNull();
      expect(view.container.querySelector("[data-waiting-chip]")!.hasAttribute("data-waiting-unseen")).toBe(false);

      await act(async () => { useOpenCardsStore.setState({ cards: [card("before", "needs_decision", start - 5), card("fresh", "needs_decision", Date.now())] }); });
      expect(dot(view)).not.toBeNull();
      expect(view.container.querySelector("[data-waiting-chip]")!.getAttribute("aria-label")).toContain("new since you last looked");

      await act(async () => { (view.container.querySelector("[data-waiting-chip]") as HTMLButtonElement).click(); });
      expect(dot(view)).toBeNull();
      expect(Number(window.localStorage.getItem("ppm-waiting-seen-at-v1"))).toBeGreaterThanOrEqual(start);

      // A card created after the open sets it again; the old ones never do.
      await act(async () => { useOpenCardsStore.setState({ cards: [card("fresh", "needs_decision", Date.now() - 1), card("later", "needs_decision", Date.now() + 5_000)] }); });
      expect(dot(view)).not.toBeNull();
    } finally { await view.unmount(); }
  });

  it("opening takes the later of the browser's clock and the newest card, so a fast server clock cannot hold it on", () => {
    useWaitingSeenAt.setState({ seenAt: 1 });
    const ahead = Date.now() + 3_600_000;
    useOpenCardsStore.setState({ cards: [card("future", "needs_decision", ahead)] });
    markWaitingSeen();
    expect(hasUnseenWaitingCards(useOpenCardsStore.getState().cards, useWaitingSeenAt.getState().seenAt)).toBe(false);
  });
});
