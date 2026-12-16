import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { flushHeldAnswers, undoHeldAnswer } = await import("../../src/web/components/assistant/waiting/waiting-held-answers");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind, title, body: `Body of ${title}`, projectName: id.startsWith("b") ? "beta" : "alpha", projectKey: null, sessionId: null, status: "open",
  createdAt: NOW - ageMin * 60_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;
const cards = [
  make("a-report", "done", "Sidebar review complete", 5),
  make("a-ask", "needs_decision", "Merge ppm/298?", 30, { okOffered: true, payload: { options: [{ id: "merge", label: "Merge now", description: "Merge and start the release check." }, { id: "hold", label: "Hold" }], rev: 1 } }),
  make("b-urgent", "urgent", "Review the release before handoff", 120, { okOffered: true, payload: { options: [{ id: "ok", label: "Go" }] } }),
  make("b-question", "question", "Which preview should we use?", 60),
];

async function open() {
  // The list follows the store (a resync after "Show everything" must not bring cards back); an answer returns the card as answered.
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: useOpenCardsStore.getState().cards ?? [], card: { ...cards[1], status: "answered", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards, error: null, departed: null });
  const view = await mount(<WaitingWindow />);
  const detail = () => view.container.querySelector("[data-waiting-detail]")?.getAttribute("data-waiting-detail");
  const key = async (k: string) => { await act(async () => { view.container.querySelector("[data-waiting-window]")!.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true })); }); };
  return { view, detail, key };
}

test("lists requests in groups, urgent first, then oldest first, and opens the first", async () => {
  const { view, detail } = await open();
  try {
    const groups = [...view.container.querySelectorAll("[data-waiting-group]")].map(g => g.getAttribute("data-waiting-group"));
    expect(groups).toEqual(["urgent", "answer", "read"]);
    expect([...view.container.querySelectorAll("[data-waiting-item]")].map(r => r.getAttribute("data-waiting-item"))).toEqual(["b-urgent", "b-question", "a-ask", "a-report"]);
    expect(detail()).toBe("b-urgent");
    expect(view.container.querySelector("[data-waiting-summary]")?.textContent).toBe("3 need an answer · 1 to read");
    expect(view.container.querySelector("[data-waiting-position]")?.textContent).toBe("1 of 4");
    expect(view.container.querySelector("[data-waiting-head] h2")?.textContent).toBe("Review the release before handoff");
    // the segmented control and the project chips carry their counts as text
    expect(view.container.querySelector("[role=tablist]")?.textContent).toBe("All4Needs answer3Reports1");
    expect(view.container.querySelector("nav[aria-label='Project filters']")?.textContent).toBe("All projectsalpha2beta2");
  } finally { await view.unmount(); }
});

test("↓/↑ and j/k walk the list in the order it is drawn", async () => {
  const { view, detail, key } = await open();
  try {
    await key("ArrowDown"); expect(detail()).toBe("b-question");
    await key("j"); expect(detail()).toBe("a-ask");
    expect(view.container.querySelector("[data-waiting-position]")?.textContent).toBe("3 of 4");
    await key("k"); expect(detail()).toBe("b-question");
    await key("ArrowUp"); await key("ArrowUp"); expect(detail()).toBe("b-urgent");
  } finally { await view.unmount(); }
});

test("a number answers with that choice, the inbox moves on, and Undo brings the request back", async () => {
  const { view, detail, key } = await open();
  try {
    await key("j"); await key("j");
    expect(detail()).toBe("a-ask");
    expect(view.container.querySelectorAll("[data-question-option]").length).toBe(2);
    await key("1");
    // a number only selects: nothing is held or sent until Enter
    expect(view.container.querySelector("[data-waiting-item='a-ask']")).not.toBeNull();
    expect(view.container.querySelector("[data-question-option='0']")?.hasAttribute("data-key-selected")).toBe(true);
    await key("Enter");
    // held for the undo window: gone from the list, the next request is open, the toast says what was answered
    expect(view.container.querySelector("[data-waiting-item='a-ask']")).toBeNull();
    expect(detail()).toBe("a-report");
    const toast = view.container.querySelector("[data-waiting-toast]");
    expect(toast?.textContent).toContain("Answered “Merge now”");
    await act(async () => { [...toast!.querySelectorAll("button")].find(b => b.textContent === "Undo")!.click(); });
    expect(view.container.querySelector("[data-waiting-item='a-ask']")).not.toBeNull();
    expect(detail()).toBe("a-ask");
    expect(undoHeldAnswer("a-ask")).toBeNull();
  } finally { await view.unmount(); flushHeldAnswers(); }
});

test("E marks a report read; typing in a field does not trigger keys", async () => {
  const requests: string[] = [];
  installGlobal("fetch", async (input: string | URL | Request) => {
    requests.push(String(input));
    return new Response(JSON.stringify({ ok: true, data: { card: { ...cards[0], status: "dismissed", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } });
  });
  useOpenCardsStore.setState({ cards, error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "a-report", waitingRequest: 1 }} />);
  try {
    const win = view.container.querySelector("[data-waiting-window]")!;
    expect(view.container.querySelector("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("a-report");
    const field = document.createElement("textarea");
    win.appendChild(field);
    await act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key: "e", bubbles: true })); });
    expect(requests.some(u => u.includes("/dismiss"))).toBe(false);
    field.remove();
    await act(async () => { win.dispatchEvent(new KeyboardEvent("keydown", { key: "e", bubbles: true })); await new Promise(r => setTimeout(r, 20)); });
    expect(requests).toContain("/api/assistant/cards/a-report/dismiss");
  } finally { await view.unmount(); }
});

test("a question is answered in the pinned area (tiles, own words), with one Open chat and a Dismiss that is off", async () => {
  const bodies: Record<string, unknown>[] = [];
  const multi = make("b-multi", "question", "Pick the platforms", 90, { sessionId: "manager", payload: { questions: [{ id: "p", header: "Platforms", question: "Which platforms?", multiSelect: true, allowsFreeText: true, options: [{ label: "iOS" }, { label: "Android" }, { label: "Web" }] }] } });
  const two = make("b-two", "question", "Two questions", 80, { sessionId: "manager", payload: { questions: [{ id: "a", question: "First?", allowsFreeText: false, options: [{ label: "Yes" }, { label: "No" }] }, { id: "b", question: "Second?", allowsFreeText: true, options: [{ label: "Red" }, { label: "Blue" }] }] } });
  const one = make("b-one", "question", "Which cover?", 70, { sessionId: "manager", payload: { questions: [{ id: "c", question: "Which cover?", allowsFreeText: true, options: [{ label: "A" }, { label: "B" }] }] } });
  const list = [multi, two, one];
  installGlobal("fetch", async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).includes("/answer")) bodies.push(JSON.parse(String(init?.body ?? "{}")));
    return new Response(JSON.stringify({ ok: true, data: { cards: list, card: { ...one, status: "answered", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } });
  });
  useOpenCardsStore.setState({ cards: list, error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "b-multi", waitingRequest: 7 }} />);
  const detail = () => view.container.querySelector("[data-waiting-detail]")!;
  const click = async (el: Element | undefined | null) => { await act(async () => { (el as HTMLElement).click(); await new Promise(r => setTimeout(r, 10)); }); };
  const flush = async () => { await act(async () => { flushHeldAnswers(); await new Promise(r => setTimeout(r, 20)); }); };
  try {
    // the old form is gone: no Skip, no Submit, no keys line, no "AI has a question"
    expect(detail().textContent).not.toMatch(/Skip|Submit|AI has a question|press O to type|Enter submit/);
    expect(view.container.querySelectorAll("[data-question-option]").length).toBe(3);
    expect(view.container.querySelector("[data-decision-reply]")?.getAttribute("placeholder")).toBe("Or answer in your own words…");
    // one Open chat in the window, in the top bar; Dismiss is there too, off for a question
    const named = (label: string) => [...view.container.querySelectorAll("[data-waiting-window] button")].filter(b => b.getAttribute("aria-label") === label || b.textContent?.trim() === label);
    expect(named("Open chat").length).toBe(1);
    expect(view.container.querySelector("[data-waiting-bar]")?.contains(named("Open chat")[0]!)).toBe(true);
    expect((named("Dismiss")[0] as HTMLButtonElement).disabled).toBe(true);
    // multi-select: tiles toggle, nothing is sent, then one send
    const send = () => view.container.querySelector<HTMLButtonElement>("[data-waiting-question-send]")!;
    expect(send().disabled).toBe(true);
    await click(view.container.querySelector("[data-question-option='0']"));
    await click(view.container.querySelector("[data-question-option='2']"));
    expect(bodies).toEqual([]);
    expect(view.container.querySelector("[data-question-option='0']")?.getAttribute("aria-pressed")).toBe("true");
    await click(view.container.querySelector("[data-question-option='0']"));
    await click(view.container.querySelector("[data-question-option='1']"));
    expect(view.container.querySelector("[data-waiting-question-count]")?.textContent).toBe("2 selected");
    expect(view.container.querySelectorAll("[data-tile-check='on']").length).toBe(2);
    await click(send());
    // held for the undo window like a decision: nothing sent yet, the toast says so; leaving sends it
    expect(bodies).toEqual([]);
    expect(view.container.querySelector("[data-waiting-toast]")?.textContent).toContain("Answered “Web, Android” · sending in 5 s");
    await flush();
    expect(bodies[0]).toMatchObject({ answersById: { p: ["Web", "Android"] } });
    // two questions: the first tile moves to the second, one send at the end
    bodies.length = 0;
    await act(async () => { useOpenCardsStore.setState({ cards: [two, one] }); });
    await click(view.container.querySelector("[data-waiting-item='b-two']"));
    await click(view.container.querySelector("[data-question-option='1']"));
    expect(view.container.querySelector("[data-waiting-active-question]")?.textContent).toBe("Second?");
    expect(bodies).toEqual([]);
    await click(view.container.querySelector("[data-question-option='0']"));
    await click(send());
    await flush();
    expect(bodies[0]).toMatchObject({ answersById: { a: ["No"], b: ["Red"] } });
    // one single-choice question: the press answers
    bodies.length = 0;
    await act(async () => { useOpenCardsStore.setState({ cards: [one] }); });
    await click(view.container.querySelector("[data-waiting-item='b-one']"));
    expect(view.container.querySelector("[data-waiting-question-send]")).toBeNull();
    await click(view.container.querySelector("[data-question-option='1']"));
    expect(bodies).toEqual([]);
    await flush();
    expect(bodies[0]).toMatchObject({ answersById: { c: ["B"] } });
  } finally { await view.unmount(); }
});

test("the project chip and the Reports segment narrow the list; nothing left shows the empty state", async () => {
  const { view } = await open();
  try {
    const click = async (el: Element | undefined | null) => { await act(async () => { (el as HTMLElement).click(); }); };
    const items = () => [...view.container.querySelectorAll("[data-waiting-item]")].map(r => r.getAttribute("data-waiting-item"));
    await click([...view.container.querySelectorAll("nav[aria-label='Project filters'] button")].find(b => b.textContent?.startsWith("beta")));
    expect(items()).toEqual(["b-urgent", "b-question"]);
    await click([...view.container.querySelectorAll("[role=tab]")].find(b => b.textContent?.startsWith("Reports")));
    expect(items()).toEqual([]);
    expect(view.container.textContent).toContain("Nothing matches these filters");
    await act(async () => { useOpenCardsStore.setState({ cards: [] }); });
    await click([...view.container.querySelectorAll("button")].find(b => b.textContent === "Show everything"));
    expect(view.container.textContent).toContain("You're all caught up");
    expect(view.container.querySelector("[data-waiting-summary]")?.textContent).toBe("All caught up");
  } finally { await view.unmount(); }
});
