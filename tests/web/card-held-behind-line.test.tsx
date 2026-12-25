/**
 * "N more cards about this matter wait behind this one" on an open decision card that holds others of its series,
 * and nothing on one that holds none or no longer waits.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../src/web/components/assistant/cards/assistant-card");
const { heldBehindText } = await import("../../src/web/components/assistant/cards/card-held-behind-line");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const base = (over: Partial<Card>): Card => ({
  id: "44444444-4444-4444-8444-444444444444", kind: "needs_decision", projectName: "nxsys", projectKey: "k", sessionId: "mgr-1",
  title: "HAL: máy pilot đặt ở đâu?", body: "Body", payload: {}, status: "open", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(), ...over,
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

describe("cards held behind an open card", () => {
  it("says how many wait behind it", async () => {
    view = await mount(<AssistantCard card={base({ heldBehind: 2 })} />);
    expect(view.container.querySelector("[data-card-held-behind]")?.textContent).toBe("2 more cards about this matter wait behind this one.");
  });

  it("says nothing when none wait or the card was answered", async () => {
    view = await mount(<AssistantCard card={base({})} />);
    expect(view.container.querySelector("[data-card-held-behind]")).toBeNull();
    await view.unmount();
    view = await mount(<AssistantCard card={base({ heldBehind: 1, status: "answered" })} />);
    expect(view.container.querySelector("[data-card-held-behind]")).toBeNull();
  });

  it("counts one card in the singular", () => {
    expect(heldBehindText(1)).toBe("1 more card about this matter waits behind this one.");
  });
});
