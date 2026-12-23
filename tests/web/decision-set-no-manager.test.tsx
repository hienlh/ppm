/**
 * A decision card with no manager chat (the handed-off work checker's card in a project that has none, ppm/148) has
 * nowhere to send an answer: the set draws no answer box and no Send this one, keeps Dismiss in reach whatever the
 * width, still lets the chat the card names be opened, and Dismiss really dismisses. A card with a manager is
 * unchanged.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const store = await import("../../src/web/stores/assistant-open-cards-store");
const { useOpenCardsStore } = store;
const { DecisionSet } = await import("../../src/web/components/assistant/cards/decision-set/decision-set");
const { cardHasManager } = await import("../../src/web/lib/decision-set/decision-set-model");
const { api } = await import("../../src/web/lib/api-client");
const { resetDecisionSet } = await import("../../src/web/stores/decision-set-store");
const { act } = await import("react");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const handedOff = (over: Partial<Card> = {}): Card => ({
  id: "00000148-1111-1111-1111-111111111111", kind: "needs_decision", projectName: "nxsys-workspace", projectKey: "/p/nxsys-workspace",
  sessionId: null, title: "1 handed-off task needs a look",
  body: 'nxsys-workspace/115 "Fix": stopped.\n\nThis project has no manager chat to look into it.',
  payload: { detected: true, tasks: [{ taskId: "t-115", sessionId: "child-115", ref: "nxsys-workspace/115", title: "Fix" }] },
  status: "open", answer: null, provenance: null, createdAt: 1_000, updatedAt: 1_000, ...over,
});

let openList: Card[] = [];
let view: Mounted | null = null;
const posts: string[] = [];
const spies: Array<{ mockRestore(): void }> = [];
beforeEach(() => {
  posts.length = 0;
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
    if (url.startsWith("/api/assistant/cards/open")) return { cards: openList };
    if (url.startsWith("/api/assistant/managers")) return { managers: [] };
    return { cards: [], nextBefore: null };
  }) as never));
  spies.push(spyOn(api, "post").mockImplementation((async (url: string) => {
    posts.push(url);
    return { card: { ...openList[0]!, status: "dismissed" } };
  }) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
  await act(async () => { useOpenCardsStore.setState({ cards: null }); });
  resetDecisionSet();
});

const q = (sel: string) => view!.container.querySelector(sel);
const settle = () => act(async () => { store.resyncOpenCards(); await new Promise((r) => setTimeout(r, 0)); });

describe("a decision card with no manager chat", () => {
  it("knows it has no manager chat from its session id alone", () => {
    expect(cardHasManager(handedOff())).toBe(false);
    expect(cardHasManager(handedOff({ sessionId: "mgr-1" }))).toBe(true);
  });

  it("draws no answer box and no Send this one, and says why", async () => {
    openList = [handedOff()];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-decision-card]")).not.toBeNull();
    expect(q("[data-decision-card] textarea")).toBeNull();
    expect(q("[data-decision-send-one]")).toBeNull();
    expect(q("[data-decision-no-manager]")?.textContent).toContain("No manager chat");
  });

  it("draws no Send all while no card of the set can take an answer (ppm/213)", async () => {
    openList = [handedOff(), handedOff({ id: "00000148-3333-3333-3333-333333333333" })];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-decision-actions] [data-decision-dismiss]")).not.toBeNull();
    expect(q("[data-decision-send-all]")).toBeNull();
    expect(view.container.textContent).toContain("←→ cards");
    expect(view.container.textContent).not.toContain("1–9 choose");
    expect(view.container.textContent).not.toContain("Ctrl+Enter send all");
  });

  it("keeps Send all beside Dismiss while another card of the set can be answered", async () => {
    openList = [handedOff(), handedOff({ id: "00000148-4444-4444-4444-444444444444", sessionId: "mgr-1" })];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-decision-actions] [data-decision-dismiss]")).not.toBeNull();
    expect(q("[data-decision-send-all]")).not.toBeNull();
    expect(view.container.textContent).toContain("1–9 choose · O other · Ctrl+Enter send all");
  });

  it("offers Dismiss in the action row and in the head, and a press dismisses the card", async () => {
    openList = [handedOff()];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-decision-card] button[title='Dismiss this card']")).not.toBeNull();
    const dismiss = q("[data-decision-actions] [data-decision-dismiss]") as HTMLButtonElement;
    expect(dismiss).not.toBeNull();
    expect(dismiss.disabled).toBe(false);
    await click(dismiss);
    expect(posts).toEqual(["/api/assistant/cards/00000148-1111-1111-1111-111111111111/dismiss"]);
  });

  it("keeps the row that opens the chat the card names, and drops the dead 'Open manager chat'", async () => {
    openList = [handedOff()];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-card-tasks] button[title^='Open the chat working on']")?.textContent).toContain("Open chat");
    expect(q("[data-decision-card] button[title='Open manager chat']")).toBeNull();
  });

  it("is unchanged for a card with a manager chat", async () => {
    openList = [handedOff({ sessionId: "mgr-1" })];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-decision-card] textarea")).not.toBeNull();
    expect(q("[data-decision-send-one]")).not.toBeNull();
    expect(q("[data-decision-dismiss]")).toBeNull();
    expect(q("[data-decision-no-manager]")).toBeNull();
    expect(q("[data-decision-card] button[title='Open manager chat']")).not.toBeNull();
  });
});

describe("an Overnight card (ppm/162): no manager chat, but its choices can be pressed", () => {
  const overnight = (over: Partial<Card> = {}): Card => handedOff({
    id: "00000162-2222-2222-2222-222222222222", projectName: "demo", title: "Overnight: allow No limits for demo?",
    body: "Nothing changes until you press Allow here.",
    payload: { detected: true, overnight: { project: "demo" }, options: [{ id: "allow", label: "Allow" }, { id: "keep", label: "Keep the current settings" }] },
    okOffered: true, ...over,
  });

  it("is pressable though it names no chat", () => {
    expect(cardHasManager(overnight())).toBe(true);
    expect(cardHasManager(overnight({ payload: { detected: true, overnight: { project: "demo" } } }))).toBe(false);
  });

  it("offers its choices and no answer box, and a press goes to the card's choose route", async () => {
    openList = [overnight()];
    view = await mount(createElement(DecisionSet));
    await settle();
    expect(q("[data-decision-card] textarea")).toBeNull();
    expect(q("[data-decision-no-manager]")).toBeNull();
    expect(q("[data-decision-card] button[title='Open manager chat']")).toBeNull();
    const tiles = [...view!.container.querySelectorAll("[data-decision-card] [role='group'] [role='button']")];
    expect(tiles.map((b) => b.textContent)).toEqual([expect.stringContaining("Allow"), expect.stringContaining("Keep the current settings")]);
    await click(tiles[0] as HTMLElement);
    await click(q("[data-decision-send-one]") as HTMLButtonElement);
    expect(posts).toEqual(["/api/assistant/cards/00000162-2222-2222-2222-222222222222/choose"]);
  });
});
