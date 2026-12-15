/**
 * The Overnight morning report (ppm/162, review M3): its pill follows how the night went ("0 of 1 done" with work
 * waiting is not a green Done), its footer says PPM Overnight wrote it rather than "Seen by PPM…", and it offers no
 * Open chat button when there is no chat to open. Other done and failed cards are unchanged.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { OutcomeCard } = await import("../../src/web/components/assistant/cards/outcome-card");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
type Outcome = "done" | "waiting" | "partly" | "not_done";

const report = (outcome: Outcome | undefined, over: Partial<Card> = {}): Card => ({
  id: "00000162-1111-1111-1111-111111111111", kind: "done", projectName: "demo", projectKey: "/p/demo",
  sessionId: null, title: "Overnight report [Manager decides]: 0 of 1 done",
  body: "## Waiting for you\n- overnight/20300107/fix — `git push origin overnight/20300107/fix` (push)\n",
  payload: { detected: true, overnight: { nightId: "n1", night: "2030-01-07", autonomy: "manager_decides", badge: "Manager decides", outcome } },
  status: "open", answer: null, provenance: null, createdAt: 1_000, updatedAt: 1_000, ...over,
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

const render = async (card: Card) => {
  view = await mount(createElement(OutcomeCard, { card }));
  const c = view.container;
  return {
    pill: c.querySelector("[data-card-kind-label]")?.textContent ?? "",
    text: c.textContent ?? "",
    openChat: [...c.querySelectorAll("button")].some((b) => b.textContent?.includes("Open chat")),
  };
};

describe("the Overnight morning report", () => {
  it("is not a green Done when work waits for the user", async () => {
    const r = await render(report("waiting"));
    expect(r.pill).toBe("Waiting for you");
    expect(view!.container.querySelector("[data-card-kind-label]")!.className).not.toContain("success");
  });

  it("names a night with items left", async () => {
    expect((await render(report("not_done"))).pill).toBe("Not done");
    await view!.unmount();
    expect((await render(report("partly", { title: "Overnight report [Off]: 1 of 2 done" }))).pill).toBe("Partly done");
    await view!.unmount();
    expect((await render(report("done", { title: "Overnight report [Off]: 1 of 1 done", body: "## Items\n" }))).pill).toBe("Done");
  });

  it("says PPM Overnight wrote it, not that PPM saw a chat's failure", async () => {
    const r = await render(report("waiting"));
    expect(r.text).toContain("Written by PPM Overnight.");
    expect(r.text).not.toContain("Seen by PPM");
  });

  it("has no Open chat without a chat", async () => {
    expect((await render(report("waiting"))).openChat).toBe(false);
  });
});

describe("other done and failed cards", () => {
  it("keep their pill, footer and Open chat", async () => {
    const failed: Card = { ...report(undefined), kind: "failed", sessionId: "s-1", title: "Chat failed", payload: { detected: true } };
    const r = await render(failed);
    expect(r.pill).toBe("Failed");
    expect(r.text).toContain("Seen by PPM");
    expect(r.openChat).toBe(true);
    await view!.unmount();
    const done: Card = { ...report(undefined), sessionId: "s-1", title: "Shipped", payload: {} };
    expect((await render(done)).pill).toBe("Done");
  });
});
