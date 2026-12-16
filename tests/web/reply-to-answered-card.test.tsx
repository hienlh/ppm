import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { ReportActions } = await import("../../src/web/components/assistant/cards/report-actions");
const { WaitingWindow } = await import("../../src/web/components/assistant/waiting/waiting-window");
const { useOpenCardsStore } = await import("../../src/web/stores/assistant-open-cards-store");
const { flushHeldAnswers } = await import("../../src/web/components/assistant/waiting/waiting-held-answers");
const { sendDecision, sendAllDecisions } = await import("../../src/web/lib/decision-set/decision-set-send");
const { cardReplyTarget } = await import("../../src/web/stores/assistant-card-reply-store");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

const NOW = Date.now();
const make = (id: string, kind: Card["kind"], title: string, extra: Partial<Card> = {}) => ({
  id, kind, title, body: "", projectName: "alpha", projectKey: null, sessionId: "manager", status: "open",
  createdAt: NOW - 3_600_000, updatedAt: NOW, answer: null, payload: {}, ...extra,
}) as unknown as Card;
const answeredAt = { by: "user", channel: "ppm", at: NOW - 600_000 };
const QUESTION = "This card was answered at 04:26 — send anyway?";

// ---- the send logic, with a fake server ------------------------------------------------------------------------------

type Call = { text: string; confirmAge: boolean; force?: boolean };
/** A server that refuses a reply to a card that no longer waits unless `force` is set (as the Rust one does), and says so like it. */
function server(card: Card) {
  const calls: Call[] = [];
  const closed = { ...card, status: "answered", answer: answeredAt } as Card;
  const api = {
    ok: async () => { throw new Error("not used"); },
    choose: async () => { throw new Error("not used"); },
    reply: async (_id: string, text: string, confirmAge: boolean, _images: readonly unknown[], _voice?: unknown, force?: boolean) => {
      calls.push({ text, confirmAge, force });
      if (force) return { card: closed };
      if (confirmAge) throw Object.assign(new Error("already_answered"), { card: closed });
      throw Object.assign(new Error("confirm"), { question: QUESTION, card: closed });
    },
    refusal: (e: unknown) => e as { error: string; question?: string; card?: Card },
  };
  // `refusal` reads what the fake threw
  api.refusal = (e: unknown) => ({ error: (e as Error).message, question: (e as { question?: string }).question, card: (e as { card?: Card }).card });
  return { api: api as never, calls };
}
const reply = (text: string) => ({ kind: "reply", text, images: [] }) as never;

test("words to a card that no longer waits ask first and, once confirmed, are forced through; a button's answer never is", async () => {
  const s = server(make("c1", "needs_decision", "Merge?"));
  const asked = await sendDecision(make("c1", "needs_decision", "Merge?"), reply("one more thing"), s.api);
  expect(asked).toMatchObject({ status: "confirm", force: true, question: QUESTION });
  const sent = await sendDecision(make("c1", "needs_decision", "Merge?"), reply("one more thing"), s.api, { force: true });
  expect(sent.status).toBe("sent");
  expect(s.calls.map(c => c.force)).toEqual([false, true]); // asked without force, sent with it
  // "Send all" never forces anything on the user's behalf: the card is named as answered elsewhere, as before
  const s2 = server(make("c2", "needs_decision", "Merge?"));
  const all = await sendAllDecisions([{ card: make("c2", "needs_decision", "Merge?"), answer: reply("later") }], s2.api, () => {});
  expect(all.get("c2")!.status).toBe("elsewhere");
  expect(s2.calls.some(c => c.force)).toBe(false);
  // an OK or a choice is not words: it is never forced
  let forced: unknown = "unset";
  const buttons = { ok: async (_i: string, _s: unknown, _r?: number, confirmed?: boolean) => { forced = confirmed; throw Object.assign(new Error("already_answered"), { card: null }); }, choose: async () => { throw new Error("x"); }, reply: async () => { throw new Error("x"); }, refusal: (e: unknown) => ({ error: (e as Error).message }) } as never;
  const out = await sendDecision(make("c3", "needs_decision", "OK?"), { kind: "ok", draftSha256: null } as never, buttons, { force: true });
  expect(out.status).toBe("elsewhere");
  expect(forced).toBe(false);
});

// ---- the report card's reply box ----------------------------------------------------------------------------------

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
const typeInto = async (field: HTMLTextAreaElement, text: string) => act(async () => {
  Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!.call(field, text);
  field.dispatchEvent(new Event("input", { bubbles: true }));
});

async function openReply(card: Card, handler: Parameters<typeof stubFetch>[0]) {
  const seen = stubFetch(handler);
  const onCards: Card[] = [];
  const view = await mount(<ReportActions card={card} onCard={c => onCards.push(c)} />);
  const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
  await act(async () => { $("[data-waiting-act='reply']")!.click(); });
  const field = $("[data-decision-reply]") as HTMLTextAreaElement;
  const replies = () => seen.filter(s => s.url.includes("/reply"));
  return { view, $, field, seen, replies, onCards };
}
const closedCard = (c: Card) => ({ ...c, status: "answered", answer: answeredAt }) as Card;

test("a reply to a report that was already answered goes at once: no question, the server told to send it whatever the card's state", async () => {
  const report = closedCard(make("r1", "done", "Dashboard bots-company đã xong"));
  const h = await openReply(report, () => ({ status: 200, json: { ok: true, data: { card: report, forwarded: "manager" } } }));
  try {
    await typeInto(h.field, "a mở ra thấy offline ko có dữ liệu");
    await act(async () => { h.$("[data-waiting-act='send']")!.click(); await new Promise(r => setTimeout(r, 20)); });
    expect(h.replies().length).toBe(1);
    expect(h.replies()[0]!.body).toMatchObject({ text: "a mở ra thấy offline ko có dữ liệu", force: true });
    expect(h.$("[data-report-confirm]")).toBeNull();
    expect(h.view.container.textContent).not.toContain("send anyway");
    expect(h.view.container.querySelector("[role=alert]")).toBeNull();
  } finally { await h.view.unmount(); }
});

test("a report the server now says is closed (the card shown was out of date) is sent again forced, with no question", async () => {
  const shown = make("r2", "done", "Build finished"); // open as far as this screen knows
  const h = await openReply(shown, ({ body }) => body.force === true
    ? { status: 200, json: { ok: true, data: { card: closedCard(shown) } } }
    : { status: 409, json: { ok: false, error: "confirm", data: { question: QUESTION, card: closedCard(shown) } } });
  try {
    await typeInto(h.field, "and one more thing");
    await act(async () => { h.$("[data-waiting-act='send']")!.click(); await new Promise(r => setTimeout(r, 40)); });
    expect(h.replies().map(r => r.body.force)).toEqual([undefined, true]); // the refusal, then the same words forced
    expect(h.replies()[1]!.body.text).toBe("and one more thing");
    expect(h.$("[data-report-confirm]")).toBeNull();
    expect(h.view.container.textContent).not.toContain("send anyway");
    expect(h.onCards.at(-1)?.status).toBe("answered");
  } finally { await h.view.unmount(); }
});

test("a day-old report that still waits keeps its age question, and Send anyway confirms the age", async () => {
  const old = make("r6", "done", "Old build", { createdAt: NOW - 3 * 86_400_000 });
  const h = await openReply(old, ({ body }) => body.confirmAge === true
    ? { status: 200, json: { ok: true, data: { card: closedCard(old) } } }
    : { status: 409, json: { ok: false, error: "confirm", data: { question: "This card is from 3 days ago — send anyway?", card: old } } });
  try {
    await typeInto(h.field, "still relevant");
    await act(async () => { h.$("[data-waiting-act='send']")!.click(); await new Promise(r => setTimeout(r, 20)); });
    expect(h.$("[data-report-confirm]")?.textContent).toBe("This card is from 3 days ago — send anyway?");
    await act(async () => { h.$("[data-waiting-act='send']")!.click(); await new Promise(r => setTimeout(r, 20)); });
    expect(h.replies().length).toBe(2);
    expect(h.replies()[1]!.body).toMatchObject({ confirmAge: true });
    expect(h.replies()[1]!.body.force).toBeUndefined();
  } finally { await h.view.unmount(); }
});

test("a report its manager withdrew is asked about, and Send anyway is a real button that sends", async () => {
  const withdrawn = make("r3", "done", "Old summary", { status: "dismissed", answer: { by: "manager", channel: "assistant", at: NOW - 900_000, withdrawn: { reason: "wrong numbers", by: "manager" } } } as Partial<Card>);
  const h = await openReply(withdrawn, ({ body }) => body.force === true
    ? { status: 200, json: { ok: true, data: { card: withdrawn } } }
    : { status: 409, json: { ok: false, error: "confirm", data: { question: "The manager withdrew this card — send anyway?", card: withdrawn } } });
  try {
    await typeInto(h.field, "still, please check");
    const send = () => h.$("[data-waiting-act='send']")!;
    expect(send().textContent).toBe("Send reply");
    await act(async () => { send().click(); await new Promise(r => setTimeout(r, 20)); });
    expect(h.replies().length).toBe(1);
    expect(h.replies()[0]!.body.force).toBeUndefined(); // asked first
    expect(h.$("[data-report-confirm]")?.textContent).toBe("The manager withdrew this card — send anyway?");
    expect(send().textContent).toBe("Send anyway");
    await act(async () => { send().click(); await new Promise(r => setTimeout(r, 20)); });
    expect(h.replies().length).toBe(2);
    expect(h.replies()[1]!.body).toMatchObject({ text: "still, please check", force: true });
    expect(h.$("[data-report-confirm]")).toBeNull();
  } finally { await h.view.unmount(); }
});

test("a report's reply target says it is a report, unless its manager withdrew it", () => {
  expect(cardReplyTarget(make("r4", "failed", "Preview build did not finish"))).toMatchObject({ report: true });
  expect(cardReplyTarget(make("d4", "needs_decision", "Merge?")).report).toBeUndefined();
  const withdrawn = make("r5", "done", "Old", { status: "dismissed", answer: { by: "manager", channel: "assistant", at: NOW, withdrawn: { reason: "x", by: "manager" } } } as Partial<Card>);
  expect(cardReplyTarget(withdrawn).report).toBeUndefined();
});

test("Miu's reply bar: a report that closed meanwhile is sent forced with no question; a decision shows Send anyway, which sends", async () => {
  const { CardReplyBar } = await import("../../src/web/components/assistant/cards/card-reply-bar");
  for (const kind of ["report", "decision"] as const) {
    const card = kind === "report" ? make("m1", "done", "Dashboard bots-company đã xong") : make("m2", "needs_decision", "Which provider?", { payload: { options: [{ id: "a", label: "A" }], rev: 1 } });
    const seen = stubFetch(({ body }) => body.force === true
      ? { status: 200, json: { ok: true, data: { card: closedCard(card), to: "manager" } } }
      : { status: 409, json: { ok: false, error: "confirm", data: { question: QUESTION, card: closedCard(card) } } });
    const sent: Card[] = [];
    const view = await mount(<CardReplyBar target={cardReplyTarget(card)} onClose={() => {}} onCard={c => sent.push(c)} />);
    try {
      const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
      await typeInto($("[data-decision-reply]") as HTMLTextAreaElement, "a mở ra thấy offline");
      await act(async () => { $("button[aria-label='Send to the manager chat']")!.click(); await new Promise(r => setTimeout(r, 40)); });
      const replies = () => seen.filter(s => s.url.includes("/reply"));
      if (kind === "report") {
        expect(replies().map(r => r.body.force)).toEqual([undefined, true]);
        expect(view.container.querySelector("[role=alert]")).toBeNull();
        expect(sent.at(-1)?.status).toBe("answered");
      } else {
        expect(replies().length).toBe(1);
        const alert = $("[role=alert]");
        expect(alert?.textContent).toContain(QUESTION);
        const anyway = [...(alert?.querySelectorAll("button") ?? [])].find(b => b.textContent === "Send anyway");
        expect(anyway).toBeDefined();
        await act(async () => { anyway!.click(); await new Promise(r => setTimeout(r, 40)); });
        expect(replies().length).toBe(2);
        expect(replies()[1]!.body).toMatchObject({ text: "a mở ra thấy offline", force: true });
      }
    } finally { await view.unmount(); }
  }
});

// ---- the inbox's decision card -------------------------------------------------------------------------------------

test("a decision answered elsewhere while the user typed: Send reply asks, Send anyway is a button, and it sends the words", async () => {
  const decision = make("d1", "needs_decision", "Which provider?", { okOffered: true, payload: { options: [{ id: "h", label: "Harbor ID" }, { id: "c", label: "Cedar Verify" }], rev: 1 } });
  const seen = stubFetch(({ body }) => body.force === true
    ? { status: 200, json: { ok: true, data: { cards: [], card: closedCard(decision) } } }
    : { status: 409, json: { ok: false, error: "confirm", data: { question: QUESTION, card: closedCard(decision) } } });
  useOpenCardsStore.setState({ cards: [decision], error: null, departed: null });
  const view = await mount(<WaitingWindow metadata={{ waitingCard: "d1", waitingRequest: Math.random() }} />);
  try {
    const $ = (s: string) => view.container.querySelector<HTMLElement>(s);
    await typeInto($("[data-decision-reply]") as HTMLTextAreaElement, "also, a question");
    await act(async () => { $("[data-decision-send]")!.click(); });
    await act(async () => { flushHeldAnswers(); await new Promise(r => setTimeout(r, 30)); });
    const replies = () => seen.filter(s => s.url.includes("/reply"));
    expect(replies().length).toBe(1);
    expect(replies()[0]!.body.force).toBeUndefined();
    // the question is on the card, with a button (never a dead end); the card is still there to press it on
    const confirm = $("[data-decision-confirm]");
    expect(confirm?.textContent).toContain(QUESTION);
    const button = [...(confirm?.querySelectorAll("button") ?? [])].find(b => b.textContent === "Send anyway");
    expect(button).toBeDefined();
    await act(async () => { button!.click(); await new Promise(r => setTimeout(r, 30)); });
    expect(replies().length).toBe(2);
    expect(replies()[1]!.body).toMatchObject({ text: "also, a question", force: true });
  } finally { await view.unmount(); flushHeldAnswers(); }
});
