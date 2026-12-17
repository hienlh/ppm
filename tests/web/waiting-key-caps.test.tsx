import { afterAll, expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const model = await import("../../src/web/components/assistant/waiting/waiting-inbox-model");
const { selectKeyStep } = await import("../../src/web/components/assistant/waiting/waiting-key-selection");
const { WaitingDetailBar } = await import("../../src/web/components/assistant/waiting/waiting-detail-bar");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { WAITING_HINTS } = await import("../../src/web/components/assistant/waiting/waiting-list-pane");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

// Every key cap in "Waiting on you" is written from the constant the key handler (`waitingShortcut`) listens for, so a label and
// its key cannot name different keys. These tests read the caps as rendered and press the key each one names.

const ctx = { hasCurrent: true, isReport: true, choices: 3 };
const press = (key: string) => model.waitingShortcut({ key, inField: false }, ctx);
const NOW = Date.now();
const card = (id: string, kind: Card["kind"], extra: Partial<Card> = {}) => ({
  id, kind, title: `Card ${id}`, body: "", projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - 60_000, updatedAt: NOW, answer: null, okOffered: true, payload: {}, ...extra,
}) as unknown as Card;

test("every act key presses the act its cap names, and the cap is that key in capitals", () => {
  for (const [key, act] of Object.entries(model.ACT_KEYS)) {
    expect(press(key)).toEqual({ type: "act", act });
    expect(model.actKey(act)).toBe(key);
    expect(model.actCap(act)).toBe(key.toUpperCase());
  }
  expect(press(model.READ_KEY)).toEqual({ type: "read" });
  expect(press(model.REPLY_KEY)).toEqual({ type: "reply" });
  expect(model.keyCap(model.REPLY_KEY)).toBe("R");
  expect(model.keyCap(model.READ_KEY)).toBe("E");
  expect(model.keyCap("Enter")).toBe("Enter");
});

test("the foot of the list: each letter hint presses the action its label says; digits choose", () => {
  const byLabel: Record<string, (a: ReturnType<typeof press>) => boolean> = {
    approve: (a) => a?.type === "act" && a.act === "approve",
    deny: (a) => a?.type === "act" && a.act === "decline",
    changes: (a) => a?.type === "act" && a.act === "changes",
    dismiss: (a) => a?.type === "act" && a.act === "dismiss",
    chat: (a) => a?.type === "act" && a.act === "chat",
    read: (a) => a?.type === "read",
    reply: (a) => a?.type === "reply",
  };
  const seen = new Set<string>();
  for (const [keys, label] of WAITING_HINTS) {
    if (byLabel[label]) {
      expect(keys.length).toBe(1);
      expect(byLabel[label]!(press(keys[0]!.toLowerCase()))).toBe(true);
      seen.add(label);
    }
  }
  expect([...seen].sort()).toEqual(Object.keys(byLabel).sort());
  const digits = WAITING_HINTS.find(([, label]) => label === "choose")![0];
  expect(digits).toEqual(["1", "9"]);
  expect(press("1")).toEqual({ type: "choose", index: 0 });
  expect(press("3")).toEqual({ type: "choose", index: 2 });
  expect(press("4")).toBeNull(); // only as many digits as there are answers
  // Enter and Esc as the hints write them are what the key-selection handler does
  expect(WAITING_HINTS.find(([, l]) => l === "send it")![0]).toEqual(["↵"]);
  expect(WAITING_HINTS.find(([, l]) => l === "cancel")![0]).toEqual(["Esc"]);
  const step = (key: string, selection: unknown) => selectKeyStep({ key }, { inField: false, neutral: true, selection: selection as never, sendReady: false, choiceSends: () => true, actReady: () => true }, null);
  expect(step("Enter", { kind: "choice", index: 0 })).toEqual({ type: "press-selected" });
  expect(step("Escape", { kind: "choice", index: 0 })).toEqual({ type: "cancel" });
});

test("the Open chat and Dismiss caps and their aria-keyshortcuts are the keys that press them", async () => {
  const view = await mount(<WaitingDetailBar position={1} total={2} onPrev={() => {}} onNext={() => {}} onBack={() => {}} onOpenChat={() => {}} openChatDisabled={false} onDismiss={() => {}} dismissable busy={false} />);
  try {
    for (const act of ["chat", "dismiss"] as const) {
      const button = view.container.querySelector<HTMLElement>(`[data-waiting-act='${act}']`)!;
      const cap = button.querySelector("kbd")!.textContent!;
      expect(cap).toBe(model.actCap(act));
      expect(button.getAttribute("aria-keyshortcuts")).toBe(cap);
      expect(press(cap.toLowerCase())).toEqual({ type: "act", act });
    }
  } finally { await view.unmount(); }
});

test("the field of a decision and the buttons of a report show the key that really goes to them", async () => {
  const decision = card("d1", "needs_decision", { payload: { options: [{ id: "a", label: "Yes" }, { id: "b", label: "No" }], rev: 1 } as never });
  useOpenCardsStore.setState({ cards: [decision], error: null, departed: null });
  let view = await mount(<WaitingWindow metadata={{ waitingCard: "d1", waitingRequest: Math.random() }} />);
  try {
    const badge = view.container.querySelector("[data-question-other] > span")!.textContent!.trim();
    expect(badge).toBe("R");
    expect(press(badge.toLowerCase())).toEqual({ type: "reply" });
    // and the tiles' numbers are the digits that choose them
    const tiles = [...view.container.querySelectorAll("[data-question-option]")];
    expect(tiles.length).toBe(2);
    tiles.forEach((tile, i) => {
      const n = tile.querySelector("span[aria-hidden]")!.textContent!.trim();
      expect(n).toBe(String(i + 1));
      expect(press(n)).toEqual({ type: "choose", index: i });
    });
  } finally { await view.unmount(); }
  const report = card("r1", "done");
  useOpenCardsStore.setState({ cards: [report], error: null, departed: null });
  view = await mount(<WaitingWindow metadata={{ waitingCard: "r1", waitingRequest: Math.random() }} />);
  try {
    for (const [act, key] of [["read", model.READ_KEY], ["reply", model.REPLY_KEY]] as const) {
      const button = view.container.querySelector<HTMLElement>(`[data-waiting-act='${act}']`)!;
      expect(button.getAttribute("aria-keyshortcuts")).toBe(key.toUpperCase());
      expect(button.querySelector("kbd")?.textContent).toBe(key.toUpperCase());
    }
  } finally { await view.unmount(); }
});

test("no key cap in the assistant's cards is a typed-in letter: each comes from the inbox's key constants", () => {
  const root = join(import.meta.dir, "../../src/web/components/assistant");
  const files: string[] = [];
  const walk = (dir: string) => { for (const name of readdirSync(dir)) { const p = join(dir, name); if (statSync(p).isDirectory()) walk(p); else if (/\.tsx$/.test(name)) files.push(p); } };
  walk(root);
  const offenders = files.filter((f) => /keyHint="|aria-keyshortcuts="[A-Z]"|<Kbd[^>]*>[A-Z]<\/Kbd>/.test(readFileSync(f, "utf8")));
  expect(offenders).toEqual([]);
});
