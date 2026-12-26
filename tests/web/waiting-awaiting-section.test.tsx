/**
 * "Answered, waiting for the manager" in Waiting on you: a card answered in words leaves the list and its counts at once,
 * and waits here with what the user typed, when, and how the wait stands, until a card answers it.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const store = await import("../../src/web/stores/assistant-open-cards-store");
const awaiting = await import("../../src/web/stores/assistant-awaiting-cards-store");
const { awaitingState } = await import("../../src/web/components/assistant/waiting/waiting-awaiting-section");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
type Reply = import("../../src/shared/assistant-cards").CardReplyRequest;

afterAll(uninstallDom);

const NOW = Date.now();
const MIN = 60_000;
const reply = (id: string, words: string, extra: Partial<Reply> = {}): Reply =>
  ({ id, cardId: "x", state: "pending", reply: words, createdAt: NOW - 5 * MIN, updatedAt: NOW - 5 * MIN, unread: false, ...extra }) as Reply;
const card = (id: string, extra: Record<string, unknown> = {}): Card => ({
  id, kind: "needs_decision", projectName: "ppm", projectKey: "/p/ppm", sessionId: "mgr", title: `Card ${id}`, body: "", payload: {},
  status: "answered", answer: { by: "user", channel: "ppm", at: NOW - 5 * MIN, note: "You replied in PPM" }, createdAt: NOW - 60 * MIN, updatedAt: NOW, ...extra,
} as unknown as Card);

describe("which cards wait for the manager", () => {
  it("an answered card with a reply still owed waits for the manager; a pressed answer, an open card or a closed reply does not", () => {
    const asked = card("a", { replyRequests: [reply("r1", "Ủa đợt này ko có new feature gì à?")] });
    expect(awaiting.isAwaitingCard(asked)).toBe(true);
    expect(store.isWaitingCard(asked)).toBe(false);
    expect(store.waitingSplit([asked])).toEqual({ decisions: 0, reports: 0 });
    expect(awaiting.isAwaitingCard(card("ok", { answer: { by: "user", ok: true } }))).toBe(false);
    expect(awaiting.isAwaitingCard(card("o", { status: "open", replyRequests: [reply("r", "?")] }))).toBe(false);
    expect(awaiting.isAwaitingCard(card("c", { replyRequests: [reply("r", "?", { state: "closed" })] }))).toBe(false);
    expect(awaiting.isAwaitingCard(card("w", { status: "dismissed", answer: { by: "manager", withdrawn: { reason: "x" } }, replyRequests: [reply("r", "?")] }))).toBe(false);
  });

  it("keeps the oldest reply first and drops a card once nothing is owed on it", () => {
    const older = card("b", { replyRequests: [reply("rb", "first", { createdAt: NOW - 30 * MIN })] });
    const newer = card("a", { replyRequests: [reply("ra", "second", { createdAt: NOW - 5 * MIN })] });
    expect(awaiting.applyAwaitingCard([newer], older).map(c => c.id)).toEqual(["b", "a"]);
    const closed = card("b", { replyRequests: [reply("rb", "first", { state: "closed" })] });
    expect(awaiting.applyAwaitingCard([older, newer], closed).map(c => c.id)).toEqual(["a"]);
  });

  it("says how the wait stands in a few words", () => {
    expect(awaitingState(reply("r", "x"))).toBe("Waiting for the manager");
    expect(awaitingState(reply("r", "x", { managerReminded: true }))).toBe("Manager reminded");
    expect(awaitingState(reply("r", "x", { managerReminded: true, userNotified: true }))).toBe("Still waiting");
    expect(awaitingState(reply("r", "x", { state: "blocked" }))).toBe("Blocked");
  });
});

describe("the section in the Waiting window", () => {
  it("is folded with its count, opens to the words, time and state, and a row opens the card to read", async () => {
    const waiting = card("w", { kind: "done", status: "open", answer: null });
    const asked = card("a", { replyRequests: [reply("r1", "Ủa đợt này ko có new feature gì à?", { managerReminded: true })] });
    const blocked = card("b", { replyRequests: [reply("r2", "go?", { state: "blocked", createdAt: NOW - 50 * MIN })] });
    installGlobal("fetch", async (input: string | URL | Request) => {
      const url = String(input instanceof Request ? input.url : input);
      const json = (data: unknown) => new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
      if (url.includes("awaiting=1")) return json({ cards: [asked, blocked] });
      if (url.includes("snoozed=1")) return json({ cards: [] });
      return json({ cards: [waiting] });
    });
    store.useOpenCardsStore.setState({ cards: [waiting], error: null, departed: null });
    const view = await mount(<WaitingWindow metadata={{ waitingCard: "w", waitingRequest: "awaiting-1" }} />);
    try {
      await new Promise(r => setTimeout(r, 30));
      const section = view.container.querySelector("[data-waiting-awaiting]")!;
      expect(section).not.toBeNull();
      expect(section.textContent).toContain("Answered, waiting for the manager");
      expect(section.textContent).toContain("2");
      expect(section.querySelector("[data-awaiting-card]")).toBeNull();
      // Not counted: the list still has the one waiting card.
      expect(view.container.querySelectorAll("[data-waiting-item]").length).toBe(1);
      await click(section.querySelector("[data-waiting-awaiting-toggle]"));
      const rows = [...section.querySelectorAll<HTMLElement>("[data-awaiting-card]")];
      expect(rows.map(r => r.getAttribute("data-awaiting-card"))).toEqual(["b", "a"]);
      expect(rows[1]!.querySelector("[data-awaiting-words]")!.textContent).toContain("Ủa đợt này ko có new feature gì à?");
      expect(rows[1]!.textContent).toMatch(/\d\d:\d\d · Manager reminded/);
      expect(rows[0]!.querySelector("[data-awaiting-state]")!.getAttribute("data-awaiting-state")).toBe("blocked");
      await click(rows[1]!);
      await new Promise(r => setTimeout(r, 20));
      expect(view.container.querySelector("[data-waiting-detail]")!.getAttribute("data-waiting-detail")).toBe("a");
      expect(view.container.querySelector("[data-finished-card]")!.textContent).toContain("the manager's answer comes as a new card");
      // The card shows the reply with Ask again or Close request, from the card's own reply frame.
      expect(view.container.querySelector("[data-card-reply-requests]")).not.toBeNull();
    } finally { await view.unmount(); }
  });
});
