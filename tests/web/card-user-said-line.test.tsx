/**
 * "You said before" on a manager's card about a task: the newest of the user's earlier words on
 * one folded line, the rest one tap away, and nothing at all on a card that carries none.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../src/web/components/assistant/cards/assistant-card");
const { userSaidSummary } = await import("../../src/web/components/assistant/cards/card-user-said-line");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const base = (over: Partial<Card>): Card => ({
  id: "11111111-1111-4111-8111-111111111111", kind: "needs_decision", projectName: "nxsys", projectKey: "k", sessionId: "mgr-1",
  title: "Thử HAL ghi Zoho: anh gửi email test?", body: "Body", payload: {}, status: "open", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(), ...over,
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

describe("what the user said before", () => {
  it("shows the newest on one folded line and the rest inside", async () => {
    const said = [
      { at: Date.now() - 60_000, text: "E gửi đi, e có cầm outlook của anh rồi mà" },
      { at: Date.now() - 86_400_000, text: "Chose \"Dùng subscription\"" },
    ];
    view = await mount(<AssistantCard card={base({ payload: { userSaid: said } })} />);
    const fold = view.container.querySelector("details[data-card-user-said]");
    expect(fold).not.toBeNull();
    expect(fold!.querySelector("summary")?.textContent).toBe("You said before: “E gửi đi, e có cầm outlook của anh rồi mà” +1");
    expect([...fold!.querySelectorAll("li")].map((li) => li.textContent?.includes("“"))).toEqual([true, true]);
    expect((fold as HTMLDetailsElement).open).toBe(false);
  });

  it("is absent on a card with nothing said before", async () => {
    view = await mount(<AssistantCard card={base({})} />);
    expect(view.container.querySelector("[data-card-user-said]")).toBeNull();
  });

  it("cuts a long quote so the fold stays one line", () => {
    const long = "a ".repeat(100);
    const cut = userSaidSummary(long);
    expect(cut.length).toBe(90);
    expect(cut.endsWith("…")).toBe(true);
    expect(userSaidSummary("  OK  ")).toBe("OK");
  });
});
