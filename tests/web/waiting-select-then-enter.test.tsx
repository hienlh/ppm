import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { selectKeyStep, getKeySelection, clearKeySelection, KEY_SELECTION_HINT } = await import("../../src/web/components/assistant/waiting/waiting-key-selection");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

// ---- the pure half: what a key does, given what the window can see --------------------------------------------------

const ctx = (over: Partial<Parameters<typeof selectKeyStep>[1]> = {}): Parameters<typeof selectKeyStep>[1] => ({
  inField: false, neutral: true, selection: null, sendReady: false, choiceSends: () => true, actReady: () => true, ...over,
});
const digit = (n: number) => ({ type: "choose", index: n - 1 }) as const;

test("a digit selects a tile that sends, ticks one that only picks, and does nothing for a tile that is not there", () => {
  expect(selectKeyStep({ key: "2" }, ctx(), digit(2))).toEqual({ type: "arm", selection: { kind: "choice", index: 1 } });
  expect(selectKeyStep({ key: "2" }, ctx({ choiceSends: () => false }), digit(2))).toEqual({ type: "toggle", index: 1 });
  expect(selectKeyStep({ key: "9" }, ctx({ choiceSends: () => null }), digit(9))).toBeNull();
});

test("A and D select Allow/Approve and Deny/Revert, and only when that button is on", () => {
  expect(selectKeyStep({ key: "a" }, ctx(), { type: "act", act: "approve" })).toEqual({ type: "arm", selection: { kind: "act", act: "approve" } });
  expect(selectKeyStep({ key: "d" }, ctx(), { type: "act", act: "decline" })).toEqual({ type: "arm", selection: { kind: "act", act: "decline" } });
  expect(selectKeyStep({ key: "a" }, ctx({ actReady: () => false }), { type: "act", act: "approve" })).toBeNull();
  // the keys that do not answer are not this module's: the window acts on them at once
  for (const act of ["changes", "dismiss", "chat"] as const) expect(selectKeyStep({ key: "c" }, ctx(), { type: "act", act })).toBeNull();
  expect(selectKeyStep({ key: "e" }, ctx(), { type: "read" })).toBeNull();
  expect(selectKeyStep({ key: "r" }, ctx(), { type: "reply" })).toBeNull();
});

test("Enter sends the selection, else the ticked answers; only with the focus on nothing in particular", () => {
  const selected = { kind: "choice", index: 0 } as const;
  expect(selectKeyStep({ key: "Enter" }, ctx({ selection: selected }), null)).toEqual({ type: "press-selected" });
  expect(selectKeyStep({ key: "Enter" }, ctx({ sendReady: true }), null)).toEqual({ type: "send-answers" });
  expect(selectKeyStep({ key: "Enter" }, ctx(), null)).toBeNull();
  expect(selectKeyStep({ key: "Enter" }, ctx({ selection: selected, inField: true }), null)).toBeNull(); // a field's Enter is the field's
  expect(selectKeyStep({ key: "Enter" }, ctx({ selection: selected, neutral: false }), null)).toBeNull(); // a focused button keeps its own Enter
  expect(selectKeyStep({ key: "Enter", isComposing: true }, ctx({ selection: selected }), null)).toBeNull();
  expect(selectKeyStep({ key: "Enter", shiftKey: true }, ctx({ selection: selected }), null)).toBeNull();
  expect(selectKeyStep({ key: "Enter", altKey: true }, ctx({ selection: selected }), null)).toBeNull();
});

test("Ctrl/Cmd+Enter sends the same way, from a field or a focused button too", () => {
  const selected = { kind: "act", act: "approve" } as const;
  for (const mod of [{ ctrlKey: true }, { metaKey: true }]) {
    expect(selectKeyStep({ key: "Enter", ...mod }, ctx({ selection: selected, inField: true, neutral: false }), null)).toEqual({ type: "press-selected" });
    expect(selectKeyStep({ key: "Enter", ...mod }, ctx({ sendReady: true, inField: true }), null)).toEqual({ type: "send-answers" });
    expect(selectKeyStep({ key: "Enter", ...mod }, ctx(), null)).toBeNull();
    expect(selectKeyStep({ key: "Enter", ...mod, shiftKey: true }, ctx({ selection: selected }), null)).toBeNull();
  }
});

test("Esc cancels a selection, and is left alone in a field or when nothing is selected", () => {
  const selected = { kind: "choice", index: 0 } as const;
  expect(selectKeyStep({ key: "Escape" }, ctx({ selection: selected }), null)).toEqual({ type: "cancel" });
  expect(selectKeyStep({ key: "Escape" }, ctx(), null)).toBeNull();
  expect(selectKeyStep({ key: "Escape" }, ctx({ selection: selected, inField: true }), null)).toBeNull();
});

// ---- the window ---------------------------------------------------------------------------------------------------

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind, title, body: `Body of ${title}`, projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - ageMin * 60_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;
const decision = make("s-decision", "needs_decision", "Which provider?", 10, { okOffered: true, payload: { options: [{ id: "h", label: "Harbor ID" }, { id: "c", label: "Cedar Verify" }], rev: 1 } });
const question = make("s-question", "question", "Which cover?", 20, { payload: { questions: [{ id: "c", question: "Which cover?", allowsFreeText: true, options: [{ label: "Direction A" }, { label: "Direction B" }] }] } });
const multi = make("s-multi", "question", "Which platforms?", 30, { payload: { questions: [{ id: "p", question: "Pick.", multiSelect: true, allowsFreeText: true, options: [{ label: "iOS" }, { label: "Android" }, { label: "Web" }] }] } });
const approval = make("s-approval", "approval", "Install build", 40, { payload: { deciding: { kind: "command", title: "Install", facts: [], text: "ppm install", complete: true } } });
const rules = make("s-rules", "rules_change", "Add a rule", 50, { payload: { rulesHash: "h1", rulesComplete: true, changes: [{ op: "add", line: "x" }] } });
const all = [decision, question, multi, approval, rules];

async function open(id: string) {
  const urls: Array<{ url: string; body: Record<string, unknown> }> = [];
  installGlobal("fetch", async (url: string | URL | Request, init?: RequestInit) => {
    urls.push({ url: String(url), body: init?.body ? JSON.parse(String(init.body)) : {} });
    return new Response(JSON.stringify({ ok: true, data: { cards: all, card: { ...all.find(c => c.id === id)!, status: "answered", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } });
  });
  clearKeySelection();
  useOpenCardsStore.setState({ cards: all, error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: id, waitingRequest: Math.random() }} />);
  const win = view.container.querySelector<HTMLElement>("[data-waiting-window]")!;
  const key = async (k: string, init: KeyboardEventInit = {}, target: HTMLElement = win) => {
    const event = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...init });
    await act(async () => { target.dispatchEvent(event); await new Promise(r => setTimeout(r, 15)); });
    return event.defaultPrevented;
  };
  const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
  const selected = () => [...view.container.querySelectorAll("[data-key-selected]")].map(el => el.getAttribute("data-question-option") ?? el.getAttribute("data-waiting-act"));
  const hint = () => $("[data-key-hint]")?.textContent ?? null;
  const toast = () => $("[data-waiting-toast]")?.textContent ?? "";
  const sentTo = (part: string) => urls.filter(u => u.url.includes(part));
  return { view, win, key, $, selected, hint, toast, urls, sentTo };
}

test("a decision's choices: a number selects, nothing is sent, another moves it, Esc drops it, Enter sends at once with nothing to undo", async () => {
  const h = await open("s-decision");
  try {
    expect(await h.key("2")).toBe(true);
    expect(h.selected()).toEqual(["1"]);
    expect(h.$("[data-question-option='1']")!.className).toContain("ring-2");
    expect(h.hint()).toBe(KEY_SELECTION_HINT);
    expect(h.$("[data-waiting-act='send-selected']")!.textContent).toContain("Send “Cedar Verify”");
    expect(h.toast()).toBe("");
    expect(h.view.container.querySelector("[data-waiting-item='s-decision']")).not.toBeNull(); // not sent, not gone
    await h.key("1");
    expect(h.selected()).toEqual(["0"]); // another number moves the selection
    await h.key("Escape");
    expect(h.selected()).toEqual([]); expect(h.hint()).toBeNull(); expect(h.$("[data-waiting-act='send-selected']")).toBeNull();
    expect(h.view.container.querySelector("[data-waiting-item='s-decision']")).not.toBeNull();
    expect(h.sentTo("/choose").length).toBe(0);
    await h.key("2"); await h.key("Enter");
    expect(h.sentTo("/choose").length).toBe(1);
    expect(h.sentTo("/choose")[0]!.body).toMatchObject({ optionId: "c" });
    expect(h.toast()).toContain("Answered");
    expect(h.view.container.textContent).not.toMatch(/Undo|sending in/);
    expect(h.view.container.querySelector("[data-waiting-item='s-decision']")).toBeNull();
    expect(h.hint()).toBeNull();
  } finally { await h.view.unmount() }
});

test("a mouse or touch press on a choice only selects it; the Send button sends it", async () => {
  const h = await open("s-decision");
  try {
    await act(async () => { h.$("[data-question-option='0']")!.click(); });
    expect(h.selected()).toEqual(["0"]); expect(h.hint()).toBe(KEY_SELECTION_HINT);
    expect(h.sentTo("/choose").length).toBe(0); expect(h.toast()).toBe("");
    // pressing another one moves the selection, still nothing sent
    await act(async () => { h.$("[data-question-option='1']")!.click(); });
    expect(h.selected()).toEqual(["1"]); expect(h.sentTo("/choose").length).toBe(0);
    // the Send button has the focus, so Enter from the keyboard is its press too
    expect(document.activeElement).toBe(h.$("[data-waiting-act='send-selected']"));
    await act(async () => { h.$("[data-waiting-act='send-selected']")!.click(); await new Promise(r => setTimeout(r, 15)); });
    expect(h.sentTo("/choose").length).toBe(1);
    expect(h.sentTo("/choose")[0]!.body).toMatchObject({ optionId: "c" });
    expect(h.toast()).toContain("Answered");
    expect(h.view.container.textContent).not.toMatch(/Undo|sending in/);
  } finally { await h.view.unmount() }
});

test("a single-answer question works the same way: a digit or a press selects, Enter or Send sends", async () => {
  const h = await open("s-question");
  try {
    await h.key("2");
    expect(h.selected()).toEqual(["1"]); expect(h.hint()).toBe(KEY_SELECTION_HINT); expect(h.toast()).toBe("");
    expect(h.sentTo("/answer").length).toBe(0);
    await h.key("Enter");
    expect(h.sentTo("/answer")[0]!.body).toMatchObject({ answersById: { c: ["Direction B"] } });
    expect(h.toast()).toContain("Answered");
  } finally { await h.view.unmount() }
  const pressed = await open("s-question");
  try {
    await act(async () => { pressed.$("[data-question-option='0']")!.click(); });
    expect(pressed.selected()).toEqual(["0"]); expect(pressed.sentTo("/answer").length).toBe(0);
    await act(async () => { pressed.$("[data-waiting-act='send-selected']")!.click(); await new Promise(r => setTimeout(r, 15)); });
    expect(pressed.sentTo("/answer")[0]!.body).toMatchObject({ answersById: { c: ["Direction A"] } });
  } finally { await pressed.view.unmount() }
});
test("a multi-select: a digit toggles that option (no hint, nothing sent), Enter and Ctrl+Enter send every ticked one", async () => {
  for (const send of [{ key: "Enter", init: {} }, { key: "Enter", init: { ctrlKey: true } }]) {
    const h = await open("s-multi");
    try {
      await h.key("1"); await h.key("3");
      expect([...h.view.container.querySelectorAll("[data-question-option]")].map(t => t.getAttribute("aria-pressed"))).toEqual(["true", "false", "true"]);
      expect(h.hint()).toBeNull(); expect(h.toast()).toBe("");
      await h.key("3"); await h.key("3"); // toggled off and on again
      await h.key(send.key, send.init);
      expect(h.sentTo("/answer")[0]!.body).toMatchObject({ answersById: { p: ["iOS", "Web"] } });
    } finally { await h.view.unmount() }
  }
});

test("A selects Allow, D moves the selection to Deny, Esc drops it; Enter sends the selected one", async () => {
  const h = await open("s-approval");
  try {
    await h.key("a");
    expect(h.selected()).toEqual(["approve"]); expect(h.sentTo("/answer").length).toBe(0); expect(h.hint()).toBe(KEY_SELECTION_HINT);
    await h.key("d");
    expect(h.selected()).toEqual(["decline"]);
    await h.key("Escape");
    expect(h.selected()).toEqual([]); expect(h.sentTo("/answer").length).toBe(0);
    await h.key("d"); await h.key("Enter");
    expect(h.sentTo("/answer").length).toBe(1);
    expect(h.sentTo("/answer")[0]!.body).toMatchObject({ decision: "deny" });
  } finally { await h.view.unmount(); }
});

test("on a rules change A selects Approve change and Enter decides it; clicking Revert still decides at once", async () => {
  const keyed = await open("s-rules");
  try {
    await keyed.key("a");
    expect(keyed.selected()).toEqual(["approve"]); expect(keyed.sentTo("/rules/decision").length).toBe(0);
    await keyed.key("Enter");
    expect(keyed.sentTo("/rules/decision").length).toBe(1);
    expect(keyed.sentTo("/rules/decision")[0]!.body).toMatchObject({ action: "approve", hash: "h1" });
  } finally { await keyed.view.unmount(); }
  const clicked = await open("s-rules");
  try {
    await act(async () => { clicked.$("[data-waiting-act='decline']")!.click(); await new Promise(r => setTimeout(r, 15)); });
    expect(clicked.sentTo("/rules/decision").length).toBe(1);
    expect(clicked.sentTo("/rules/decision")[0]!.body).toMatchObject({ action: "revert" });
  } finally { await clicked.view.unmount(); }
});

test("keys that do not answer (C, X, O, E, R) still act at once, and drop a selection", async () => {
  const h = await open("s-rules");
  try {
    await h.key("a");
    expect(h.selected()).toEqual(["approve"]);
    await h.key("c"); // ask for changes opens the reply field
    expect(h.selected()).toEqual([]); expect(h.hint()).toBeNull();
    expect(h.view.container.querySelector("[data-card-reply-bar] textarea")).not.toBeNull();
    expect(h.sentTo("/rules/decision").length).toBe(0);
  } finally { await h.view.unmount(); }
});

test("a selection never follows you to another request: moving with j/k, or opening another one, clears it", async () => {
  const h = await open("s-decision");
  try {
    // (the list is oldest first inside "Needs your answer": s-decision is the last row, so k goes up and j comes back)
    await h.key("1");
    expect(h.selected()).toEqual(["0"]);
    await h.key("k");
    expect(h.$("[data-waiting-detail]")!.getAttribute("data-waiting-detail")).toBe("s-question");
    expect(h.selected()).toEqual([]); expect(h.hint()).toBeNull(); expect(getKeySelection()).toBeNull();
    await h.key("j");
    expect(h.$("[data-waiting-detail]")!.getAttribute("data-waiting-detail")).toBe("s-decision");
    expect(h.selected()).toEqual([]); // back on the first request: nothing is selected there
    await h.key("2");
    await act(async () => { h.view.container.querySelector<HTMLElement>("[data-waiting-item='s-approval']")!.click(); });
    expect(h.selected()).toEqual([]); expect(getKeySelection()).toBeNull();
  } finally { await h.view.unmount() }
});

test("in a text field digits and letters type, Enter is the field's, and the field taking the focus drops a selection", async () => {
  const h = await open("s-decision");
  try {
    await h.key("1");
    const field = h.$("[data-decision-reply]") as HTMLTextAreaElement;
    expect(field).not.toBeNull();
    await act(async () => { field.focus(); });
    expect(h.selected()).toEqual([]); // the field took the focus
    for (const k of ["1", "2", "a", "d", "Escape"]) {
      // typing never selects anything (Esc is the field's own: it leaves the field)
      const prevented = await h.key(k, {}, field);
      if (k !== "Escape") expect(prevented).toBe(false);
      expect(h.selected()).toEqual([]);
    }
    // Enter in a field is the field's (an empty one just does nothing): the window sends nothing, selects nothing
    await h.key("Enter", {}, field);
    expect(h.toast()).toBe(""); expect(h.selected()).toEqual([]);
  } finally { await h.view.unmount() }
});

test("with the focus on a button of the detail, plain Enter stays that button's and sends nothing", async () => {
  const h = await open("s-approval");
  try {
    await h.key("a");
    const dismiss = h.$("[data-waiting-act='dismiss']")!;
    expect(await h.key("Enter", {}, dismiss)).toBe(false);
    expect(h.sentTo("/answer").length).toBe(0);
    expect(h.selected()).toEqual(["approve"]); // still selected, still waiting for an Enter on nothing in particular
  } finally { await h.view.unmount(); }
});
