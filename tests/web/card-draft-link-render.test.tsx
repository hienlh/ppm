/**
 * A manager's draft card opens the place it replies into from its To line, in a new tab, and links nothing unsafe
 * (TS 90b6a92a5, `tests/unit/web/assistant-cards-render.test.tsx`).
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../src/web/components/assistant/cards/assistant-card");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const base = (over: Partial<Card>): Card => ({
  id: "11111111-1111-1111-1111-111111111111", kind: "done", projectName: "api", projectKey: "k", sessionId: "mgr-1",
  title: "Title", body: "", payload: {}, status: "open", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(), ...over,
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

describe("a draft's To line", () => {
  it("opens the draft's permalink from its To line in a new tab, and links nothing unsafe", async () => {
    const link = "https://nxsys.slack.com/archives/C01/p1733900000123456";
    const draftCard = (to: string, extra: { link?: string } = {}) => base({
      kind: "needs_decision", title: "Reply in the thread", payload: { draft: { to, text: "Fixed.", sha256: "x", ...extra } },
    });
    const anchors = () => [...view!.container.querySelectorAll("[data-card-draft] figcaption a")];

    view = await mount(<AssistantCard card={draftCard("#culi-devs thread", { link })} />);
    expect(anchors().map((a) => [a.getAttribute("href"), a.getAttribute("target"), a.getAttribute("rel"), a.textContent])).toEqual([
      [link, "_blank", "noopener noreferrer", "#culi-devs thread"],
    ]);
    await view.unmount();

    view = await mount(<AssistantCard card={draftCard("PR https://github.com/o/r/pull/7")} />);
    expect(anchors().map((a) => [a.getAttribute("href"), a.textContent])).toEqual([["https://github.com/o/r/pull/7", "https://github.com/o/r/pull/7"]]);
    expect(view.container.querySelector("[data-card-draft] figcaption")?.textContent).toContain("to PR https://github.com/o/r/pull/7");
    await view.unmount();

    for (const [to, extra] of [["#ops", { link: "javascript:alert(1)" }], ["javascript:alert(1)", {}], ["Jim", {}]] as const) {
      view = await mount(<AssistantCard card={draftCard(to, extra)} />);
      expect(anchors()).toHaveLength(0);
      expect(view.container.querySelector("[data-card-draft] figcaption")?.textContent).toContain(`to ${to}`);
      await view.unmount();
    }
    view = null;
  });
});
