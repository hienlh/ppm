import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { OutcomeCard } = await import("../../src/web/components/assistant/cards/outcome-card");
const { CardWindowContext } = await import("../../src/web/components/assistant/cards/card-window-context");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

test("report Undo is offered only for a successful dismissal, not a stale refusal", async () => {
  const card = { id: "report", title: "Report", body: "", payload: {}, kind: "done", status: "open", createdAt: 1, updatedAt: 1, projectName: "alpha", answer: null } as Card;
  const dismissed = { ...card, status: "dismissed" } as Card;
  for (const success of [false, true]) {
    let undoOffers = 0;
    installGlobal("fetch", async () => new Response(JSON.stringify(success ? { ok: true, data: { card: dismissed } } : { ok: false, error: "already_answered", card: dismissed }), { status: success ? 200 : 409, headers: { "Content-Type": "application/json" } }));
    const view = await mount(<CardWindowContext.Provider value={{ reply: null, onReportDismissed: () => undoOffers++ }}><OutcomeCard card={card} onCard={() => {}} /></CardWindowContext.Provider>);
    try {
      await act(async () => { Array.from(view.container.querySelectorAll("button")).find(button => button.textContent?.startsWith("Mark as read"))!.click(); await new Promise(resolve => setTimeout(resolve, 10)); });
      expect(undoOffers).toBe(success ? 1 : 0);
    } finally { await view.unmount(); }
  }
});
