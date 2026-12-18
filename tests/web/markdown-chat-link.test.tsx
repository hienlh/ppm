/**
 * An AI writes a link to another chat as a relative Markdown link,
 * `[chat b7b88951](/project/<name>/chat/<provider>/<id>)` (ppm/226). `MdLink` used to hand every
 * link without an origin to `parseMarkdownFileTarget`, which reads any `/…` path as a file, so a
 * press went to `openFileOrSearch` and no chat opened. It now opens the chat through
 * `openChatSession` — checked before the file reading — and leaves every other link alone.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { MarkdownRenderer } = await import("../../src/web/components/shared/markdown-renderer");
const openChat = await import("../../src/web/lib/open-chat-session");
const { useTabStore } = await import("../../src/web/stores/tab-store");

const ID = "b7b88951-fe1d-41b4-91c3-6bc9cf8577fc";
const BASE = "/project/nxsys-workspace/chat";
let view: Mounted | null = null;
let opened: Array<{ projectName: string; sessionId: string; providerId: string }> = [];
let spy: ReturnType<typeof spyOn> | null = null;

beforeEach(() => {
  opened = [];
  spy = spyOn(openChat, "openChatSession").mockImplementation(async (t) => { opened.push(t); return true; });
});
afterEach(async () => {
  spy?.mockRestore();
  await view?.unmount();
  view = null;
});

/** Press the one link in `markdown`; reports whether the page's own navigation was stopped. */
async function press(markdown: string, props: { card?: boolean; projectName?: string } = { projectName: "nxsys-workspace" }) {
  view = await mount(<MarkdownRenderer content={markdown} {...props} />);
  const a = view.container.querySelector("a");
  expect(a).not.toBeNull();
  const tabsBefore = useTabStore.getState().tabs.length;
  const ev = new (globalThis as any).MouseEvent("click", { bubbles: true, cancelable: true });
  const { act } = await import("react");
  await act(async () => { a!.dispatchEvent(ev); });
  return { prevented: ev.defaultPrevented, tabsBefore, tabsAfter: useTabStore.getState().tabs.length };
}

describe("a relative chat link in Markdown", () => {
  it("opens the chat with its provider and session", async () => {
    const r = await press(`[chat b7b88951](${BASE}/claude/${ID})`);
    expect(opened).toEqual([{ projectName: "nxsys-workspace", providerId: "claude", sessionId: ID }]);
    expect(r.prevented).toBe(true);
    expect(r.tabsAfter).toBe(r.tabsBefore); // not read as a file
  });

  it("opens a chat of another project, and a Codex one", async () => {
    await press(`[x](/project/other%20project/chat/codex/${ID})`);
    expect(opened).toEqual([{ projectName: "other project", providerId: "codex", sessionId: ID }]);
  });

  it("takes a link with no provider as Claude", async () => {
    await press(`[x](${BASE}/${ID})`);
    expect(opened[0]?.providerId).toBe("claude");
  });

  it("opens it in a card's text too", async () => {
    await press(`[x](${BASE}/claude/${ID})`, { card: true });
    expect(opened).toHaveLength(1);
  });
});

describe("what is not a chat link stays as it was", () => {
  const others = [
    `https://ppm.example${BASE}/claude/${ID}`, // has an origin
    `${BASE}/claude/${ID}?turn=t1`,            // a query
    `${BASE}/claude/${ID}#top`,                // a fragment
    `${BASE}/claude/${ID}/extra`,              // a longer path
    "/project/nxsys-workspace/editor/src/main.ts", // another tab type
    "/home/me/notes.md",                       // a file
  ];
  for (const href of others) {
    it(href, async () => {
      view = await mount(<MarkdownRenderer content={`[x](${href})`} projectName="nxsys-workspace" />);
      await click(view.container.querySelector("a"));
      expect(opened).toEqual([]);
    });
  }
});
