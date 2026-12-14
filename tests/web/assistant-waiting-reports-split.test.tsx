/**
 * "Waiting on you" counts the done and failed reports the user has not dismissed beside the decisions
 * (ppm/233), and the chip says how that splits ("3 to decide · 28 reports") rather than one number.
 */
import { afterAll, describe, expect, it, spyOn } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const store = await import("../../src/web/stores/assistant-open-cards-store");
const { parseWaiting, waitingSplitText, waitingParts, useAssistantWaitingStore } = await import("../../src/web/stores/assistant-waiting-store");
const { WaitingCounts, waitingCountLabel } = await import("../../src/web/components/assistant/waiting-counts");
const { AssistantWaitingChip } = await import("../../src/web/components/assistant/assistant-waiting-cards");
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

  it("uses the server's project parts and totals, including reports-only and unassigned buckets", () => {
    const counts = parseWaiting({ total: 8, decisions: 3, reports: 5, byProject: { alpha: 4, beta: 3, "": 1 },
      byProjectSplit: { alpha: { decisions: 3, reports: 1 }, beta: { decisions: 0, reports: 3 }, "": { decisions: 0, reports: 1 } } })!;
    const parts = Object.keys(counts.byProject).map((p) => waitingParts(counts, p));
    expect(parts.reduce((sum, p) => sum + p.decisions, 0)).toBe(waitingParts(counts).decisions);
    expect(parts.reduce((sum, p) => sum + p.reports, 0)).toBe(waitingParts(counts).reports);
    expect(waitingParts(counts, "")).toEqual({ decisions: 0, reports: 1 });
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

  it("shows both server counts even when the navigation list temporarily differs", async () => {
    const cards = [card("d1", "needs_decision", 1), card("d2", "urgent", 2), card("r1", "done", 3), card("r2", "failed", 4), card("r3", "done", 5)];
    serve(cards);
    useAssistantWaitingStore.setState({ total: 5, decisions: 2, reports: 3, byProject: { ppm: 5 }, loaded: true });
    const view = await mount(<AssistantWaitingChip />);
    try {
      await settle();
      const chip = view.container.querySelector("[data-waiting-dock]")!;
      expect(chip.getAttribute("data-waiting-count")).toBe("5");
      expect(chip.getAttribute("aria-label")).toBe(`Waiting on you: ${waitingCountLabel(2, 3)}`);
      expect(chip.querySelector("[data-waiting-split]")?.textContent).toBe("2·3");
      expect(chip.querySelector("[data-waiting-position]")?.textContent).toBe("1/5");

      await act(async () => { store.useOpenCardsStore.setState({ cards: cards.filter((c) => !store.isReportCard(c)) }); });
      expect(chip.querySelector("[data-waiting-split]")?.textContent).toBe("2·3");
      await act(async () => { useAssistantWaitingStore.setState({ total: 2, decisions: 2, reports: 0 }); });
      expect(chip.querySelector("[data-waiting-split]")?.textContent).toBe("2·0");
    } finally {
      await view.unmount();
    }
  });

  it("renders zero decisions, grey reports and an English explanation", async () => {
    const view = await mount(<WaitingCounts decisions={0} reports={31} />);
    try {
      expect(view.container.textContent).toBe("0·31");
      expect(view.container.querySelector("[data-waiting-decisions]")?.className).toContain("text-primary");
      expect(view.container.querySelector("[data-waiting-reports]")?.className).toContain("text-text-secondary");
      expect(view.container.querySelector("[title]")?.getAttribute("title")).toBe(waitingCountLabel(0, 31));
    } finally { await view.unmount(); }
  });

  it("explains a long press without activating the surrounding button", async () => {
    const { toast } = await import("sonner");
    const explanation = spyOn(toast, "info").mockImplementation(() => "test");
    let clicks = 0;
    const view = await mount(<button onClick={() => clicks++}><WaitingCounts decisions={17} reports={31} /></button>);
    try {
      const counts = view.container.querySelector("[data-waiting-split]")!;
      await act(async () => {
        counts.dispatchEvent(new Event("touchstart", { bubbles: true }));
        await new Promise((resolve) => setTimeout(resolve, 550));
      });
      expect(explanation).toHaveBeenCalledWith(waitingCountLabel(17, 31));
      await act(async () => { counts.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
      expect(clicks).toBe(0);
    } finally { explanation.mockRestore(); await view.unmount(); }
  });
});
