/**
 * Monday's line about last week's decision cards on the morning digest: shown as a line of its
 * own, and not counted among the projects in the card's head.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../src/web/components/assistant/cards/assistant-card");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const digest = (payload: Card["payload"]): Card => ({
  id: "33333333-3333-4333-8333-333333333333", kind: "digest", projectName: null, projectKey: null, sessionId: null,
  title: "Morning digest", body: "", payload, status: "info", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(),
} as Card);

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

describe("the weekly card figures on the digest", () => {
  it("is a line of its own, not a project", async () => {
    const line = "Cards last week: re-asks 19/100 (was 24), decided within 15 min 52%, worst project: nxsys 25.";
    view = await mount(<AssistantCard card={digest({ date: "2026-12-28", projects: [{ name: "ppm", state: "answered", items: ["Shipped 0.28.1"] }], cardStats: { line } } as Card["payload"])} />);
    // A digest comes folded: open it as the user does.
    await click(view.container.querySelector("[data-digest-fold] button"));
    expect(view.container.querySelector("[data-digest-fold]")?.getAttribute("data-digest-fold")).toBe("open");
    expect(view.container.querySelector("[data-digest-card-stats]")?.textContent).toBe(line);
    expect(view.container.textContent).toContain("1 project, 1 item");
    expect(view.container.textContent).not.toContain("2 projects");
  });

  it("is absent on a digest without it", async () => {
    view = await mount(<AssistantCard card={digest({ date: "2026-12-29", projects: [{ name: "ppm", state: "answered", items: ["Shipped 0.28.1"] }] } as Card["payload"])} />);
    await click(view.container.querySelector("[data-digest-fold] button"));
    expect(view.container.textContent).toContain("Shipped 0.28.1");
    expect(view.container.querySelector("[data-digest-card-stats]")).toBeNull();
  });
});
