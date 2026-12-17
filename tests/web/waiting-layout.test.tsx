import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { waitingLayout, WAITING_NARROW_REM, WAITING_WIDE_REM } = await import("../../src/web/components/assistant/waiting/waiting-layout");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { useAssistantCardsStore } = await import("../../src/web/stores/assistant-cards-store");
const { flushHeldAnswers } = await import("../../src/web/components/assistant/waiting/waiting-held-answers");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

test("the layout follows the window's own width: narrow under 40rem, medium to 60rem, wide above; unmeasured counts as wide", () => {
  expect([WAITING_NARROW_REM, WAITING_WIDE_REM]).toEqual([40, 60]);
  for (const [width, layout] of [[360, "narrow"], [480, "narrow"], [639, "narrow"], [640, "medium"], [720, "medium"], [959, "medium"], [960, "wide"], [1024, "wide"], [1440, "wide"]] as const) {
    expect(waitingLayout(width)).toBe(layout);
  }
  for (const unknown of [0, null, undefined, Number.NaN]) expect(waitingLayout(unknown as number)).toBe("wide");
  // the root font size scales it: 40rem is 40rem whatever a rem is
  expect(waitingLayout(700, 20)).toBe("narrow");
});

const NOW = Date.now();
const card = (id: string, age: number) => ({
  id, kind: "needs_decision", title: `Title ${id}`, body: `Body of ${id}`, projectName: "alpha", projectKey: null, sessionId: "manager",
  status: "open", okOffered: true, createdAt: NOW - age * 60_000, updatedAt: NOW, answer: null,
  payload: { options: [{ id: "a", label: "Yes" }, { id: "b", label: "No" }], rev: 1 },
}) as unknown as Card;

/** The DOM has no layout: a window is as wide as the test says. */
function atWidth(width: number) {
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get() { return (this as HTMLElement).hasAttribute("data-waiting-window") ? width : 0; } });
  Object.defineProperty(HTMLElement.prototype, "getBoundingClientRect", { configurable: true, value() { return { width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0, x: 0, y: 0, toJSON() {} }; } });
}

async function open(width: number, waitingCard?: string) {
  atWidth(width);
  const cards = [card("a", 30), card("b", 20), card("c", 10)];
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards, card: cards[0] } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards, error: null, departed: null });
  useAssistantCardsStore.setState({ cards: null });
  const view = await mount(<WaitingWindow metadata={{ ...(waitingCard ? { waitingCard } : {}), waitingRequest: Math.random() }} />);
  const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
  const shown = (el: HTMLElement | null) => !!el && !el.classList.contains("hidden");
  return { view, $, shown, root: () => $("[data-waiting-window]")! };
}

test("narrow: one column, the list first, then a request with a Back button", async () => {
  const h = await open(480);
  try {
    expect(h.root().getAttribute("data-waiting-layout")).toBe("narrow");
    expect(h.root().className).toContain("@container/win");
    expect(h.$("[data-waiting-rail]")).toBeNull();
    expect(h.shown(h.$("[data-waiting-pane]"))).toBe(true);
    // nothing open yet on a phone-sized window: the request side is not drawn over the list
    expect(h.$("main")!.classList.contains("hidden")).toBe(true);
    await act(async () => { h.$("[data-waiting-item='b']")!.click(); });
    expect(h.$("[data-waiting-pane]")!.classList.contains("hidden")).toBe(true);
    expect(h.$("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("b");
    const back = h.view.container.querySelector<HTMLElement>("[aria-label='Back to the list']")!;
    expect(back.className).toContain("@[40rem]/win:hidden");
    await act(async () => { back.click(); });
    expect(h.$("[data-waiting-pane]")!.classList.contains("hidden")).toBe(false);
  } finally { await h.view.unmount(); flushHeldAnswers(); }
});

test("narrow: answering opens the next request's detail, and with none left the all-caught-up screen", async () => {
  const h = await open(360, "a");
  try {
    expect(h.$("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("a");
    await act(async () => { useOpenCardsStore.setState({ cards: [card("b", 20), card("c", 10)] }); });
    expect(h.$("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("b");
    expect(h.$("[data-waiting-pane]")!.classList.contains("hidden")).toBe(true);
    await act(async () => { useOpenCardsStore.setState({ cards: [] }); });
    expect(h.$("[data-waiting-empty]")?.textContent).toContain("all caught up");
  } finally { await h.view.unmount(); flushHeldAnswers(); }
});

test("medium: a collapsed sidebar beside the request, opening as the full list over it", async () => {
  const h = await open(720, "b");
  try {
    expect(h.root().getAttribute("data-waiting-layout")).toBe("medium");
    expect(h.$("[data-waiting-rail]")).not.toBeNull();
    expect(h.$("[data-waiting-pane]")).toBeNull();
    expect(h.$("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("b");
    expect([...h.view.container.querySelectorAll("[data-waiting-rail] [data-waiting-item]")].map(e => e.getAttribute("data-waiting-item"))).toEqual(["a", "b", "c"]);
    await act(async () => { h.$("[data-waiting-rail-toggle]")!.click(); });
    expect(h.$("[data-waiting-pane]")?.getAttribute("data-waiting-pane")).toBe("medium");
    expect(h.$("[data-waiting-rail-backdrop]")).not.toBeNull();
    // choosing a request closes the list and opens it; nothing else on screen moved
    await act(async () => { h.$("[data-waiting-pane] [data-waiting-item='c']")!.click(); });
    expect(h.$("[data-waiting-pane]")).toBeNull();
    expect(h.$("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("c");
  } finally { await h.view.unmount(); flushHeldAnswers(); }
});

test("wide: the list and the request side by side, as before", async () => {
  const h = await open(1440);
  try {
    expect(h.root().getAttribute("data-waiting-layout")).toBe("wide");
    expect(h.$("[data-waiting-rail]")).toBeNull();
    expect(h.$("[data-waiting-pane]")?.getAttribute("data-waiting-pane")).toBe("wide");
    expect(h.$("[data-waiting-pane]")!.className).toContain("w-[340px]");
    expect(h.$("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe("a");
  } finally { await h.view.unmount(); flushHeldAnswers(); }
});
