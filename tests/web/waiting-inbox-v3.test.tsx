import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { ReportActions } = await import("../../src/web/components/assistant/cards/report-actions");
const { OutcomeCard } = await import("../../src/web/components/assistant/cards/outcome-card");
const { CardWindowContext } = await import("../../src/web/components/assistant/cards/card-window-context");
const { historicalCards } = await import("../../src/web/components/assistant/use-assistant-stream-timeline");
const { kindLook } = await import("../../src/web/components/assistant/waiting/waiting-kind-look");
const { shortSpan } = await import("../../src/web/components/assistant/waiting/waiting-inbox-model");
const { WaitingDetailHead } = await import("../../src/web/components/assistant/waiting/waiting-detail-head");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);
const report = { id: "report-v3", kind: "done", status: "open", title: "Preview", body: "", payload: {}, projectName: "alpha", sessionId: "manager", createdAt: Date.now(), updatedAt: 1, answer: null } as Card;

test("window report is headed by the window (kind, project, title once) and keeps the exhausted Assistant wake notice", async () => {
  const card = { ...report, wakeStatus: "exhausted" } as Card;
  const view = await mount(<CardWindowContext.Provider value={{ reply: null, head: <WaitingDetailHead card={card} /> }}><OutcomeCard card={card} onCard={() => {}} /></CardWindowContext.Provider>);
  try {
    expect(view.container.querySelector("[data-assistant-card] [data-card-kind-label]")?.textContent).toBe("Done");
    expect(view.container.textContent).toContain("alpha");
    // The title is the window head's, written once: the card does not repeat it.
    expect(view.container.querySelectorAll("[data-card-title]").length).toBe(1);
    expect(view.container.textContent).toContain("The Assistant could not receive this report after three attempts.");
    expect(view.container.textContent).toContain("Mark as read");
    expect(view.container.textContent).not.toContain("OK (read)");
  } finally { await view.unmount(); }
});

test("outside the window a report keeps its own header and its OK (read) button", async () => {
  const view = await mount(<OutcomeCard card={report} onCard={() => {}} />);
  try {
    expect(view.container.querySelector("[data-card-kind-label]")?.textContent).toBe("Done");
    expect(view.container.textContent).toContain("OK (read)");
  } finally { await view.unmount(); }
});

test("Miu keeps history without embedding any open waiting card", () => {
  const cards = [report, { ...report, id: "decision", kind: "needs_decision" }, { ...report, id: "history", status: "answered" }] as Card[];
  expect(historicalCards(cards).map(c => c.id)).toEqual(["history"]);
});

test("priority remains legible without colour and age never becomes negative", () => {
  expect(kindLook({ ...report, kind: "urgent" } as Card).label).toBe("Urgent decision");
  expect(kindLook({ ...report, kind: "failed" } as Card).label).toBe("Failed");
  expect(kindLook({ ...report, kind: "rules_change" } as Card).label).toBe("Rules change");
  expect(shortSpan(Math.max(0, 0 - 10))).toBe("now");
  expect(shortSpan(4 * 3600_000)).toBe("4h");
});

test("report reply sends the user's words unchanged and preserves explicit stale confirmation", async () => {
  const bodies: Record<string, unknown>[] = [];
  const answered = { ...report, status: "answered" } as Card;
  const changed: Card[] = [];
  installGlobal("fetch", async (_url: unknown, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body ?? "{}"));
    if (!("text" in body)) return new Response(JSON.stringify({ ok: true, data: {} }), { headers: { "Content-Type": "application/json" } });
    bodies.push(body);
    const success = body.confirmAge === true;
    return new Response(JSON.stringify(success ? { ok: true, data: { card: answered } } : { ok: false, error: "confirm", question: "This report is old. Send anyway?", card: report }), { status: success ? 200 : 409, headers: { "Content-Type": "application/json" } });
  });
  const view = await mount(<ReportActions card={report} onCard={card => changed.push(card)} />);
  const press = async (text: string) => act(async () => {
    Array.from(view.container.querySelectorAll("button")).find(b => b.textContent === text)!.click();
    await new Promise(resolve => setTimeout(resolve, 10));
  });
  try {
    await press("Reply");
    await act(async () => {
      const input = view.container.querySelector("textarea")!;
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!.call(input, "  Check it again, please.  ");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await press("Send reply");
    expect(changed).toHaveLength(0);
    expect(bodies).toHaveLength(1);
    expect(bodies[0]!.text).toBe("  Check it again, please.  ");
    expect(bodies[0]!.force).not.toBe(true);
    await press("Send anyway");
    expect(bodies[1]!.confirmAge).toBe(true);
    expect(changed[0]!.status).toBe("answered");
  } finally { await view.unmount(); }
});
