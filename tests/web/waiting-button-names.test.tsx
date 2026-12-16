import { afterAll, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, ageMin: number, extra: Partial<Card> = {}) => ({
  id, kind, title, body: "", projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - ageMin * 60_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;
const approval = make("n-approval", "approval", "Install build", 10, { payload: { deciding: { kind: "command", title: "Install", facts: [], text: "ppm install", complete: true } } });
const rules = make("n-rules", "rules_change", "Add a rule", 20, { payload: { rulesHash: "h1", rulesComplete: true, changes: [{ op: "add", line: "Matrix proposed rule" }], sourceMessage: { sessionId: "s1", messageId: "m1", turnId: "t1" } } });
const report = make("n-report", "done", "Build finished", 40);
const multi = make("n-multi", "question", "Which platforms?", 50, { payload: { questions: [{ id: "p", question: "Pick.", multiSelect: true, allowsFreeText: true, options: [{ label: "iOS" }, { label: "Web" }] }] } });
const all = [approval, rules, report, multi];

/** What a screen reader would call the element: its aria-label, else the text of everything not hidden from it. */
function accessibleName(el: Element): string {
  const label = el.getAttribute("aria-label");
  if (label) return label.trim();
  const text = (node: Node): string => node.nodeType === 3 ? node.textContent ?? "" : node.nodeType === 1 && (node as Element).getAttribute("aria-hidden") !== "true" ? [...node.childNodes].map(text).join("") : "";
  return [...el.childNodes].map(text).join("").replace(/\s+/g, " ").trim();
}

async function namesOf(card: Card) {
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: all } }), { headers: { "Content-Type": "application/json" } }));
  useOpenCardsStore.setState({ cards: all, error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: card.id, waitingRequest: Math.random() }} />);
  const detail = view.container.querySelector<HTMLElement>("[data-waiting-detail]")!;
  const buttons = [...view.container.querySelectorAll("[data-waiting-window] button")].filter(b => detail.contains(b) || b.closest("[data-waiting-bar]"));
  return { view, buttons, names: buttons.map(accessibleName) };
}

test("the rules card's buttons are named exactly as the rules matrix clicks them, with no key cap in the name", async () => {
  const { view, buttons, names } = await namesOf(rules);
  try {
    for (const wanted of ["Approve change", "Ask for changes", "Revert", "View source message"]) expect(names).toContain(wanted);
    expect(names).not.toContain("Approve rule");
    expect(names).not.toContain("Reject change");
    // every button that shows a key cap hides the cap from the name and names its key
    const caps = buttons.filter(b => b.querySelector("kbd"));
    expect(caps.length).toBeGreaterThanOrEqual(3);
    for (const b of caps) {
      expect(b.querySelector("kbd")!.getAttribute("aria-hidden")).toBe("true");
      expect(b.getAttribute("aria-keyshortcuts")).toBeTruthy();
    }
    const shortcut = (label: string) => buttons.find(b => accessibleName(b) === label)!.getAttribute("aria-keyshortcuts");
    expect([shortcut("Approve change"), shortcut("Ask for changes"), shortcut("Revert")]).toEqual(["A", "C", "D"]);
  } finally { await view.unmount(); }
});

test("every inbox button with a key cap keeps its plain label as its name, on every kind of card", async () => {
  const expected: Array<[Card, string[]]> = [
    [approval, ["Allow", "Deny"]],
    [report, ["Mark as read", "Reply"]],
    [multi, ["Send answer"]],
  ];
  for (const [card, labels] of expected) {
    const { view, buttons, names } = await namesOf(card);
    try {
      for (const label of labels) expect(names).toContain(label);
      for (const b of buttons.filter(x => x.querySelector("kbd"))) {
        expect(b.querySelector("kbd")!.getAttribute("aria-hidden")).toBe("true");
        expect(b.getAttribute("aria-keyshortcuts")).toBeTruthy();
        // the name is the label alone: it ends with no key
        expect(accessibleName(b)).toBe(accessibleName(b).replace(/\s+(Ctrl\+↵|⌘\+↵|[A-Z])$/, ""));
      }
      // Open chat and Dismiss: named, and they name their keys
      const bar = view.container.querySelector("[data-waiting-bar]")!;
      expect(bar.querySelector("[data-waiting-act='chat']")!.getAttribute("aria-keyshortcuts")).toBe("O");
      expect(bar.querySelector("[data-waiting-act='dismiss']")!.getAttribute("aria-keyshortcuts")).toBe("X");
    } finally { await view.unmount(); }
  }
  // the multi-select's Send answer names its chord for assistive technology
  const { view } = await namesOf(multi);
  try {
    expect(view.container.querySelector("[data-waiting-act='send-answers']")!.getAttribute("aria-keyshortcuts")).toMatch(/^(Control|Meta)\+Enter$/);
  } finally { await view.unmount(); }
});

test("the hint line under the list keeps its key caps readable (they are the information there)", async () => {
  const { view } = await namesOf(approval);
  try {
    const hint = view.container.querySelector("[data-waiting-hint]")!;
    expect(hint.querySelectorAll("kbd[aria-hidden]").length).toBe(0);
    expect(hint.querySelectorAll("kbd").length).toBeGreaterThan(8);
  } finally { await view.unmount(); }
});

// The gate drives these exact names (tests/e2e/fixtures/rules-matrix-web.mjs, rules-matrix-standing.mjs). If a fixture changes a name, or the window
// stops using one, this fails in `bun test` before it reaches a gate.
const FIXTURES: Array<[string, string[]]> = [
  ["tests/e2e/fixtures/rules-matrix-web.mjs", ["Approve change", "Revert"]],
  ["tests/e2e/fixtures/rules-matrix-standing.mjs", ["Approve change", "Revert", "View source message"]],
];
test("every button name the rules-matrix fixtures click on /waiting is rendered by the window, exactly", async () => {
  const { view, names } = await namesOf(rules);
  try {
    for (const [file, wanted] of FIXTURES) {
      const source = readFileSync(join(import.meta.dir, "..", "..", file), "utf8");
      for (const label of wanted) {
        expect(source).toContain(`'${label}'`); // the fixture still uses this name
        expect(names).toContain(label); // and the window still draws a button called exactly that
      }
    }
  } finally { await view.unmount(); }
});

test("a closed deep link shows that card rather than a different live decision", async () => {
  const closed=make("closed-link", "needs_decision", "Finished linked request", 10, {status:"dismissed",answer:{by:"manager",withdrawn:{reason:"Finished"}} as Card["answer"]});
  installGlobal("fetch",async (url: string | URL | Request) => new Response(JSON.stringify({ok:true,data:String(url).endsWith("/closed-link") ? {card:closed} : {cards:all}}),{headers:{"Content-Type":"application/json"}}));
  useOpenCardsStore.setState({cards:all,error:null,departed:null});
  const view=await mount(<WaitingWindow metadata={{waitingCard:closed.id,waitingRequest:"closed-link-test"}} />);
  try {
    await new Promise(resolve=>setTimeout(resolve,20));
    expect(view.container.querySelector("[data-waiting-detail]")?.getAttribute("data-waiting-detail")).toBe(closed.id);
    expect(view.container.querySelector("[data-finished-card]")).not.toBeNull();
    expect(view.container.querySelector("[data-waiting-detail] fieldset")?.hasAttribute("disabled")).toBe(true);
  } finally {await view.unmount();}
});
