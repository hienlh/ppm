/**
 * Effect lines, retire cards and consolidation (ppm/154 phase C) in the browser: a retire card's
 * Remove / Keep / Lock reach their routes, and a lesson card whose place is full saves only once a
 * lesson in force is ticked to retire, sending that pick.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../src/web/components/assistant/cards/assistant-card");
const { api } = await import("../../src/web/lib/api-client");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
type LearnItem = import("../../src/shared/learn-items").LearnItem;

const card = (payload: Card["payload"], over: Partial<Card> = {}): Card => ({
  id: "11111111-1111-4111-8111-111111111111", kind: "lesson", projectName: "app", projectKey: "/app", sessionId: "s",
  title: "This lesson may not be helping", body: "b", payload, status: "open", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(), ...over,
});
const inForce = (id: string, lesson: string, line: string, locked = false): LearnItem => ({
  id, project: "app", scopeKind: "project", scopeId: "app", target: "memory", targetRef: null, cue: "c", lesson, evidence: "e",
  confidence: "high", status: "adopted", lint: null, cardId: null, baseRevision: null, adoptedRef: null, locked, sourceSession: "s",
  sourceTurns: null, createdAt: 0, decidedAt: 0, retiredAt: null, retireReason: null, costUsd: null,
  effect: { verdict: "unused", line, computedAt: 0, runsBefore: 0, runsAfter: 0, rateBefore: null, rateAfter: null, correctionsBefore: 0, correctionsAfter: 0, inPlay: 0, runsSince: 40 },
});

let view: Mounted | null = null;
let posts: Array<[string, unknown]> = [];
let room: unknown = { cap: 30, what: "memories", used: 3, full: false, inForce: [] };
const spies: Array<{ mockRestore(): void }> = [];
beforeEach(() => {
  posts = [];
  spies.push(spyOn(api, "post").mockImplementation((async (url: string, body: unknown) => { posts.push([url, body]); return {}; }) as never));
  spies.push(spyOn(api, "get").mockImplementation((async () => room) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
});
const button = (name: string) => [...view!.container.querySelectorAll("button")].find((b) => b.textContent?.trim() === name)!;
const settle = () => new Promise((r) => setTimeout(r, 20));

describe("a retire card", () => {
  const retire = card({ learnItem: "li-1", retire: { verdict: "hurt", line: "Since Dec 1 · 30 runs · rough 18% → 22% · corrections 1 → 3 · probably hurt", lesson: "Take the lock.", target: "project_rules" } });

  it("shows the lesson and its effect line, with Remove, Keep and Lock", async () => {
    view = await mount(<AssistantCard card={retire} />);
    expect(view.container.querySelector("[data-retire-lesson]")?.textContent).toBe("“Take the lock.”");
    expect(view.container.querySelector("[data-effect-line]")?.textContent).toEndWith("probably hurt");
    expect([...view.container.querySelectorAll("button")].map((b) => b.textContent?.trim()).filter((t) => ["Remove", "Keep", "Lock"].includes(t!)))
      .toEqual(["Remove", "Keep", "Lock"]);
  });

  for (const [name, url, body] of [
    ["Remove", "/api/learn/items/li-1/retire", {}],
    ["Keep", "/api/learn/items/li-1/keep", {}],
    ["Lock", "/api/learn/items/li-1/lock", { locked: true }],
  ] as const) {
    it(`${name} reaches its route`, async () => {
      view = await mount(<AssistantCard card={retire} />);
      await click(button(name));
      expect(posts).toEqual([[url, body]]);
    });
  }

  it("an answered retire card offers nothing", async () => {
    view = await mount(<AssistantCard card={{ ...retire, status: "answered", answer: { by: "user", channel: "telegram", at: 0, note: "Kept" } }} />);
    expect(button("Remove")).toBeUndefined();
  });
});

describe("a lesson card whose place is full", () => {
  const lesson = card({
    learnItem: "li-new",
    learn: { cue: "c", lesson: "Run bun test first.", evidence: "e", confidence: "high", target: "memory", targets: ["memory"], status: "proposed", lint: null },
  }, { title: "PPM learned something" });

  it("saves at once while there is room", async () => {
    room = { cap: 30, what: "memories", used: 3, full: false, inForce: [] };
    view = await mount(<AssistantCard card={lesson} />);
    await settle();
    expect(view.container.querySelector('[data-testid="lesson-room-picker"]')).toBeNull();
    await click(button("Save"));
    expect(posts).toEqual([["/api/learn/items/li-new/save", { target: "memory" }]]);
  });

  it("asks which lesson to retire, with effect lines, skips locked ones, and sends the pick", async () => {
    room = {
      cap: 30, what: "memories", used: 30, full: true,
      inForce: [inForce("li-a", "Old A.", "40 runs · never used"), inForce("li-b", "Old B.", "Since Nov 2 · 12 runs · too early to tell"), inForce("li-c", "Locked C.", "x", true)],
    };
    view = await mount(<AssistantCard card={lesson} />);
    await settle();
    const picker = view.container.querySelector('[data-testid="lesson-room-picker"]')!;
    expect(picker.textContent).toContain("PPM already keeps 30 learned memories here");
    expect([...picker.querySelectorAll("[data-effect-line]")].map((e) => e.textContent)).toEqual(["40 runs · never used", "Since Nov 2 · 12 runs · too early to tell"]);
    expect((button("Save") as HTMLButtonElement).disabled).toBe(true);
    await click(picker.querySelector('input[aria-label="Old B."]')!);
    expect((button("Save") as HTMLButtonElement).disabled).toBe(false);
    await click(button("Save"));
    expect(posts).toEqual([["/api/learn/items/li-new/save", { target: "memory", retire: "li-b" }]]);
  });
});
