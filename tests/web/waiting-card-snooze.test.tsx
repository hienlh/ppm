/**
 * Snooze on a "Waiting on you" card (ppm/468): the card leaves the list and the counts without being answered, waits
 * under "Snoozed" with Show now, and comes back on top when due. Written before the implementation (fail first).
 *
 * Contract pinned here:
 * - `isWaitingCard` is false for a card with `snoozedUntil`; `orderWaitingCards` puts a card that came back
 *   (`resurfacedAt`) first, newest first.
 * - `src/web/stores/assistant-snoozed-cards-store.ts`: `isSnoozedCard`, `applySnoozedCard` (soonest back first).
 * - `src/web/lib/assistant-cards-api.ts`: `snoozeAssistantCard`, `unsnoozeAssistantCard`, `fetchSnoozeChoices`,
 *   `fetchSnoozedCards`.
 * - `src/web/lib/assistant-card-snooze-text.ts`: `snoozeBackText(until, now, zone)`.
 * - The window: a Snooze button (`data-waiting-act="snooze"`, key Z) beside Dismiss, a menu of the server's choices
 *   (`data-snooze-choice`), a confirmation for a time after the card's deadline (`data-snooze-confirm`), and a
 *   "Snoozed" section (`data-waiting-snoozed`) whose rows (`data-snoozed-card`) have Show now.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const store = await import("../../src/web/stores/assistant-open-cards-store");
const snoozedStore = await import("../../src/web/stores/assistant-snoozed-cards-store");
const api = await import("../../src/web/lib/assistant-cards-api");
const { snoozeBackText } = await import("../../src/web/lib/assistant-card-snooze-text");
const { ACT_KEYS } = await import("../../src/web/components/assistant/waiting/waiting-inbox-model");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

afterAll(uninstallDom);

const NOW = Date.UTC(2026, 11, 24, 15, 30);
const HOUR = 3_600_000;
const card = (id: string, kind: Card["kind"], extra: Record<string, unknown> = {}): Card => ({
  id, kind, projectName: "ppm", projectKey: "/p/ppm", sessionId: "mgr", title: `Card ${id}`, body: "", payload: {},
  status: "open", answer: null, createdAt: NOW - HOUR, updatedAt: NOW - HOUR, ...extra,
} as unknown as Card);

const CHOICES = [
  { id: "1h", at: NOW + HOUR, label: "In 1 hour", detail: "16:30", afterDeadline: false },
  { id: "3h", at: NOW + 3 * HOUR, label: "In 3 hours", detail: "18:30", afterDeadline: false },
  { id: "evening", at: NOW + 3.5 * HOUR, label: "This evening", detail: "19:00", afterDeadline: false },
];

/** A fake server: answers the open list, the snoozed list and the choices, and records every POST. */
function server(open: Card[], snoozed: Card[] = [], choices = CHOICES) {
  const posts: Array<{ url: string; body: unknown }> = [];
  installGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input instanceof Request ? input.url : input);
    const json = (data: unknown) => new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
    if ((init?.method ?? "GET").toUpperCase() === "POST") {
      const body = init?.body ? JSON.parse(String(init.body)) : null;
      posts.push({ url, body });
      const id = decodeURIComponent(url.split("/cards/")[1]!.split("/")[0]!);
      const was = [...open, ...snoozed].find(c => c.id === id)!;
      return json({ card: url.endsWith("/snooze") ? { ...was, snoozedUntil: NOW + HOUR } : { ...was, snoozedUntil: null, resurfacedAt: NOW } });
    }
    if (url.includes("/snooze-choices")) {
      const asked = new URL(url, "http://localhost").searchParams.get("card");
      const expiresAt = (open.find(c => c.id === asked)?.payload as { expiresAt?: number } | undefined)?.expiresAt ?? null;
      return json({ choices, zone: "Europe/London", expiresAt });
    }
    if (url.includes("snoozed=1")) return json({ cards: snoozed });
    return json({ cards: open });
  });
  return posts;
}

const settle = () => new Promise(resolve => setTimeout(resolve, 20));

describe("which cards wait", () => {
  it("a snoozed card is not waiting and not counted, but stays open", () => {
    const snoozed = card("s", "needs_decision", { snoozedUntil: NOW + HOUR });
    expect(store.isWaitingCard(snoozed)).toBe(false);
    expect(store.applyOpenCard([card("a", "done")], snoozed).map(c => c.id)).toEqual(["a"]);
    expect(store.waitingSplit([card("a", "done"), snoozed])).toEqual({ decisions: 0, reports: 1 });
    expect(snoozedStore.isSnoozedCard(snoozed)).toBe(true);
    expect(snoozedStore.isSnoozedCard(card("x", "needs_decision", { snoozedUntil: NOW + HOUR, status: "answered" }))).toBe(false);
  });

  it("a card that came back is stepped through first, the newest reminder first, for 12 hours", () => {
    const now = Date.now();
    const ordered = store.orderWaitingCards([
      card("u", "urgent"),
      card("old-back", "done", { resurfacedAt: now - 10_000 }),
      card("d", "needs_decision"),
      card("new-back", "needs_decision", { resurfacedAt: now }),
      card("long-back", "needs_decision", { resurfacedAt: now - 13 * HOUR, createdAt: NOW - 2 * HOUR }),
    ]);
    // Back 13 hours ago: no longer on top, just the oldest decision.
    expect(ordered.map(c => c.id)).toEqual(["new-back", "old-back", "u", "long-back", "d"]);
  });

  it("the Snoozed list keeps open snoozed cards, the soonest back first", () => {
    let list: Card[] = [];
    list = snoozedStore.applySnoozedCard(list, card("late", "done", { snoozedUntil: NOW + 3 * HOUR }));
    list = snoozedStore.applySnoozedCard(list, card("soon", "needs_decision", { snoozedUntil: NOW + HOUR }));
    expect(list.map(c => c.id)).toEqual(["soon", "late"]);
    list = snoozedStore.applySnoozedCard(list, card("soon", "needs_decision", { snoozedUntil: null, resurfacedAt: NOW }));
    expect(list.map(c => c.id)).toEqual(["late"]);
    list = snoozedStore.applySnoozedCard(list, card("late", "done", { snoozedUntil: NOW + 3 * HOUR, status: "dismissed" }));
    expect(list).toEqual([]);
  });
});

describe("the card's own menu", () => {
  it("offers Snooze… on every card that waits, and not on one closed, snoozed already or a sign-in notice", async () => {
    const { cardMenuItems } = await import("../../src/web/components/assistant/cards/card-menu");
    const labels = (c: Card) => cardMenuItems(c, undefined, () => {}).map(i => i.label);
    expect(labels(card("d", "needs_decision"))).toContain("Snooze…");
    expect(labels(card("a", "approval", { payload: { requestId: "r" } }))).toContain("Snooze…");
    expect(labels(card("r", "done"))).toContain("Snooze…");
    expect(labels(card("x", "needs_decision", { status: "answered" }))).not.toContain("Snooze…");
    expect(labels(card("s", "needs_decision", { snoozedUntil: NOW + HOUR }))).not.toContain("Snooze…");
    expect(labels(card("m", "failed", { payload: { mcpServer: "linear" } }))).not.toContain("Snooze…");
    // A caller with no snooze to open (an older surface) shows the menu as before.
    expect(cardMenuItems(card("d", "needs_decision")).map(i => i.label)).not.toContain("Snooze…");
    // Snooze comes before Dismiss.
    const items = labels(card("d2", "needs_decision"));
    expect(items.indexOf("Snooze…")).toBeLessThan(items.indexOf("Dismiss"));
  });
});

describe("the words", () => {
  it("says when a snoozed card comes back, in the user's zone", () => {
    expect(snoozeBackText(NOW + HOUR, NOW, "Europe/London")).toBe("back at 16:30 today");
    expect(snoozeBackText(Date.UTC(2026, 11, 25, 9, 0), NOW, "Europe/London")).toBe("back tomorrow at 09:00");
    expect(snoozeBackText(Date.UTC(2026, 11, 28, 9, 0), NOW, "Europe/London")).toBe("back Mon 28 Dec 09:00");
    expect(snoozeBackText(NOW + HOUR, NOW, "Asia/Saigon")).toBe("back at 23:30 today");
  });

  it("Z is the Snooze key and no other button's", () => {
    expect(ACT_KEYS.z).toBe("snooze");
    expect(Object.values(ACT_KEYS).filter(a => a === "snooze")).toHaveLength(1);
  });
});

describe("the API", () => {
  it("snoozes by choice or by time, sends the card's version, and brings a card back", async () => {
    const posts = server([card("c1", "needs_decision")]);
    await api.snoozeAssistantCard("c1", { choice: "1h", rev: 2 });
    await api.snoozeAssistantCard("c1", { until: NOW + 5 * HOUR, confirmPastDeadline: true });
    await api.unsnoozeAssistantCard("c1");
    expect(posts.map(p => p.url.replace(/^https?:\/\/[^/]+/, ""))).toEqual([
      "/api/assistant/cards/c1/snooze", "/api/assistant/cards/c1/snooze", "/api/assistant/cards/c1/unsnooze",
    ]);
    expect(posts[0]!.body).toEqual({ choice: "1h", rev: 2 });
    expect(posts[1]!.body).toEqual({ until: NOW + 5 * HOUR, confirmPastDeadline: true });
    expect((await api.fetchSnoozeChoices("c1")).choices.map(c => c.id)).toEqual(["1h", "3h", "evening"]);
    expect(await api.fetchSnoozedCards()).toEqual({ cards: [] });
  });
});

describe("the window", () => {
  it("has a Snooze button beside Dismiss, also on a card that cannot be dismissed", async () => {
    const approval = card("ap", "approval", { payload: { requestId: "r1" } });
    server([approval]);
    store.useOpenCardsStore.setState({ cards: [approval], error: null, departed: null });
    const view = await mount(<WaitingWindow metadata={{ waitingCard: "ap", waitingRequest: "snooze-1" }} />);
    try {
      const bar = view.container.querySelector("[data-waiting-bar]")!;
      const snooze = bar.querySelector<HTMLButtonElement>("[data-waiting-act='snooze']")!;
      expect(snooze).not.toBeNull();
      expect(snooze.getAttribute("aria-label")).toBe("Snooze");
      expect(snooze.getAttribute("aria-keyshortcuts")).toBe("Z");
      expect(snooze.disabled).toBe(false);
      const acts = [...bar.querySelectorAll("[data-waiting-act]")].map(b => b.getAttribute("data-waiting-act"));
      expect(acts.indexOf("snooze")).toBe(acts.indexOf("dismiss") - 1);
    } finally { await view.unmount(); }
  });

  it("offers the server's times and snoozes with the chosen one", async () => {
    const decision = card("d1", "needs_decision", { payload: { rev: 4 } });
    const posts = server([decision]);
    store.useOpenCardsStore.setState({ cards: [decision], error: null, departed: null });
    const view = await mount(<WaitingWindow metadata={{ waitingCard: "d1", waitingRequest: "snooze-2" }} />);
    try {
      await click(view.container.querySelector("[data-waiting-act='snooze']"));
      await settle();
      const options = [...document.querySelectorAll("[data-snooze-choice]")];
      expect(options.map(o => o.getAttribute("data-snooze-choice"))).toEqual(["1h", "3h", "evening"]);
      expect(options[0]!.textContent).toContain("In 1 hour");
      expect(options[0]!.textContent).toContain("16:30");
      expect(document.querySelector("[data-snooze-pick-date]")).not.toBeNull();
      await click(options[0]!);
      await settle();
      expect(posts).toHaveLength(1);
      expect(posts[0]!.url).toContain("/api/assistant/cards/d1/snooze");
      expect(posts[0]!.body).toEqual({ choice: "1h", rev: 4 });
    } finally { await view.unmount(); }
  });

  it("asks once before snoozing past the card's deadline", async () => {
    const approval = card("ap2", "approval", { payload: { requestId: "r2", expiresAt: NOW + 40 * 60_000 } });
    const posts = server([approval], [], [
      { id: "before_deadline", at: NOW + 30 * 60_000, label: "10 min before it expires", detail: "16:00", afterDeadline: false },
      { id: "1h", at: NOW + HOUR, label: "In 1 hour", detail: "16:30", afterDeadline: true },
    ]);
    store.useOpenCardsStore.setState({ cards: [approval], error: null, departed: null });
    const view = await mount(<WaitingWindow metadata={{ waitingCard: "ap2", waitingRequest: "snooze-3" }} />);
    try {
      await click(view.container.querySelector("[data-waiting-act='snooze']"));
      await settle();
      expect(document.querySelector("[data-snooze-deadline-warning]")?.textContent).toContain("16:10");
      await click(document.querySelector("[data-snooze-choice='1h']"));
      await settle();
      expect(posts).toHaveLength(0);
      const confirm = document.querySelector("[data-snooze-confirm]")!;
      expect(confirm).not.toBeNull();
      await click(confirm.querySelector("[data-snooze-confirm-go]"));
      await settle();
      expect(posts[0]!.body).toEqual({ choice: "1h", confirmPastDeadline: true });
    } finally { await view.unmount(); }
  });

  it("lists snoozed cards under Snoozed with when they come back, and Show now brings one back", async () => {
    const waiting = card("w", "done");
    // The window reads "back at …" against the real clock.
    const snoozed = card("z", "needs_decision", { snoozedUntil: Date.now() + HOUR, snoozedAt: Date.now() - 60_000 });
    const posts = server([waiting], [snoozed]);
    store.useOpenCardsStore.setState({ cards: [waiting], error: null, departed: null });
    const view = await mount(<WaitingWindow metadata={{ waitingCard: "w", waitingRequest: "snooze-4" }} />);
    try {
      await settle();
      const section = view.container.querySelector("[data-waiting-snoozed]")!;
      expect(section).not.toBeNull();
      expect(section.textContent).toContain("Snoozed");
      expect(section.textContent).toContain("1");
      await click(section.querySelector("[data-waiting-snoozed-toggle]"));
      const row = section.querySelector("[data-snoozed-card='z']")!;
      expect(row.textContent).toContain("Card z");
      expect(row.textContent).toMatch(/back (at \d\d:\d\d today|tomorrow at \d\d:\d\d)/);
      await click([...row.querySelectorAll("button")].find(b => b.textContent?.trim() === "Show now") ?? null);
      await settle();
      expect(posts.map(p => p.url)).toEqual([expect.stringContaining("/api/assistant/cards/z/unsnooze")]);
    } finally { await view.unmount(); }
  });
});
