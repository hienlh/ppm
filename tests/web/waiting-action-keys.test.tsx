import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind, title, body: "", projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - ageMin * 60_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;
const approval = make("a-approval", "approval", "Install build", 10, { payload: { deciding: { kind: "command", title: "Install", facts: [], text: "ppm install", complete: true } } });
const rules = make("a-rules", "rules_change", "Add a rule", 20, { payload: { rulesHash: "h1", rulesComplete: true, changes: [{ op: "add", line: "x" }] } });
const decision = make("a-decision", "needs_decision", "Merge?", 30, { okOffered: true, payload: { options: [{ id: "m", label: "Merge" }, { id: "h", label: "Hold" }], rev: 1 } });
const report = make("a-report", "done", "Build finished", 40);

async function open(card: Card) {
  const urls: Array<{ url: string; body: Record<string, unknown> }> = [];
  installGlobal("fetch", async (url: string | URL | Request, init?: RequestInit) => {
    urls.push({ url: String(url), body: init?.body ? JSON.parse(String(init.body)) : {} });
    return new Response(JSON.stringify({ ok: true, data: { cards: [card], card: { ...card, status: "answered", answer: { by: "user", channel: "ppm", at: Date.now() } } } }), { headers: { "Content-Type": "application/json" } });
  });
  useOpenCardsStore.setState({ cards: [card], error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: card.id, waitingRequest: Math.random() }} />);
  const win = view.container.querySelector<HTMLElement>("[data-waiting-window]")!;
  const key = async (k: string, init: KeyboardEventInit = {}, target: HTMLElement = win) => {
    const event = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...init });
    await act(async () => { target.dispatchEvent(event); await new Promise(r => setTimeout(r, 15)); });
  };
  const chip = (act: string) => view.container.querySelector(`[data-waiting-act='${act}'] kbd`)?.textContent;
  return { view, urls, key, chip, win };
}

test("an approval: A allows, D denies, and each button shows its key", async () => {
  for (const [letter, decision] of [["a", "allow"], ["d", "deny"]] as const) {
    const { view, urls, key, chip } = await open(approval);
    try {
      expect(chip("approve")).toBe("A");
      expect(chip("decline")).toBe("D");
      // A or D only selects: the button is drawn selected, the hint appears, nothing is sent
      await key(letter);
      expect(urls.filter(u => u.url.endsWith("/answer")).length).toBe(0);
      expect(view.container.querySelector(`[data-waiting-act='${letter === "a" ? "approve" : "decline"}']`)?.hasAttribute("data-key-selected")).toBe(true);
      expect(view.container.querySelector("[data-key-hint]")?.textContent).toBe("Enter to send · Esc to cancel");
      // Enter sends it
      await key("Enter");
      const sent = urls.filter(u => u.url.endsWith("/answer"));
      expect(sent.length).toBe(1);
      expect(sent[0]!.body).toMatchObject({ decision });
      expect(view.container.querySelector("[data-key-hint]")).toBeNull();
    } finally { await view.unmount(); }
  }
});

test("a rules change: A approves, D rejects, C opens the reply field", async () => {
  const first = await open(rules);
  try {
    expect([first.chip("approve"), first.chip("changes"), first.chip("decline")]).toEqual(["A", "C", "D"]);
    await first.key("c");
    expect(first.view.container.querySelector("[data-card-reply-bar] textarea")).not.toBeNull();
    expect(document.activeElement?.tagName).toBe("TEXTAREA");
  } finally { await first.view.unmount(); }
  for (const [letter, action] of [["a", "approve"], ["d", "revert"]] as const) {
    const { view, urls, key } = await open(rules);
    try {
      await key(letter);
      expect(urls.filter(u => u.url.includes("/rules/decision")).length).toBe(0);
      await key("Enter");
      const sent = urls.filter(u => u.url.includes("/rules/decision"));
      expect(sent.length).toBe(1);
      expect(sent[0]!.body).toMatchObject({ action, hash: "h1" });
    } finally { await view.unmount(); }
  }
});

test("X dismisses where the server allows it and does nothing where it does not; O is Open chat's key", async () => {
  const dismissable = await open(decision);
  try {
    expect(dismissable.view.container.querySelector("[data-waiting-act='dismiss'] kbd")?.textContent).toBe("X");
    expect(dismissable.view.container.querySelector("[data-waiting-act='chat'] kbd")?.textContent).toBe("O");
    await dismissable.key("x");
    expect(dismissable.urls.some(u => u.url.endsWith("/dismiss"))).toBe(true);
  } finally { await dismissable.view.unmount(); }
  const refused = await open(approval);
  try {
    await refused.key("x");
    expect(refused.urls.some(u => u.url.endsWith("/dismiss"))).toBe(false);
  } finally { await refused.view.unmount(); }
});

test("a key for a button the card does not have does nothing, and typing never presses one", async () => {
  const { view, urls, key } = await open(report);
  try {
    await key("a"); await key("d"); await key("c");
    // (only the calls that answer or change a request count: other test files' background fetches can land in the same process)
    const answering = () => urls.filter(u => /\/(answer|dismiss|reply|choose|ok|decision|restore)(\?|$)/.test(u.url));
    expect(answering().length).toBe(0);
    const field = document.createElement("textarea");
    view.container.querySelector("[data-waiting-window]")!.appendChild(field);
    await key("x", {}, field);
    expect(urls.some(u => u.url.endsWith("/dismiss"))).toBe(false);
    field.remove();
    // E and R still belong to a report, with their chips
    expect(view.container.querySelector("[data-waiting-act='read'] kbd")?.textContent).toBe("E");
    expect(view.container.querySelector("[data-waiting-act='reply'] kbd")?.textContent).toBe("R");
  } finally { await view.unmount(); }
});
