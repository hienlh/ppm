/**
 * A new tab's composer prefilled from its saved draft, whose first send fails, gets its text
 * back once (ppm/45). The loaded draft used to stay in `useDraft` after Enter, so when the
 * failure ended `firstSendPending` the composer's `initialValue` came back as that draft and
 * refilled the emptied input — and the restore was then appended to it: the message twice,
 * saved twice as the draft, or the old draft ahead of what had been edited and sent.
 */
import { afterAll, afterEach, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ChatTab } = await import("../../src/web/components/chat/chat-tab");
const { api } = await import("../../src/web/lib/api-client");
const { WsClient } = await import("../../src/web/lib/ws-client");
let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const spy of spies.splice(0)) spy.mockRestore();
  sessionStorage.clear();
});

const SAVED = "the saved draft";
const FILE = { name: "a.txt", path: "/tmp/uploads/a.txt" };
const setValue = (textarea: HTMLTextAreaElement, value: string) => {
  Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!.call(textarea, value);
  textarea.dispatchEvent(new Event("input", { bubbles: true }));
};
const realSetTimeout = globalThis.setTimeout;
const wait = (ms: number) => act(async () => { await new Promise((resolve) => realSetTimeout(resolve, ms)); });

type Failure = "reject" | "stall" | "no-ws";
type Case = "unedited" | "edited" | "typed while waiting";

/** Mounts a new tab whose saved draft is `draft`, and fails its first send the way `failure` says. */
async function prefilledTab(draft: { content: string; attachments?: typeof FILE[]; voice?: unknown }) {
  spies.push(spyOn(api, "get").mockImplementation(async (path: string) => {
    if (path.includes("/drafts/")) {
      return { content: draft.content, attachments: JSON.stringify(draft.attachments ?? []), voice: draft.voice ?? null, updatedAt: "T" };
    }
    if (path.includes("/settings/ai")) return { providers: {} };
    if (path.includes("/usage")) return null;
    if (path.includes("/messages")) return { messages: [], versionMap: {} };
    return [];
  }));
  let expireConnection!: () => void;
  spies.push(spyOn(globalThis, "setTimeout").mockImplementation(((callback: () => void, delay: number, ...args: unknown[]) => {
    if (delay === 45_000) expireConnection = callback;
    return realSetTimeout(callback, delay, ...args);
  }) as typeof setTimeout));
  spies.push(spyOn(WsClient.prototype, "connect").mockImplementation(() => {}));
  spies.push(spyOn(WsClient.prototype, "onMessage").mockImplementation(() => () => {}));
  spies.push(spyOn(WsClient.prototype, "send").mockImplementation(() => {}));
  let rejectCreate!: (error: Error) => void;
  let resolveCreate!: (value: unknown) => void;
  spies.push(spyOn(api, "post").mockImplementation(() => new Promise((resolve, reject) => { resolveCreate = resolve; rejectCreate = reject; })));
  const put = spyOn(api, "put").mockResolvedValue({});
  spies.push(put, spyOn(api, "del").mockResolvedValue(undefined), spyOn(console, "error").mockImplementation(() => {}));

  view = await mount(<ChatTab metadata={{ projectName: "test", permissionMode: "bypassPermissions" }} />);
  await wait(20);
  const textarea = view.container.querySelector("textarea")!;
  const fail = async (failure: Failure) => {
    if (failure === "reject") await act(async () => { rejectCreate(new TypeError("Failed to fetch")); });
    // What the create call's `AbortSignal.timeout` rejects with once the server never answers.
    else if (failure === "stall") await act(async () => { rejectCreate(new DOMException("signal timed out", "TimeoutError")); });
    else {
      await act(async () => { resolveCreate({ id: "first-session", providerId: "claude" }); });
      await act(async () => { expireConnection(); });
    }
  };
  /** The content of every draft PUT, after the 1 s debounce has run. */
  const savedDrafts = async () => {
    await wait(1_100);
    return put.mock.calls.filter(([path]) => String(path).includes("/chat/drafts/")).map(([, body]) => (body as { content: string }).content);
  };
  const chips = () => Array.from(view!.container.querySelectorAll('[aria-label^="Remove"]')).map((el) => el.getAttribute("aria-label"));
  return { textarea, fail, savedDrafts, chips };
}

for (const failure of ["reject", "stall", "no-ws"] as const) {
  for (const kind of ["unedited", "edited", "typed while waiting"] as const satisfies readonly Case[]) {
    it(`${failure}: a prefilled first send, ${kind}, comes back once`, async () => {
      const { textarea, fail, savedDrafts } = await prefilledTab({ content: SAVED });
      expect(textarea.value).toBe(SAVED);

      const sent = kind === "edited" ? "what was edited" : SAVED;
      await act(async () => {
        if (kind === "edited") setValue(textarea, sent);
        textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      });
      expect(textarea.value).toBe("");
      const typed = "typed while it was sending";
      if (kind === "typed while waiting") await act(async () => { setValue(textarea, typed); });

      await fail(failure);
      // The message once; anything typed since stays ahead of it, as before.
      const expected = kind === "typed while waiting" ? `${typed}\n\n${sent}` : sent;
      expect(textarea.value).toBe(expected);
      // And the draft saved again is that value — not the old draft, not the message twice.
      expect((await savedDrafts()).at(-1)).toBe(expected);
    });
  }
}

it("a prefilled draft's file and voice come back as the message's text, with no chip added again", async () => {
  const voice = { path: "/tmp/uploads/v.webm", durationSec: 3, transcript: { text: "spoken words", shown: "spoken words", cleaned: false, transcribeMs: 1, cleanupMs: 0 } };
  const { textarea, fail, savedDrafts, chips } = await prefilledTab({ content: SAVED, attachments: [FILE], voice });
  expect(chips()).toEqual(expect.arrayContaining([`Remove ${FILE.name}`, "Remove voice message"]));
  const before = chips();

  await act(async () => { textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
  expect(textarea.value).toBe("");
  await fail("reject");

  // The file goes back as its marker and the voice as its transcript, inside the message
  // (restoreUnsentMessage's contract), once.
  const restored = `[Attached file: ${FILE.path}]\n\n${SAVED}\n\nspoken words`;
  expect(textarea.value).toBe(restored);
  // Neither the draft's file chip nor its voice chip is put back on top of that.
  expect(chips().filter((chip) => before.includes(chip!))).toEqual([]);
  expect((await savedDrafts()).at(-1)).toBe(restored);
});
