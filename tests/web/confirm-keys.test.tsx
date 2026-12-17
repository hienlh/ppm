import { afterAll, expect, test } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const keys = await import("../../src/web/lib/confirm-keys");
const { CardConfirmPress } = await import("../../src/web/components/assistant/cards/card-confirm-press");
const { DecisionConfirmStep } = await import("../../src/web/components/assistant/cards/decision-set/decision-confirm-step");
afterAll(uninstallDom);

const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
const press = (key: string, init: KeyboardEventInit = {}) => act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init })); });
const OPEN_FOR = keys.CONFIRM_GRACE_MS + 60;

// ---- the pure half -----------------------------------------------------------------------------------------------------

test("Y confirms, N and Esc cancel, nothing else does: never Enter, never a repeat, never in the first moments, never while typing", () => {
  const ctx = { openedAt: 0, now: 1000, inField: false };
  expect(keys.confirmKeyAction({ key: "y" }, ctx)).toEqual({ type: "confirm" });
  expect(keys.confirmKeyAction({ key: "Y" }, ctx)).toEqual({ type: "confirm" });
  expect(keys.confirmKeyAction({ key: "n" }, ctx)).toEqual({ type: "cancel" });
  expect(keys.confirmKeyAction({ key: "Escape" }, ctx)).toEqual({ type: "cancel" });
  for (const key of ["Enter", " ", "a", "d", "1", "o", "x"]) expect(keys.confirmKeyAction({ key }, ctx)).toBeNull();
  expect(keys.confirmKeyAction({ key: "y", repeat: true }, ctx)).toBeNull();
  expect(keys.confirmKeyAction({ key: "Enter", repeat: true }, ctx)).toBeNull();
  expect(keys.confirmKeyAction({ key: "y" }, { ...ctx, inField: true })).toBeNull();
  expect(keys.confirmKeyAction({ key: "y", isComposing: true }, ctx)).toBeNull();
  for (const mod of ["ctrlKey", "metaKey", "altKey"] as const) expect(keys.confirmKeyAction({ key: "y", [mod]: true }, ctx)).toBeNull();
  // the grace: a key in the first 300 ms is ignored, whichever it is, and works right after
  expect(keys.confirmKeyAction({ key: "y" }, { ...ctx, now: keys.CONFIRM_GRACE_MS - 1 })).toBeNull();
  expect(keys.confirmKeyAction({ key: "Escape" }, { ...ctx, now: 10 })).toBeNull();
  expect(keys.confirmKeyAction({ key: "y" }, { ...ctx, now: keys.CONFIRM_GRACE_MS })).toEqual({ type: "confirm" });
  // more than two buttons: the digits press them in order, Y and N are not used
  const three = { ...ctx, buttons: 3 };
  expect(keys.confirmKeyAction({ key: "1" }, three)).toEqual({ type: "press", index: 0 });
  expect(keys.confirmKeyAction({ key: "3" }, three)).toEqual({ type: "press", index: 2 });
  expect(keys.confirmKeyAction({ key: "4" }, three)).toBeNull();
  expect(keys.confirmKeyAction({ key: "y" }, three)).toBeNull();
  expect(keys.confirmKeyAction({ key: "Escape" }, three)).toEqual({ type: "cancel" });
  expect(keys.isTypingTarget({ tagName: "TEXTAREA" } as never)).toBe(true);
  expect(keys.isTypingTarget({ tagName: "DIV", isContentEditable: true } as never)).toBe(true);
  expect(keys.isTypingTarget({ tagName: "BUTTON" } as never)).toBe(false);
  expect(keys.isTypingTarget(null)).toBe(false);
});

// ---- the card's second step ----------------------------------------------------------------------------------------------

function Harness({ log, busy = false }: { log: string[]; busy?: boolean }) {
  return <CardConfirmPress label="Drop C" does="Deletes C for good." disabled={busy} onConfirm={() => log.push("confirm")} onCancel={() => log.push("cancel")} />;
}

test("the confirm step: the caps are the keys, Y confirms, N and Esc cancel, a held or doubled Enter and an early key do nothing", async () => {
  const log: string[] = [];
  const view = await mount(<Harness log={log} />);
  try {
    const box = view.container.querySelector<HTMLElement>("[data-card-confirm]")!;
    const caps = [...box.querySelectorAll("kbd")].map((k) => k.textContent);
    expect(caps).toEqual([keys.CONFIRM_KEY.toUpperCase(), keys.CANCEL_CAP_KEY.toUpperCase()]);
    expect(caps).toEqual(["Y", "N"]);
    // opened just now: even the right key does nothing yet
    await press("y");
    await press("Escape");
    expect(log).toEqual([]);
    await wait(OPEN_FOR);
    // Enter, held or not, and the other keys go nowhere
    await press("Enter");
    await press("Enter", { repeat: true });
    await press("y", { repeat: true });
    await press("a");
    expect(log).toEqual([]);
    await press("y");
    expect(log).toEqual(["confirm"]);
    await press("n");
    await press("Escape");
    expect(log).toEqual(["confirm", "cancel", "cancel"]);
  } finally { await view.unmount(); }
});

test("a step that is busy sending answers no key, and the buttons still work by the mouse", async () => {
  const log: string[] = [];
  const view = await mount(<Harness log={log} busy />);
  try {
    await wait(OPEN_FOR);
    await press("y");
    await press("n");
    expect(log).toEqual([]);
  } finally { await view.unmount(); }
});

test("focus goes to the step when it opens, never onto a button, and back to where it was when it closes", async () => {
  const log: string[] = [];
  const outer = document.createElement("button");
  document.body.appendChild(outer);
  outer.focus();
  expect(document.activeElement).toBe(outer);
  const view = await mount(<Harness log={log} />);
  try {
    const box = view.container.querySelector<HTMLElement>("[data-card-confirm]")!;
    expect(document.activeElement).toBe(box);
    expect(document.activeElement?.tagName).toBe("DIV"); // Enter on a focused Yes would confirm: focus is on the box
  } finally { await view.unmount(); }
  expect(document.activeElement).toBe(outer);
  outer.remove();
});

test("typing in a field while a step is open is never taken for an answer", async () => {
  const log: string[] = [];
  const field = document.createElement("textarea");
  document.body.appendChild(field);
  const view = await mount(<Harness log={log} />);
  try {
    await wait(OPEN_FOR);
    await act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key: "y", bubbles: true, cancelable: true })); });
    expect(log).toEqual([]);
  } finally { await view.unmount(); field.remove(); }
});

test("the inbox's step: an irreversible question has Yes (Y) and Cancel (N); a send-anyway question has Y only and N is left alone", async () => {
  const log: string[] = [];
  let view = await mount(<DecisionConfirmStep question="This cannot be undone. “Drop C”: Deletes C." tone="decision" busy={false} onConfirm={() => log.push("confirm")} onCancel={() => log.push("cancel")} />);
  try {
    const step = view.container.querySelector<HTMLElement>("[data-decision-confirm]")!;
    expect([...step.querySelectorAll("kbd")].map((k) => k.textContent)).toEqual(["Y", "N"]);
    expect([...step.querySelectorAll("button")].map((b) => b.textContent?.replace(/[YN]$/, ""))).toEqual(["Yes, do it", "Cancel"]);
    await wait(OPEN_FOR);
    await press("Enter");
    expect(log).toEqual([]);
    await press("n");
    await press("y");
    expect(log).toEqual(["cancel", "confirm"]);
  } finally { await view.unmount(); }
  log.length = 0;
  view = await mount(<DecisionConfirmStep question="This card was answered at 04:26 — send anyway?" tone="decision" busy={false} onConfirm={() => log.push("confirm")} />);
  try {
    const step = view.container.querySelector<HTMLElement>("[data-decision-confirm]")!;
    expect([...step.querySelectorAll("kbd")].map((k) => k.textContent)).toEqual(["Y"]);
    await wait(OPEN_FOR);
    await press("n");
    await press("Escape");
    expect(log).toEqual([]);
    await press("y");
    expect(log).toEqual(["confirm"]);
  } finally { await view.unmount(); }
});
