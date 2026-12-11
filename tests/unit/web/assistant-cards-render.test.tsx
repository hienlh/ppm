/**
 * PPM Assistant's cards in the browser: every kind draws its own buttons only while it waits, Allow
 * is absent when the card does not show the whole request, a manager's words carry the
 * server-written provenance line and render as text, a draft shows hidden characters, and an
 * answered card keeps its content with a status line instead of buttons. Phone buttons are the chip
 * row's 26 px; question options keep 44 px.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "../../helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../../src/web/components/assistant/cards/assistant-card");
const { api } = await import("../../../src/web/lib/api-client");
type Card = import("../../../src/shared/assistant-cards").AssistantCard;

const base = (over: Partial<Card>): Card => ({
  id: "11111111-1111-1111-1111-111111111111", kind: "done", projectName: "api", projectKey: "k", sessionId: "mgr-1",
  title: "Title", body: "", payload: {}, status: "open", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(), ...over,
});

let view: Mounted | null = null;
let posts: Array<{ url: string; body: unknown }> = [];
const spies: Array<{ mockRestore(): void }> = [];
beforeEach(() => {
  posts = [];
  spies.push(spyOn(api, "post").mockImplementation((async (url: string, body: unknown) => { posts.push({ url, body }); return {}; }) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
});

const buttons = () => [...view!.container.querySelectorAll("button")].map((b) => b.textContent?.trim());

describe("assistant cards", () => {
  it("offers Allow on an approval only when the whole request is shown", async () => {
    const deciding = { kind: "command", title: "Bash", facts: [], text: "npm publish", complete: true };
    view = await mount(<AssistantCard card={base({ kind: "approval", payload: { requestId: "r", deciding } })} />);
    expect(buttons()).toEqual(["Allow", "Deny", "Open chat"]);
    expect(view.container.querySelector("[data-card-command]")?.textContent).toBe("npm publish");
    await click([...view.container.querySelectorAll("button")].find((b) => b.textContent?.includes("Allow"))!);
    expect(posts).toEqual([{ url: "/api/assistant/cards/11111111-1111-1111-1111-111111111111/answer", body: { decision: "allow", clientId: expect.any(String) } }]);
    await view.unmount();
    view = await mount(<AssistantCard card={base({ kind: "approval", payload: { requestId: "r", deciding: { ...deciding, complete: false, incompleteReason: "Cut short." } } })} />);
    expect(buttons()).toEqual(["Deny", "Open chat"]);
    expect(view.container.textContent).toContain("Cut short.");
  });

  it("shows a decision's provenance line and draft verbatim with hidden characters revealed", async () => {
    view = await mount(<AssistantCard card={base({
      kind: "needs_decision", title: "Reply to the client", provenance: "Written by the api manager AI",
      payload: { draft: { to: "client@example.com", text: "Hi <b>there</b>\u202E", sha256: "x" } },
    })} />);
    expect(view.container.querySelector("[data-card-provenance]")?.textContent).toBe("Written by the api manager AI");
    const draft = view.container.querySelector("[data-card-draft]")!;
    expect(draft.textContent).toContain("Hi <b>there</b>⟨U+202E⟩");
    expect(draft.querySelector("b")).toBeNull();
    // The server did not offer an OK on this card: only the user's own words, through Reply.
    expect(buttons()).toEqual(["Reply", "Open chat", "Dismiss"]);
    // In the stream the buttons never stick: they would float over the messages below.
    expect(view.container.querySelector("[data-card-actions]")?.hasAttribute("data-sticky")).toBe(false);
  });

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

  it("sends OK with the exact draft's hash only when the server offers it", async () => {
    const sha = "d".repeat(64);
    view = await mount(<AssistantCard card={base({
      kind: "needs_decision", title: "Slack draft", okOffered: true, payload: { draft: { to: "#devs", text: "Shipping today.", sha256: sha } },
    })} />);
    expect(buttons()).toEqual(["OK, send", "Reply", "Open chat", "Dismiss"]);
    await click([...view.container.querySelectorAll("button")].find((b) => b.textContent?.includes("OK, send"))!);
    expect(posts[0]!.url).toBe("/api/assistant/cards/11111111-1111-1111-1111-111111111111/ok");
    expect(posts[0]!.body).toMatchObject({ draftSha256: sha });
  });

  it("Reply opens the reply bar, which sends the user's words to the card and closes", async () => {
    const { CardReplyBar } = await import("../../../src/web/components/assistant/cards/card-reply-bar");
    const { useCardReplyStore } = await import("../../../src/web/stores/assistant-card-reply-store");
    view = await mount(<><AssistantCard card={base({ kind: "needs_decision", title: "Release 2.14", projectName: "nxsys" })} /><CardReplyBar /></>);
    expect(view.container.querySelector("[data-card-reply-bar]")).toBeNull();
    await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "Reply")!);
    const bar = view.container.querySelector("[data-card-reply-bar]")!;
    expect(bar.querySelector("[data-card-reply-quote]")?.textContent).toContain("Replying to card");
    expect(bar.querySelector("[data-card-reply-title]")?.textContent).toBe("nxsys · Release 2.14");
    const area = bar.querySelector("textarea")!;
    expect(area.getAttribute("placeholder")).toBe("Your words go to the manager chat word for word…");
    const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(area), "value")!.set!;
    const { act } = await import("react");
    await act(async () => {
      setter.call(area, "Make it tomorrow morning 👍");
      area.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(bar.querySelector("button[aria-label='Send to the manager chat']")!);
    expect(posts.at(-1)).toMatchObject({ url: "/api/assistant/cards/11111111-1111-1111-1111-111111111111/reply", body: { text: "Make it tomorrow morning 👍" } });
    expect(useCardReplyStore.getState().target).toBeNull();
  });

  it("drops the buttons of a card that no longer waits and says how it ended", async () => {
    view = await mount(<AssistantCard card={base({
      kind: "approval", status: "resolved", payload: { requestId: "r" },
      answer: { by: "user", channel: "telegram", at: Date.now(), note: "Answered on Telegram" },
    })} />);
    expect(buttons()).toEqual([]);
    expect(view.container.querySelector("[data-card-status-line]")?.textContent).toMatch(/^Answered on Telegram · \d\d:\d\d$/);
  });

  it("answers a single-choice question with the chat's own form: a tap picks, Submit answers", async () => {
    view = await mount(<AssistantCard card={base({
      kind: "question", payload: { requestId: "q", questions: [{ id: "q1", question: "Ship now?", multiSelect: false, allowsFreeText: false, options: [{ label: "Yes (Recommended)", description: "Publish 0.25.6 tonight." }, { label: "No" }] }] },
    })} />);
    expect(view.container.querySelector("[data-question-card]")).not.toBeNull();
    const tiles = [...view.container.querySelectorAll("[data-question-option]")];
    expect(tiles.map((t) => t.textContent)).toEqual(["1Yes (Recommended)Publish 0.25.6 tonight.", "2No"]);
    const submit = () => [...view!.container.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Submit"))!;
    expect(submit().disabled).toBe(true);
    await click(tiles[1]!);
    expect(posts).toEqual([]);
    await click(submit());
    // The tab's id goes along: a manager's `open_for_user` opens on the tab its card was answered from.
    expect(posts[0]!.body).toEqual({ answersById: { q1: ["No"] }, clientId: expect.any(String) });
  });

  it("answers every question of a card together, several choices where allowed", async () => {
    view = await mount(<AssistantCard card={base({
      kind: "question", payload: { requestId: "q", questions: [
        { id: "q1", header: "PR #87", question: "Merge?", multiSelect: false, allowsFreeText: true, options: [{ label: "Merge, off by default (Recommended)" }, { label: "Not yet" }] },
        { id: "q2", header: "Review", question: "Which PRs?", multiSelect: true, allowsFreeText: false, options: [{ label: "#88" }, { label: "#89" }, { label: "#93" }] },
      ] },
    })} />);
    expect(view.container.querySelector("[data-card-kind-label]")?.textContent).toBe("2 questions");
    const submit = () => [...view!.container.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Submit"))!;
    const tile = (i: number) => view!.container.querySelector(`[data-question-option="${i}"]`)!;
    await click(tile(0));
    await click(view.container.querySelector('[data-question-tab="1"]'));
    await click(tile(0));
    await click(tile(2));
    expect(submit().textContent).toBe("Submit ✓");
    await click(submit());
    expect(posts[0]!.body).toEqual({ answersById: { q1: ["Merge, off by default (Recommended)"], q2: ["#88", "#93"] }, clientId: expect.any(String) });
  });

  it("folds long text only once it is measured longer than the fold, behind Show more", async () => {
    const { CardText } = await import("../../../src/web/components/assistant/cards/card-shell");
    // A text measured at 0 (a card mounted in a hidden tab) is never clamped with no way to open it.
    view = await mount(<CardText text="closed" fold />);
    expect(view.container.querySelector("[data-card-text]")!.className).not.toContain("max-h-");
    expect(view.container.querySelector("[data-card-text-toggle]")).toBeNull();
    await view.unmount();
    const real = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollHeight");
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", { configurable: true, get: () => 900 });
    try {
      view = await mount(<><CardText text="open" fold={false} /><CardText text="closed" fold /></>);
      const [open, closed] = [...view.container.querySelectorAll("[data-card-text]")];
      expect(open!.className).not.toContain("max-h-");
      expect(closed!.className).toContain("max-h-[11.25rem]");
      const toggle = view.container.querySelector("[data-card-text-toggle]")!;
      expect(toggle.textContent).toBe("Show more");
      // A text button: 28px, 26px on a phone, never the 44px minimum (design guidelines rule 3).
      expect(toggle.className).toContain("h-7 max-md:h-[26px]");
      expect(toggle.className).not.toContain("min-h-11");
      await click(toggle);
      expect(closed!.className).not.toContain("max-h-");
      expect(toggle.textContent).toBe("Show less");
    } finally {
      if (real) Object.defineProperty(HTMLElement.prototype, "scrollHeight", real);
      else delete (HTMLElement.prototype as { scrollHeight?: number }).scrollHeight;
    }
  });

  it("says a failed answer inside the button row, where the user is looking", async () => {
    spies.push(spyOn(api, "post").mockImplementation((async () => { throw new Error("Chats are not available in this PPM process"); }) as never));
    view = await mount(<AssistantCard card={base({ kind: "needs_decision", okOffered: true })} />);
    await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "OK")!);
    expect(view.container.querySelector("[data-card-actions] [role=alert]")?.textContent).toBe("Chats are not available in this PPM process");
  });

  it("draws a held rules change in file order and offers Approve only for the whole change", async () => {
    const changes = [{ op: "remove" as const, line: "Never merge to master without the user's OK." }, { op: "add" as const, line: "Keep PRs small." }];
    view = await mount(<AssistantCard card={base({ kind: "rules_change", payload: { changes, rulesComplete: true, rulesHash: "h" } })} />);
    const ops = [...view.container.querySelectorAll("[data-diff-op]")].map((l) => `${l.getAttribute("data-diff-op")}:${l.textContent}`);
    expect(ops).toEqual(["remove:−Removed: Never merge to master without the user's OK.", "add:+Added: Keep PRs small."]);
    expect(buttons()).toEqual(["Approve change", "Revert"]);
    await view.unmount();
  });

  describe("a held rules change the card does not hold whole", () => {
    const hash = "a".repeat(64);
    const long = Array.from({ length: 45 }, (_, i) => ({ op: (i % 3 ? "add" : "remove") as "add" | "remove", line: `Rule ${i}` }));
    const settle = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0)); };
    const answer = (change: unknown) => spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
      gets.push(url);
      if (change instanceof Error) throw change;
      return { card: base({ kind: "rules_change" }), change };
    }) as never));
    let gets: string[] = [];
    beforeEach(() => { gets = []; });

    it("reads the whole change, shows it scrollable in file order, and approves it on the card", async () => {
      answer({ waiting: true, changes: long, proposed: null, hiddenCharacters: false });
      view = await mount(<AssistantCard card={base({ kind: "rules_change", payload: { changes: long.slice(0, 40), rulesHash: hash } })} />);
      await settle();
      expect(gets).toEqual(["/api/assistant/cards/11111111-1111-1111-1111-111111111111/rules-change"]);
      expect(view.container.querySelectorAll("[data-rules-change-full] [data-diff-op]").length).toBe(45);
      expect(view.container.querySelector("[data-rules-change-full] [data-diff-op]")?.textContent).toBe("−Removed: Rule 0");
      expect(view.container.querySelector("[data-rules-change-full] pre")?.className).toContain("overflow-auto");
      expect(buttons()).toEqual(["Approve change", "Revert", "Open in Settings"]);
      await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "Approve change")!);
      expect(posts).toEqual([{ url: "/api/assistant/managers/api/rules/decision", body: { action: "approve", hash } }]);
    });

    it("approves an org layer's change through that layer, and names the Rules screen", async () => {
      answer({ waiting: true, changes: long, proposed: null, hiddenCharacters: false });
      const scope = { kind: "self", id: "agent-1" };
      view = await mount(<AssistantCard card={base({ kind: "rules_change", payload: { changes: [], rulesHash: hash, rulesScope: scope } })} />);
      await settle();
      expect(buttons()).toEqual(["Approve change", "Revert", "Open in Rules"]);
      await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "Approve change")!);
      expect(posts).toEqual([{ url: "/api/org/rules/layer/decision", body: { kind: "self", id: "agent-1", action: "approve", hash } }]);
    });

    it("shows the whole proposed file when the change cannot be compared line by line, and says so of hidden characters", async () => {
      answer({ waiting: true, changes: null, proposed: "# Rules\n- A⟨U+200B⟩", hiddenCharacters: true });
      view = await mount(<AssistantCard card={base({ kind: "rules_change", payload: { changes: [], rulesHash: hash } })} />);
      await settle();
      expect(view.container.querySelector("[data-rules-proposed]")?.textContent).toBe("# Rules\n- A⟨U+200B⟩");
      expect(view.container.querySelector("[data-rules-hidden-characters]")).not.toBeNull();
      expect(buttons()[0]).toBe("Approve change");
    });

    it("offers no Approve when the whole change cannot be read or is no longer waiting: it opens the screen instead", async () => {
      for (const change of [new Error("offline"), { waiting: false, changes: null, proposed: null, hiddenCharacters: false }]) {
        answer(change);
        view = await mount(<AssistantCard card={base({ kind: "rules_change", payload: { changes: long.slice(0, 40), rulesHash: hash } })} />);
        await settle();
        expect(buttons()).toEqual(["Open in Settings", "Revert"]);
        expect(view.container.querySelector("[data-rules-change-full]")).toBeNull();
        expect(view.container.querySelector("[data-rules-incomplete]")?.textContent).toContain(change instanceof Error ? "offline" : "no longer waiting");
        await view.unmount();
        view = null;
        for (const s of spies.splice(1)) s.mockRestore();
      }
    });

    it("reads nothing once the card was answered", async () => {
      answer({ waiting: true, changes: long, proposed: null, hiddenCharacters: false });
      view = await mount(<AssistantCard card={base({ kind: "rules_change", status: "answered", payload: { changes: long.slice(0, 40), rulesHash: hash } })} />);
      await settle();
      expect(gets).toEqual([]);
    });
  });

  it("draws every other kind with its own controls, 26 px tall on a phone like the chip row", async () => {
    for (const card of [
      base({ kind: "done" }), base({ kind: "failed", payload: { detected: true } }), base({ kind: "urgent" }),
      base({ kind: "budget", projectName: null, body: "Paused." }),
      base({ kind: "rules_change", payload: { added: ["Never deploy on Friday."], rulesHash: "h" } }),
    ]) {
      view = await mount(<AssistantCard card={card} />);
      const all = [...view.container.querySelectorAll("button")];
      expect(all.length).toBeGreaterThan(0);
      for (const b of all) expect(b.className).toContain("h-[26px]");
      await view.unmount();
      view = null;
    }
    view = await mount(<AssistantCard card={base({
      kind: "digest", projectName: null, projectKey: null, sessionId: null, title: "Morning digest · 3 projects, 2 items",
      provenance: "Put together by PPM; each item was written by that project's manager AI",
      payload: { date: "2026-11-10", projects: [
        { name: "nxsys", state: "answered", items: ["OK the <b>Slack</b> draft", "Release 2.14"] },
        { name: "ppm", state: "answered", items: [] },
        { name: "pex", state: "no_answer", items: [] },
      ] },
    })} />);
    // Folded to one line until opened.
    expect(view.container.querySelector("[data-digest-fold]")?.getAttribute("data-digest-fold")).toBe("closed");
    expect(view.container.textContent).toContain("Morning digest · 3 projects, 2 items");
    expect(view.container.querySelectorAll("[data-digest-project]")).toHaveLength(0);
    await click(view.container.querySelector("[data-digest-fold] button")!);
    const text = view.container.textContent ?? "";
    expect(text).toContain("Morning digest");
    expect(text).toContain("3 projects, 2 items");
    expect(text).toContain("Put together by PPM");
    const sections = [...view.container.querySelectorAll("[data-digest-project]")].map((s) => s.getAttribute("data-digest-project"));
    expect(sections).toEqual(["nxsys", "ppm", "pex"]);
    expect(view.container.querySelectorAll("[data-digest-project='nxsys'] li")).toHaveLength(2);
    expect(view.container.querySelector("[data-digest-project='nxsys'] b")).toBeNull();
    expect(view.container.querySelector("[data-digest-project='ppm']")?.textContent).toContain("Nothing new");
    expect(view.container.querySelector("[data-digest-project='pex']")?.textContent).toContain("No answer yet (busy)");
    // Only the fold's own toggle: a digest asks nothing of the user.
    expect(buttons()).toHaveLength(1);
    await view.unmount();
    view = await mount(<AssistantCard card={base({ kind: "rules_note", status: "info", title: "The manager added 1 rule line", payload: { added: ["x"] } })} />);
    expect(view.container.textContent).toContain("Rules updated");
  });
});
