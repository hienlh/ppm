/**
 * "Waiting on you" counts the done and failed reports the user has not dismissed beside the decisions
 * (ppm/233), and the chip says how that splits ("3 to decide · 28 reports") rather than one number.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const store = await import("../../src/web/stores/assistant-open-cards-store");
const { parseWaiting } = await import("../../src/web/stores/assistant-waiting-store");
const { AssistantWaitingChip, waitingSplitText } = await import("../../src/web/components/assistant/assistant-waiting-cards");
const { managerChatWaitingCards } = await import("../../src/web/components/assistant/manager-chat-waiting-cards");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

afterAll(uninstallDom);

const card = (id: string, kind: Card["kind"], createdAt: number, status: Card["status"] = "open"): Card => ({
  id,
  kind,
  projectName: "ppm",
  projectKey: "/p/ppm",
  sessionId: "mgr",
  title: `Card ${id}`,
  body: "",
  payload: {},
  status,
  answer: null,
  createdAt,
  updatedAt: createdAt,
} as unknown as Card);

describe("waiting reports", () => {
  it("counts an open done or failed report as waiting, never a dismissed one", () => {
    expect(store.isWaitingCard(card("a", "done", 1))).toBe(true);
    expect(store.isWaitingCard(card("b", "failed", 1))).toBe(true);
    expect(store.isWaitingCard(card("c", "done", 1, "dismissed"))).toBe(false);
    expect(store.isWaitingCard(card("d", "digest", 1))).toBe(false);
    expect(store.isWaitingCard(card("e", "needs_decision", 1))).toBe(true);
  });

  it("steps through urgent first, then decisions, then reports, oldest first in each", () => {
    const ordered = store.orderWaitingCards([
      card("r1", "done", 1),
      card("d2", "needs_decision", 5),
      card("u", "urgent", 9),
      card("d1", "approval", 2),
      card("r2", "failed", 0),
    ]);
    expect(ordered.map((c) => c.id)).toEqual(["u", "d1", "d2", "r2", "r1"]);
    expect(store.waitingSplit(ordered)).toEqual({ decisions: 3, reports: 2 });
  });

  it("words the split, and says nothing when there is no report", () => {
    expect(waitingSplitText(3, 28)).toBe("3 to decide · 28 reports");
    expect(waitingSplitText(0, 1)).toBe("1 report");
    expect(waitingSplitText(2, 1, ", ")).toBe("2 to decide, 1 report");
    expect(waitingSplitText(4, 0)).toBeNull();
  });

  it("reads the split from the counts when the server sends it", () => {
    expect(parseWaiting({ total: 5, byProject: { ppm: 5 }, decisions: 2, reports: 3 })).toEqual({ total: 5, byProject: { ppm: 5 }, decisions: 2, reports: 3 });
    expect(parseWaiting({ total: 5, byProject: {} })).toEqual({ total: 5, byProject: {} });
  });

  it("keeps reports out of a manager chat's own bar", () => {
    const mine = managerChatWaitingCards([card("r", "done", 1), card("d", "needs_decision", 2), card("q", "question", 3)], "mgr");
    expect(mine.map((c) => c.id)).toEqual(["d"]);
  });
});

describe("AssistantWaitingChip", () => {
  const serve = (cards: Card[]) =>
    installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards } }), { headers: { "Content-Type": "application/json" } }));
  const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });

  it("shows decisions and reports apart, and only the red count when there is no report", async () => {
    const cards = [card("d1", "needs_decision", 1), card("d2", "urgent", 2), card("r1", "done", 3), card("r2", "failed", 4), card("r3", "done", 5)];
    serve(cards);
    const view = await mount(<AssistantWaitingChip />);
    try {
      await settle();
      const chip = view.container.querySelector("[data-waiting-dock]")!;
      expect(chip.getAttribute("data-waiting-count")).toBe("5");
      expect(chip.getAttribute("aria-label")).toBe("Waiting on you: 2 to decide, 3 reports");
      expect(chip.querySelector("[data-waiting-split]")?.textContent).toBe("2 to decide·3 reports");
      expect(chip.querySelector("[data-waiting-position]")?.textContent).toBe("1/5");

      await act(async () => { store.useOpenCardsStore.setState({ cards: cards.filter((c) => !store.isReportCard(c)) }); });
      expect(chip.querySelector("[data-waiting-split]")).toBeNull();
      expect(chip.textContent).toContain("Waiting2");
    } finally {
      await view.unmount();
    }
  });
});
