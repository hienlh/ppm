import { afterAll, beforeEach, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { flushHeldAnswers } = await import("../../src/web/components/assistant/waiting/waiting-held-answers");
const { sortedWaitingRows, waitingSections, readWaitingSort, writeWaitingSort } = await import("../../src/web/components/assistant/waiting/waiting-sort");
const { isSendChord, sendModifier } = await import("../../src/web/components/assistant/waiting/waiting-inbox-model");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind, title, body: `Body of ${title}`, projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - ageMin * 60_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;

beforeEach(() => { try { localStorage.clear(); } catch { /* none */ } });

// ---- Ctrl+Enter / Cmd+Enter sends the ticked answers --------------------------------------------------------

test("the chord is Ctrl or Cmd with Enter, and nothing else", () => {
  expect(isSendChord({ key: "Enter", ctrlKey: true })).toBe(true);
  expect(isSendChord({ key: "Enter", metaKey: true })).toBe(true);
  expect(isSendChord({ key: "Enter" })).toBe(false);
  expect(isSendChord({ key: "Enter", ctrlKey: true, shiftKey: true })).toBe(false);
  expect(isSendChord({ key: "Enter", ctrlKey: true, altKey: true })).toBe(false);
  expect(isSendChord({ key: "Enter", ctrlKey: true, isComposing: true })).toBe(false);
  expect(isSendChord({ key: "a", ctrlKey: true })).toBe(false);
  expect(sendModifier("MacIntel")).toBe("⌘");
  expect(sendModifier("iPhone")).toBe("⌘");
  expect(sendModifier("Win32")).toBe("Ctrl");
  expect(sendModifier("Linux x86_64")).toBe("Ctrl");
});

const multi = make("m-multi", "question", "Which platforms?", 30, { payload: { questions: [{ id: "p", header: "Platforms", question: "Pick every platform.", multiSelect: true, allowsFreeText: true, options: [{ label: "iOS" }, { label: "Android" }, { label: "Web" }] }] } });

async function openMulti() {
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: [multi], card: { ...multi, status: "answered", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards: [multi], error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: multi.id, waitingRequest: Math.random() }} />);
  const win = view.container.querySelector<HTMLElement>("[data-waiting-window]")!;
  const press = async (init: KeyboardEventInit, target: HTMLElement = win) => {
    const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...init });
    await act(async () => { target.dispatchEvent(event); await new Promise(r => setTimeout(r, 20)); });
    return event.defaultPrevented;
  };
  const tick = async (i: number) => act(async () => { view.container.querySelector<HTMLElement>(`[data-question-option="${i}"]`)!.click(); });
  return { view, win, press, tick, toast: () => view.container.querySelector("[data-waiting-toast]")?.textContent ?? "" };
}

test("multi-select: the Send answer button carries the chord on its cap and the hint line names it", async () => {
  const { view } = await openMulti();
  try {
    const cap = view.container.querySelector("[data-waiting-act='send-answers'] kbd");
    expect(cap?.textContent).toBe("Ctrl+↵");
    // the cap is for a desktop with a keyboard: a phone does not show it
    expect(cap?.className).toContain("@max-[40rem]/win:hidden");
    const hint = view.container.querySelector("[data-waiting-hint]")?.textContent ?? "";
    expect(hint).toContain("send answers");
    expect(hint).toContain("Ctrl");
  } finally { await view.unmount(); flushHeldAnswers(); }
});

test("multi-select: Ctrl+Enter sends the ticked answers, from the list and from inside the field; empty or composing does nothing", async () => {
  const { view, win, press, tick, toast } = await openMulti();
  try {
    // nothing ticked: the button is off, so the chord and a plain Enter do nothing
    expect(await press({ ctrlKey: true })).toBe(false);
    expect(await press({})).toBe(false);
    expect(toast()).toBe("");
    // Shift+Enter or Alt+Enter is not a send
    await tick(0); await tick(2);
    expect(await press({ shiftKey: true })).toBe(false);
    expect(await press({ altKey: true })).toBe(false);
    expect(toast()).toBe("");
    // an input method that is composing never sends
    expect(await press({ ctrlKey: true, isComposing: true })).toBe(false);
    expect(toast()).toBe("");
    // inside the field the chord still sends (Enter there sends words; the chord sends the ticked answers)
    const field = view.container.querySelector<HTMLTextAreaElement>("[data-waiting-detail] [data-decision-reply]")!;
    expect(field).not.toBeNull();
    expect(await press({ ctrlKey: true }, field)).toBe(true);
    expect(toast()).toContain("Answered");
    expect(toast()).toContain("iOS");
    expect(toast()).toContain("Web");
  } finally { await view.unmount(); flushHeldAnswers(); }
  const second = await openMulti();
  try {
    await second.tick(1);
    expect(await second.press({ metaKey: true })).toBe(true);
    expect(second.toast()).toContain("Android");
  } finally { await second.view.unmount(); flushHeldAnswers(); }
  // plain Enter, with the focus on nothing in particular, sends the ticked answers too
  const third = await openMulti();
  try {
    await third.tick(0);
    expect(await third.press({})).toBe(true);
    expect(third.toast()).toContain("iOS");
  } finally { await third.view.unmount(); flushHeldAnswers(); }
});

// ---- Sort ---------------------------------------------------------------------------------------------------

const urgent = make("s-urgent", "urgent", "Merge now?", 5, { payload: { options: [{ id: "a", label: "Yes" }], rev: 1 } });
const older = make("s-older", "needs_decision", "Provider choice", 240, { payload: { options: [{ id: "a", label: "A" }], rev: 1 } });
const mid = make("s-mid", "needs_decision", "Dark mode default", 75, { payload: { does: "Tells the manager to go ahead.", rev: 1 } });
const report = make("s-report", "done", "Build finished", 30);
const all = [urgent, older, mid, report];
const ids = (rows: readonly Card[]) => rows.map(c => c.id);

test("priority groups as ever; newest and oldest are one flat run by how long each has waited", () => {
  expect(ids(sortedWaitingRows(all, "priority"))).toEqual(["s-urgent", "s-older", "s-mid", "s-report"]);
  expect(waitingSections(sortedWaitingRows(all, "priority"), "priority").map(g => g.id)).toEqual(["urgent", "answer", "read"]);
  expect(ids(sortedWaitingRows(all, "newest"))).toEqual(["s-urgent", "s-report", "s-mid", "s-older"]);
  expect(ids(sortedWaitingRows(all, "oldest"))).toEqual(["s-older", "s-mid", "s-report", "s-urgent"]);
  const flat = waitingSections(sortedWaitingRows(all, "newest"), "newest");
  expect(flat.length).toBe(1);
  expect(flat[0]!.id).toBe("all");
  expect(waitingSections([], "newest")).toEqual([]);
});

test("the choice is remembered per device and bad or unavailable storage falls back to Priority", () => {
  expect(readWaitingSort()).toBe("priority");
  writeWaitingSort("oldest");
  expect(readWaitingSort()).toBe("oldest");
  localStorage.setItem("ppm-waiting-sort-v1", "sideways");
  expect(readWaitingSort()).toBe("priority");
  const real = Object.getOwnPropertyDescriptor(globalThis, "localStorage")!;
  Object.defineProperty(globalThis, "localStorage", { configurable: true, get() { throw new Error("blocked"); } });
  try {
    expect(readWaitingSort()).toBe("priority");
    expect(() => writeWaitingSort("newest")).not.toThrow();
  } finally { Object.defineProperty(globalThis, "localStorage", real); }
});

async function openList() {
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: all } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards: all, error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "s-urgent", waitingRequest: Math.random() }} />);
  const win = view.container.querySelector<HTMLElement>("[data-waiting-window]")!;
  const order = () => [...view.container.querySelectorAll("[data-waiting-item]")].map(n => n.getAttribute("data-waiting-item"));
  const detail = () => view.container.querySelector("[data-waiting-detail]")?.getAttribute("data-waiting-detail");
  const key = async (k: string) => act(async () => { win.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true })); await new Promise(r => setTimeout(r, 15)); });
  const choose = async (value: string) => act(async () => {
    const select = view.container.querySelector<HTMLSelectElement>("[data-waiting-sort]")!;
    Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, "value")!.set!.call(select, value);
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  return { view, order, detail, key, choose };
}

test("the sort control defaults to Priority with groups, and Newest/Oldest draw one flat list with no group heading", async () => {
  const { view, order, choose } = await openList();
  try {
    const select = view.container.querySelector<HTMLSelectElement>("[data-waiting-sort]")!;
    expect(select.value).toBe("priority");
    expect([...select.options].map(o => o.textContent)).toEqual(["Priority", "Newest first", "Oldest first"]);
    expect(order()).toEqual(["s-urgent", "s-older", "s-mid", "s-report"]);
    expect(view.container.querySelectorAll("[data-waiting-group]").length).toBe(3);
    expect(view.container.querySelector("[data-waiting-list] h3")).not.toBeNull();

    await choose("newest");
    expect(order()).toEqual(["s-urgent", "s-report", "s-mid", "s-older"]);
    expect(view.container.querySelectorAll("[data-waiting-group]").length).toBe(1);
    expect(view.container.querySelector("[data-waiting-list] h3")).toBeNull();
    // each row keeps its kind tile in the flat list
    expect(view.container.querySelector("[data-waiting-item='s-urgent'] [data-waiting-kind], [data-waiting-item='s-urgent'] svg")).not.toBeNull();

    await choose("oldest");
    expect(order()).toEqual(["s-older", "s-mid", "s-report", "s-urgent"]);
    expect(localStorage.getItem("ppm-waiting-sort-v1")).toBe("oldest");
  } finally { await view.unmount(); }
  // a fresh window on the same device starts where the last one left off
  const again = await openList();
  try {
    expect(again.view.container.querySelector<HTMLSelectElement>("[data-waiting-sort]")!.value).toBe("oldest");
    expect(again.order()).toEqual(["s-older", "s-mid", "s-report", "s-urgent"]);
  } finally { await again.view.unmount(); }
});

test("j and k walk the list in the order drawn, whichever sort is on", async () => {
  const { view, detail, key, choose } = await openList();
  try {
    expect(detail()).toBe("s-urgent");
    await key("j"); expect(detail()).toBe("s-older");
    await key("j"); expect(detail()).toBe("s-mid");
    await choose("newest");
    // the list is redrawn newest first: the open request stays, and the next one down is the next newest
    await key("j"); expect(detail()).toBe("s-older");
    await key("k"); expect(detail()).toBe("s-mid");
    await key("k"); expect(detail()).toBe("s-report");
    await key("k"); expect(detail()).toBe("s-urgent");
  } finally { await view.unmount(); }
});
