import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { DecisionCard } = await import("../../src/web/components/assistant/cards/decision-card");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { sendDecision } = await import("../../src/web/lib/decision-set/decision-set-send");
const model = await import("../../src/web/lib/decision-set/decision-set-model");
const { multiSelectHint, multiSelectLimits } = await import("../../src/shared/assistant-cards");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const OPTIONS = [
  { id: "a", label: "Fix A", description: "Fixes A now" },
  { id: "b", label: "Fix B", description: "Fixes B now" },
  { id: "c", label: "Drop C", description: "Deletes C for good", irreversible: true },
];
const multi = (extra: Record<string, unknown> = {}, id = "m1") => ({
  id, kind: "needs_decision", title: "Which fixes?", body: "", projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - 60_000, updatedAt: NOW, answer: null, okOffered: true,
  payload: { rev: 1, options: OPTIONS, multiple: true, min: 1, max: 3, ...extra },
}) as unknown as Card;

// ---- the model -----------------------------------------------------------------------------------------------------------

test("ticking keeps the card's own order, unticking the last one leaves no pick, and the limits decide what is ready", () => {
  const card = multi({ min: 2, max: 2 });
  let pick = model.toggleOption(card, undefined, "c");
  pick = model.toggleOption(card, pick, "a");
  expect(pick).toEqual({ kind: "choose_many", optionIds: ["a", "c"] });
  expect(model.isTicked(pick, "a")).toBe(true);
  expect(model.isTicked(pick, "b")).toBe(false);
  expect(model.answerIsReady(card, pick)).toBe(true);
  expect(model.answerIsReady(card, { kind: "choose_many", optionIds: ["a"] })).toBe(false); // below min
  expect(model.answerIsReady(card, { kind: "choose_many", optionIds: ["a", "b", "c"] })).toBe(false); // above max
  expect(model.answerIsReady(card, { kind: "choose_many", optionIds: ["a", "zzz"] })).toBe(false); // not offered
  expect(model.answerIsReady(card, { kind: "choose_many", optionIds: ["a", "a"] })).toBe(false); // twice
  expect(model.answerIsReady({ ...card, okOffered: false } as Card, pick!)).toBe(false); // card not shown whole
  expect(model.answerIsReady(card, { kind: "choose", optionId: "a" })).toBe(false); // one option is not a multi-select's answer
  expect(model.toggleOption(card, model.toggleOption(card, undefined, "a"), "a")).toBeUndefined();
  expect(model.toggleOption(card, pick, "nope")).toEqual(pick);
  expect(model.sameAnswer(pick, { kind: "choose_many", optionIds: ["a", "c"] })).toBe(true);
  expect(model.sameAnswer(pick, { kind: "choose_many", optionIds: ["c", "a"] })).toBe(false);
  expect(model.answerLabel(card, pick!)).toBe("Chose “Fix A”, “Drop C”");
  // a card that is not multi-select is unchanged
  const single = multi({ multiple: undefined, min: undefined, max: undefined });
  expect(model.isMultiSelect(single)).toBe(false);
  expect(model.answerIsReady(single, { kind: "choose", optionId: "a" })).toBe(true);
  expect(model.cardVersion(card)).not.toBe(model.cardVersion(multi({ min: 1, max: 2 })));
});

test("what a multi-select card asks, in words", () => {
  const hint = (extra: Record<string, unknown>) => multiSelectHint(multiSelectLimits(multi(extra).payload)!, 3);
  expect(hint({})).toBe("Choose one or more");
  expect(hint({ min: 2, max: 2 })).toBe("Choose exactly 2");
  expect(hint({ max: 2 })).toBe("Choose up to 2");
  expect(hint({ min: 2, max: 3 })).toBe("Choose 2 to 3");
  expect(multiSelectLimits(multi({ multiple: false }).payload)).toBeNull();
  expect(multiSelectLimits({ multiple: true, options: [{ id: "a", label: "A" }] })).toBeNull();
});

test("a ticked set is sent by id with the card's version, and a count the server refuses is told in its words", async () => {
  const calls: Array<{ id: string; ids: readonly string[]; rev?: number; confirmed?: boolean }> = [];
  const api = {
    ok: async () => { throw new Error("x"); }, choose: async () => { throw new Error("x"); }, reply: async () => { throw new Error("x"); },
    chooseMany: async (id: string, ids: readonly string[], rev?: number, confirmed?: boolean) => { calls.push({ id, ids, rev, confirmed }); return { card: multi() }; },
    refusal: (e: unknown) => ({ error: (e as Error).message, question: (e as { question?: string }).question }),
  } as never;
  const sent = await sendDecision(multi(), { kind: "choose_many", optionIds: ["a", "b"] }, api, { confirmAge: false });
  expect(sent.status).toBe("sent");
  expect(calls).toEqual([{ id: "m1", ids: ["a", "b"], rev: 1, confirmed: false }]);
  const refused = await sendDecision(multi(), { kind: "choose_many", optionIds: ["a"] }, {
    ...(api as object), chooseMany: async () => { throw Object.assign(new Error("choice_count"), { question: "Choose at least 2." }); },
  } as never);
  expect(refused).toMatchObject({ status: "failed", message: "Choose at least 2." });
});

// ---- the screens -----------------------------------------------------------------------------------------------------------

interface Seen { url: string; body: Record<string, unknown> }
function stubFetch(handler: (seen: Seen) => { status: number; json: unknown }) {
  const seen: Seen[] = [];
  installGlobal("fetch", async (url: string | URL | Request, init?: RequestInit) => {
    const item = { url: String(url), body: init?.body && typeof init.body === "string" ? JSON.parse(init.body) : {} };
    seen.push(item);
    const out = handler(item);
    return new Response(JSON.stringify(out.json), { status: out.status, headers: { "Content-Type": "application/json" } });
  });
  return seen;
}
const answered = (card: Card, ids: string[]) => ({
  ...card, status: "answered",
  answer: { by: "user", channel: "ppm", at: NOW, choice: { id: ids.join(","), label: ids.join(", ") }, choices: ids.map(id => ({ id, label: id })) },
}) as Card;
const tick = (el: HTMLElement) => act(async () => { el.click(); });

test("the inbox: tiles tick and send nothing, Send (N) counts them and sends the set at once", async () => {
  const card = multi();
  const seen = stubFetch(() => ({ status: 200, json: { ok: true, data: { card: answered(card, ["a", "b"]), to: "manager" } } }));
  useOpenCardsStore.setState({ cards: [card], error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "m1", waitingRequest: Math.random() }} />);
  try {
    const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
    const tiles = () => [...view.container.querySelectorAll<HTMLElement>("[data-question-option]")];
    const send = () => $("[data-waiting-act='send-answers']") as HTMLButtonElement;
    expect(tiles().length).toBe(3);
    expect($("[data-multi-hint]")?.textContent).toBe("Choose one or more");
    expect(send().textContent).toContain("Send (0)");
    expect(send().disabled).toBe(true);
    await tick(tiles()[0]!);
    await tick(tiles()[1]!);
    expect(tiles().map(t => t.getAttribute("aria-pressed"))).toEqual(["true", "true", "false"]);
    expect(send().textContent).toContain("Send (2)");
    expect(send().disabled).toBe(false);
    expect(seen.filter(s => s.url.includes("/choose")).length).toBe(0); // ticking decides nothing
    await tick(tiles()[1]!); // takes one back
    expect(send().textContent).toContain("Send (1)");
    await tick(tiles()[1]!);
    await act(async () => { send().click(); await new Promise(r => setTimeout(r, 30)); });
    const presses = seen.filter(s => s.url.includes("/choose"));
    expect(presses.length).toBe(1);
    expect(presses[0]!.body).toMatchObject({ optionIds: ["a", "b"], rev: 1 });
    expect(presses[0]!.body.optionId).toBeUndefined();
    expect(presses[0]!.body.confirmed).toBeUndefined();
  } finally { await view.unmount(); }
});

test("the inbox: a set holding a choice that cannot be undone asks once, and Yes sends it confirmed", async () => {
  const card = multi({}, "m2");
  const seen = stubFetch(({ body }) => body.confirmed === true
    ? { status: 200, json: { ok: true, data: { card: answered(card, ["a", "c"]), to: "manager" } } }
    : { status: 409, json: { ok: false, error: "confirm_irreversible", data: { question: "This cannot be undone. “Drop C”: Deletes C for good", card } } });
  useOpenCardsStore.setState({ cards: [card], error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "m2", waitingRequest: Math.random() }} />);
  try {
    const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
    const tiles = () => [...view.container.querySelectorAll<HTMLElement>("[data-question-option]")];
    await tick(tiles()[0]!);
    await tick(tiles()[2]!);
    await act(async () => { ($("[data-waiting-act='send-answers']") as HTMLElement).click(); await new Promise(r => setTimeout(r, 30)); });
    const asked = $("[data-decision-confirm]");
    expect(asked?.textContent).toContain("This cannot be undone.");
    const yes = [...(asked?.querySelectorAll("button") ?? [])].find(b => b.textContent?.startsWith("Yes, do it"));
    expect(yes).toBeDefined();
    await act(async () => { yes!.click(); await new Promise(r => setTimeout(r, 30)); });
    const presses = seen.filter(s => s.url.includes("/choose"));
    expect(presses.map(p => p.body.confirmed)).toEqual([undefined, true]);
    expect(presses[1]!.body.optionIds).toEqual(["a", "c"]);
  } finally { await view.unmount(); }
});

test("a card in the chat: tiles tick, Send (N) sends the set, and a risky set asks under the card first", async () => {
  const card = multi({}, "m3");
  const seen = stubFetch(() => ({ status: 200, json: { ok: true, data: { card: answered(card, ["b", "c"]), to: "manager" } } }));
  const view = await mount(<DecisionCard card={card} />);
  try {
    const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
    const choice = (id: string) => $(`[data-card-choice='${id}']`)!;
    const send = () => $("[data-multi-send]") as HTMLButtonElement;
    expect(send().disabled).toBe(true);
    await tick(choice("b"));
    expect(send().textContent).toContain("Send (1)");
    await act(async () => { send().click(); await new Promise(r => setTimeout(r, 30)); });
    expect(seen.filter(s => s.url.includes("/choose")).map(s => s.body.optionIds)).toEqual([["b"]]);
    // a set with the irreversible one: Send only asks
    await tick(choice("c"));
    await act(async () => { send().click(); });
    expect($("[data-card-confirm]")?.textContent).toContain("Drop C");
    expect(seen.filter(s => s.url.includes("/choose")).length).toBe(1);
    const yes = [...($("[data-card-confirm]")?.querySelectorAll("button") ?? [])].find(b => b.textContent?.startsWith("Yes, do it"))!;
    await act(async () => { yes.click(); await new Promise(r => setTimeout(r, 30)); });
    const presses = seen.filter(s => s.url.includes("/choose"));
    expect(presses.length).toBe(2);
    expect(presses[1]!.body).toMatchObject({ optionIds: ["b", "c"], confirmed: true });
  } finally { await view.unmount(); }
});

test("a multi-select card that was answered lists every option that was sent, marked", async () => {
  const done = answered(multi({}, "m4"), ["a", "c"]);
  const view = await mount(<DecisionCard card={done} />);
  try {
    const marked = [...view.container.querySelectorAll<HTMLElement>("[data-card-choice][data-ticked]")].map(b => b.getAttribute("data-card-choice"));
    expect(marked).toEqual(["a", "c"]);
    expect(view.container.querySelector("[data-multi-send]")).toBeNull();
  } finally { await view.unmount(); }
});
