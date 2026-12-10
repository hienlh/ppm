/**
 * A manager's report card shows the chat doing its work as one row with "Open chat": the chat
 * working on the card's task, or the chat the report named; a card that names neither has no row.
 * The button opens that chat the way every card opens one (`openManagerChat`), under its provider.
 */
import { afterAll, afterEach, describe, expect, it, mock } from "bun:test";
import { click, mount, uninstallDom, type Mounted } from "../../helpers/react-dom.tsx";
import type { CardOpenChat } from "../../../src/shared/assistant-cards";

// `mock.module` is process-wide: the real module spread under the override, and the override
// records only while this file runs, handing every other file's call to the real function.
const opened: unknown[] = [];
let recording = true;
afterAll(() => { recording = false; uninstallDom(); });
const real = await import("../../../src/web/components/assistant/open-manager-chat");
const realOpen = real.openManagerChat;
mock.module("../../../src/web/components/assistant/open-manager-chat", () => ({
  ...real,
  openManagerChat: (target: Parameters<typeof realOpen>[0]) => {
    if (!recording) return realOpen(target);
    opened.push(target);
    return Promise.resolve();
  },
}));
const { CardWorkingChat, workingChatCaption } = await import("../../../src/web/components/assistant/cards/card-working-chat");
const { AssistantBackBar } = await import("../../../src/web/components/assistant/assistant-back-button");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; opened.length = 0; });

const taskChat: CardOpenChat = { sessionId: "s-work", providerId: "codex", title: "Fix the login", via: "task", taskRef: "ppm/12" };
const namedChat: CardOpenChat = { sessionId: "s-named", providerId: "claude", title: "Review PR 12", via: "chat" };

describe("CardWorkingChat", () => {
  it("names the chat working on the card's task and opens it under its own provider", async () => {
    view = await mount(<CardWorkingChat card={{ projectName: "ppm", openChat: taskChat }} />);
    const row = document.querySelector('[data-card-working-chat="s-work"]');
    expect(row?.textContent).toBe("Working on ppm/12Fix the loginOpen chat");
    await click(row!.querySelector("[data-card-open-working-chat]"));
    expect(opened).toEqual([{ projectName: "ppm", sessionId: "s-work", chat: { title: "Fix the login", providerId: "codex" } }]);
  });

  it("names the chat the report is about", async () => {
    view = await mount(<CardWorkingChat card={{ projectName: "ppm", openChat: namedChat }} />);
    expect(document.querySelector('[data-card-working-chat="s-named"]')?.getAttribute("data-via")).toBe("chat");
    expect(workingChatCaption(namedChat)).toBe("About");
    await click(document.querySelector("[data-card-open-working-chat]"));
    expect(opened).toEqual([{ projectName: "ppm", sessionId: "s-named", chat: { title: "Review PR 12", providerId: "claude" } }]);
  });

  it("draws nothing for a card with no chat, or with no project to open it in", async () => {
    view = await mount(<div><CardWorkingChat card={{ projectName: "ppm" }} /><CardWorkingChat card={{ projectName: null, openChat: taskChat }} /></div>);
    expect(document.querySelector("[data-card-working-chat]")).toBeNull();
  });

  it("is a 28px text button (26px on a phone), with no 44px minimum", async () => {
    view = await mount(<CardWorkingChat card={{ projectName: "ppm", openChat: taskChat }} />);
    const cls = document.querySelector("[data-card-open-working-chat]")?.className ?? "";
    expect(cls).toContain("h-7");
    expect(cls).toContain("max-md:h-[26px]");
    expect(cls).not.toMatch(/min-h-11|h-11/);
  });
});

describe("the back bar of a chat a phone opened from a card", () => {
  const returnTo = { kind: "assistant", project: null };
  it("names the chat a card opened, and the manager chat as the manager", async () => {
    view = await mount(<AssistantBackBar tabId="t1" metadata={{ projectName: "ppm", returnTo, returnTitle: "Fix the login" }} />);
    expect(document.querySelector("[data-assistant-back-title]")?.textContent).toBe("Fix the login");
    await view.unmount();
    view = await mount(<AssistantBackBar tabId="t2" metadata={{ projectName: "ppm", returnTo }} />);
    expect(document.querySelector("[data-assistant-back-title]")?.textContent).toBe("ppm · Manager");
  });
});
