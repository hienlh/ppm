import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { flushHeldAnswers } = await import("../../src/web/components/assistant/waiting/waiting-held-answers");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind, title, body: `Body of ${title}`, projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - ageMin * 60_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;
const decision = make("k-decision", "needs_decision", "Merge?", 10, { okOffered: true, payload: { options: [{ id: "m", label: "Merge" }, { id: "h", label: "Hold" }], rev: 1 } });
const question = make("k-question", "question", "Which cover?", 20, { payload: { questions: [{ id: "c", question: "Which cover?", allowsFreeText: true, options: [{ label: "A" }, { label: "B" }] }] } });
const report = make("k-report", "done", "Build finished", 30);
const rules = make("k-rules", "rules_change", "Add a rule", 40, { payload: { rulesHash: "h", rulesComplete: true, changes: [{ op: "add", line: "x" }] } });
const cards = [decision, question, report, rules];

/** Every reply field of the inbox: Enter sends, Shift+Enter is a new line, an IME never sends, an empty field does nothing, Esc leaves and keeps the draft. */
const FIELDS: Array<{ name: string; card: Card; open: (c: HTMLElement) => Promise<void>; field: string; sent: (urls: string[], held: () => string) => boolean }> = [
  { name: "decision", card: decision, open: async () => {}, field: "[data-decision-reply]", sent: (_u, held) => held().includes("Reply sent") },
  { name: "question", card: question, open: async () => {}, field: "[data-decision-reply]", sent: (_u, held) => held().includes("Answered “my words”") },
  { name: "report reply", card: report, open: async c => { await act(async () => { c.querySelector<HTMLElement>("[data-waiting-act='reply']")!.click(); }); }, field: "[data-decision-reply]", sent: urls => urls.some(u => u.includes("/reply")) },
  { name: "rules ask for changes", card: rules, open: async c => { await act(async () => { [...c.querySelectorAll("button")].find(b => b.textContent === "Ask for changes")!.click(); }); }, field: "[data-card-reply-bar] textarea", sent: urls => urls.some(u => u.includes("/reply")) },
];

for (const kind of FIELDS) {
  test(`${kind.name}: Enter sends, Shift+Enter is a new line, IME and empty never send, Esc keeps the draft and returns the keys`, async () => {
    const urls: string[] = [];
    installGlobal("fetch", async (url: string | URL | Request) => {
      urls.push(String(url));
      return new Response(JSON.stringify({ ok: true, data: { cards, card: { ...kind.card, status: "answered", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } });
    });
    useOpenCardsStore.setState({ cards, error: null, departed: null });
    const view = await mount(<WaitingWindow metadata={{ waitingCard: kind.card.id, waitingRequest: Math.random() }} />);
    const win = view.container.querySelector<HTMLElement>("[data-waiting-window]")!;
    const toast = () => view.container.querySelector("[data-waiting-toast]")?.textContent ?? "";
    const wait = () => act(async () => { await new Promise(r => setTimeout(r, 20)); });
    try {
      await kind.open(view.container);
      const field = view.container.querySelector<HTMLTextAreaElement>(`[data-waiting-detail] ${kind.field}`)!;
      expect(field).not.toBeNull();
      // a key hint sits with the field (shown on a desktop while it has the focus)
      expect(view.container.querySelector("[data-waiting-detail] [data-waiting-field-hint]")?.textContent).toBe("Enter send · Shift+Enter new line · Esc back");
      const press = async (init: KeyboardEventInit) => {
        const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
        await act(async () => { field.dispatchEvent(event); });
        return event.defaultPrevented;
      };
      const type = async (text: string) => act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!.call(field, text);
        field.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await act(async () => { field.focus(); });
      const before = urls.length;

      // empty: Enter does nothing (and does not add a line)
      expect(await press({ key: "Enter" })).toBe(true);
      expect(urls.length).toBe(before);
      expect(toast()).toBe("");

      await type(kind.name === "question" ? "my words" : "some words");
      // Shift+Enter is the field's own new line: not prevented, nothing sent
      expect(await press({ key: "Enter", shiftKey: true })).toBe(false);
      // an input method composing: Enter belongs to it
      expect(await press({ key: "Enter", isComposing: true })).toBe(false);
      expect(urls.length).toBe(before);
      expect(toast()).toBe("");

      // Esc leaves the field, keeps the words, and the window has the focus again
      await press({ key: "Escape" });
      expect(document.activeElement).toBe(win);
      expect(field.value).toBe(kind.name === "question" ? "my words" : "some words");
      expect(view.container.contains(field)).toBe(true);

      // back in, Enter sends
      await act(async () => { field.focus(); });
      expect(await press({ key: "Enter" })).toBe(true);
      await wait();
      expect(kind.sent(urls.slice(before), toast)).toBe(true);
    } finally { await view.unmount(); flushHeldAnswers(); }
  });
}

test("after Esc the list keys work again (R returns to the field, j moves on)", async () => {
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards, error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: decision.id, waitingRequest: 99 }} />);
  const win = view.container.querySelector<HTMLElement>("[data-waiting-window]")!;
  const detail = () => view.container.querySelector("[data-waiting-detail]")?.getAttribute("data-waiting-detail");
  try {
    const field = view.container.querySelector<HTMLTextAreaElement>("[data-decision-reply]")!;
    await act(async () => { field.focus(); });
    await act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })); });
    expect(document.activeElement).toBe(win);
    await act(async () => { win.dispatchEvent(new KeyboardEvent("keydown", { key: "r", bubbles: true })); });
    expect(document.activeElement).toBe(view.container.querySelector("[data-decision-reply]"));
    await act(async () => { (document.activeElement as HTMLElement).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })); });
    const before = detail();
    await act(async () => { win.dispatchEvent(new KeyboardEvent("keydown", { key: "j", bubbles: true })); });
    expect(detail()).not.toBe(before);
  } finally { await view.unmount(); }
});
