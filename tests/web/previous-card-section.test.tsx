import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { PreviousCardSection } = await import("../../src/web/components/assistant/cards/previous-card-section");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, title: string, extra: Partial<Card> = {}) => ({
  id, kind: "done", title, body: `Body of ${title}`, projectName: "alpha", projectKey: null, sessionId: "manager", status: "answered",
  createdAt: NOW - 60_000, updatedAt: NOW, answer: { by: "user", channel: "ppm", at: NOW, note: "You replied in PPM" }, payload: {}, ...extra,
}) as unknown as Card;
const request = (id: string, reply: string) => ({ id, cardId: "x", state: "pending", reply, createdAt: 1, updatedAt: 1, unread: false });

// A chain of three: A was replied to (r1) and B answered; B was replied to (r2) and C answered.
const a = make("a", "First question", { status: "dismissed", replyRequests: [request("r1", "Why this one?")] as Card["replyRequests"] });
const b = make("b", "The manager's answer", { payload: { replyTo: { cardId: "a", replyId: "r1", title: "First question" } }, replyRequests: [request("r2", "And the second?")] as Card["replyRequests"] });
const c = make("c", "Second answer", { status: "open", payload: { replyTo: { cardId: "b", replyId: "r2", title: "The manager's answer" }, filedByPpm: true } });
// A card the manager filed in place of one the user had typed questions on (`supersedes`, no reply link), then answered in turn.
const typed = (id: string, reply: string, minutesAgo: number) => ({ ...request(id, reply), cardId: "s1", state: "closed", createdAt: NOW - minutesAgo * 60_000 });
const s1 = make("s1", "Release notes", { status: "dismissed", replyRequests: [
  typed("q9", "Ủa đợt này ko có new feature gì à?", 9), typed("q8", "Còn bản sửa lỗi?", 8),
] as Card["replyRequests"] });
const s2 = make("s2", "Release notes, again", { status: "answered", payload: { supersedes: [{ id: "s1", title: "Release notes" }] }, replyRequests: [request("r9", "OK, but name them")] as Card["replyRequests"] });
const d = make("d", "Named", { status: "open", payload: { replyTo: { cardId: "s2", replyId: "r9", title: "Release notes, again" } } });
const byId: Record<string, Card> = { a, b, c, s1, s2, d };

function stubFetch(failFor: string[] = []) {
  const asked: string[] = [];
  installGlobal("fetch", async (url: string | URL | Request) => {
    const id = decodeURIComponent(String(url).split("/cards/")[1] ?? "");
    asked.push(id);
    if (failFor.includes(id) || !byId[id]) return new Response(JSON.stringify({ ok: false, error: "No such card" }), { status: 404, headers: { "Content-Type": "application/json" } });
    return new Response(JSON.stringify({ ok: true, data: { card: byId[id], cards: [] } }), { headers: { "Content-Type": "application/json" } });
  });
  return asked;
}
const settle = () => act(async () => { await new Promise(r => setTimeout(r, 20)); });

test("a card with no reply link draws nothing", async () => {
  stubFetch();
  const view = await mount(<PreviousCardSection card={a} />);
  try { expect(view.container.querySelector("[data-previous-card]")).toBeNull(); } finally { await view.unmount(); }
});

test("it is closed until pressed, loads nothing before that, and uses container-width classes only", async () => {
  const asked = stubFetch();
  const view = await mount(<PreviousCardSection card={b} />);
  try {
    const toggle = view.container.querySelector<HTMLButtonElement>("[data-previous-card-toggle]")!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.textContent).toContain("Previous card");
    expect(toggle.textContent).toContain("First question");
    expect(view.container.querySelector("[data-previous-card-body]")).toBeNull();
    expect(asked).toEqual([]);
    // laid out by the window's own width, never the viewport: no `md:` layout class (the button's own 28/26px size is the shared control size)
    expect(view.container.innerHTML).not.toMatch(/(^|[\s"])(max-)?md:(flex|grid|hidden|block|inline|w-|px-6|pt-|gap|space|col)/);
  } finally { await view.unmount(); }
});

test("opened, it loads the older card once and shows its title, its words and the user's reply; a closed card is readable", async () => {
  const asked = stubFetch();
  const view = await mount(<PreviousCardSection card={b} />);
  try {
    await act(async () => { view.container.querySelector<HTMLElement>("[data-previous-card-toggle]")!.click(); });
    await settle();
    const shown = view.container.querySelector("[data-previous-card-shown]")!;
    expect(shown.getAttribute("data-previous-card-shown")).toBe("a");
    expect(shown.textContent).toContain("First question");
    expect(shown.textContent).toContain("Body of First question");
    expect(shown.textContent).toContain("dismissed");
    expect(view.container.querySelector("[data-previous-card-reply]")?.textContent).toContain("Why this one?");
    // read only: nothing on it answers or changes the older card
    expect(shown.querySelector("[data-card-actions], [data-question-option], [data-waiting-act]")).toBeNull();
    // closing and opening again does not load it again
    await act(async () => { view.container.querySelector<HTMLElement>("[data-previous-card-toggle]")!.click(); });
    await act(async () => { view.container.querySelector<HTMLElement>("[data-previous-card-toggle]")!.click(); });
    await settle();
    expect(asked).toEqual(["a"]);
  } finally { await view.unmount(); }
});

test("a chain of three can be walked back and forth, each card with the reply that led to the next", async () => {
  const asked = stubFetch();
  const view = await mount(<PreviousCardSection card={c} />);
  const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
  const press = async (s: string) => { await act(async () => { $(s)!.click(); }); await settle(); };
  try {
    await press("[data-previous-card-toggle]");
    expect($("[data-previous-card-shown]")!.getAttribute("data-previous-card-shown")).toBe("b");
    expect($("[data-previous-card-reply]")!.textContent).toContain("And the second?");
    expect($("[data-previous-card-newer]")).toBeNull();
    await press("[data-previous-card-older]");
    expect($("[data-previous-card-shown]")!.getAttribute("data-previous-card-shown")).toBe("a");
    expect($("[data-previous-card-reply]")!.textContent).toContain("Why this one?");
    expect($("[data-previous-card-older]")).toBeNull(); // the oldest has no link of its own
    await press("[data-previous-card-newer]");
    expect($("[data-previous-card-shown]")!.getAttribute("data-previous-card-shown")).toBe("b");
    expect(asked).toEqual(["b", "a"]); // going back to a newer one loads nothing
  } finally { await view.unmount(); }
});

test("a card that replaced an older one leads back to it, with every question typed on it and when", async () => {
  const asked = stubFetch();
  const view = await mount(<PreviousCardSection card={s2} />);
  const $$ = (q: string) => [...view.container.querySelectorAll<HTMLElement>(q)];
  try {
    expect(view.container.querySelector("[data-previous-card-toggle]")!.textContent).toContain("Release notes");
    await act(async () => { view.container.querySelector<HTMLElement>("[data-previous-card-toggle]")!.click(); });
    await settle();
    expect(view.container.querySelector("[data-previous-card-shown]")!.getAttribute("data-previous-card-shown")).toBe("s1");
    const replies = $$("[data-previous-card-reply]").map(e => e.textContent ?? "");
    expect(replies.length).toBe(2);
    expect(replies[0]).toContain("Ủa đợt này ko có new feature gì à?");
    expect(replies[1]).toContain("Còn bản sửa lỗi?");
    for (const r of replies) expect(r).toMatch(/Your reply · \S/);
    expect(asked).toEqual(["s1"]);
  } finally { await view.unmount(); }
});

test("a chain that mixes answers and replacements walks back to its first card", async () => {
  const asked = stubFetch();
  const view = await mount(<PreviousCardSection card={d} />);
  const $ = (q: string) => view.container.querySelector<HTMLElement>(q);
  const press = async (q: string) => { await act(async () => { $(q)!.click(); }); await settle(); };
  try {
    await press("[data-previous-card-toggle]");
    expect($("[data-previous-card-shown]")!.getAttribute("data-previous-card-shown")).toBe("s2");
    // the link names one reply: only that one is shown
    expect(view.container.querySelectorAll("[data-previous-card-reply]").length).toBe(1);
    expect($("[data-previous-card-reply]")!.textContent).toContain("OK, but name them");
    await press("[data-previous-card-older]");
    expect($("[data-previous-card-shown]")!.getAttribute("data-previous-card-shown")).toBe("s1");
    expect($("[data-previous-card-older]")).toBeNull();
    expect(asked).toEqual(["s2", "s1"]);
  } finally { await view.unmount(); }
});

test("a card that cannot be loaded says so and Retry tries again", async () => {
  stubFetch(["a"]);
  const view = await mount(<PreviousCardSection card={b} />);
  try {
    await act(async () => { view.container.querySelector<HTMLElement>("[data-previous-card-toggle]")!.click(); });
    await settle();
    expect(view.container.querySelector("[data-previous-card-error]")?.textContent).toContain("could not be loaded");
    expect(view.container.querySelector("[data-previous-card-shown]")).toBeNull();
    const asked = stubFetch();
    await act(async () => { [...view.container.querySelectorAll("[data-previous-card-error] button")].find(x => x.textContent === "Retry")!.click(); });
    await settle();
    expect(asked).toEqual(["a"]);
    expect(view.container.querySelector("[data-previous-card-shown]")).not.toBeNull();
  } finally { await view.unmount(); }
});

test("the Waiting window shows it on a report that answers a reply, closed, and another card leaves nothing of it", async () => {
  stubFetch();
  const other = make("o", "Unrelated", { status: "open", payload: {} });
  useOpenCardsStore.setState({ cards: [c, other], error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "c", waitingRequest: Math.random() }} />);
  try {
    const detail = () => view.container.querySelector("[data-waiting-detail]")!;
    expect(detail().querySelector("[data-previous-card]")).not.toBeNull();
    expect(detail().querySelector("[data-previous-card-body]")).toBeNull();
    await act(async () => { view.container.querySelector<HTMLElement>("[data-waiting-item='o']")!.click(); });
    expect(detail().querySelector("[data-previous-card]")).toBeNull();
  } finally { await view.unmount(); }
});
