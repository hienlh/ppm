/**
 * ppm/209: under a user's message, Edit and Fork vanished while a turn was running (chat-tab passed
 * `onEdit`/`onFork` only when idle), so the row read "Copy · Copy turn link · Bookmark · Reply" and the
 * person could not tell whether the buttons existed. They are now drawn dimmed and inert while the turn
 * runs ("Available when the turn ends") and light up when it ends.
 *
 * Mounted through `MessageRows`, which already knows `isStreaming` and is where the lock is decided;
 * `chat-tab.tsx` must hand it the handlers unconditionally, which a source test pins because a
 * 1,900-line component is not mounted here.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { installDom, installGlobal, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { act } = await import("react");
const { MessageRows } = await import("../../src/web/components/chat/message-rows.tsx");
const { useSessionTurnsStore } = await import("../../src/web/stores/session-turns-store.ts");
const { useTurnBindingStore } = await import("../../src/web/stores/turn-binding-store.ts");
type ChatMessage = import("../../src/types/chat.ts").ChatMessage;

const TS = "2026-12-17T08:00:00.000Z";
const LOCKED_TITLE = "Available when the turn ends";

const userMsg = (id: string, content: string, extra: Partial<ChatMessage> = {}): ChatMessage =>
  ({ id, role: "user", content, timestamp: TS, ...extra });
const assistantMsg = (id: string, content: string): ChatMessage =>
  ({ id, role: "assistant", content, timestamp: TS });

const settle = (ms = 20) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

let view: Mounted | null = null;
let forked: [string, string | undefined][] = [];
let edited: [string, string | undefined, string | undefined][] = [];
const realWidth = window.innerWidth;

beforeEach(() => {
  forked = [];
  edited = [];
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: {} }), { headers: { "Content-Type": "application/json" } }));
});

afterEach(async () => {
  await view?.unmount();
  view = null;
  Object.defineProperty(window, "innerWidth", { value: realWidth, configurable: true });
  useSessionTurnsStore.setState({ bySession: {} });
  useTurnBindingStore.setState({ bindings: {}, uuidBindings: {} });
});

function rowsFor(rows: ChatMessage[], isStreaming: boolean) {
  return (
    <MessageRows
      rows={rows}
      userOrdinals={rows.map((m) => (m.role === "user" ? 1 : 0))}
      userOrdinalOffset={0}
      isStreaming={isStreaming}
      projectName="demo"
      sessionId="s-209"
      providerId="claude"
      historyPredecessorId={null}
      onReply={() => {}}
      onFork={(content, id) => { forked.push([content, id]); }}
      onEdit={(content, id, own) => { edited.push([content, id, own]); }}
    />
  );
}

async function render(rows: ChatMessage[], isStreaming: boolean) {
  view = await mount(rowsFor(rows, isStreaming));
  await settle();
  return view.container;
}

const rowOf = (c: HTMLElement, id: string) => c.querySelector<HTMLElement>(`[data-msg-id="${id}"]`)!;
const buttonIn = (c: HTMLElement, id: string, label: "Edit" | "Fork") =>
  rowOf(c, id).querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
const isInert = (b: HTMLButtonElement) => b.disabled || b.getAttribute("aria-disabled") === "true";

const TWO_MESSAGES = [
  userMsg("u1", "em giao cho session cũ làm"),
  userMsg("u2", "em ko làm"),
];

describe("Edit and Fork under a user message", () => {
  it("are live while the chat is idle and hand the message to their handlers", async () => {
    const c = await render([userMsg("u1", "hello"), assistantMsg("a1", "hi")], false);
    const edit = buttonIn(c, "u1", "Edit")!;
    const fork = buttonIn(c, "u1", "Fork")!;
    expect(edit).not.toBeNull();
    expect(fork).not.toBeNull();
    expect(isInert(edit)).toBe(false);
    expect(isInert(fork)).toBe(false);
    expect(edit.title).toBe("Edit this message (continue in the same tab)");
    expect(fork.title).toBe("Retry from this message (fork into a new tab)");
    await click(edit);
    await click(fork);
    expect(edited).toEqual([["hello", undefined, "u1"]]);
    expect(forked).toEqual([["hello", undefined]]);
  });

  it("are drawn dimmed, with the reason as their title, under every user message while a turn runs", async () => {
    const c = await render(TWO_MESSAGES, true);
    for (const id of ["u1", "u2"]) {
      for (const label of ["Edit", "Fork"] as const) {
        const b = buttonIn(c, id, label);
        expect(b).not.toBeNull();
        expect(isInert(b!)).toBe(true);
        expect(b!.title).toBe(LOCKED_TITLE);
        expect(b!.className).toMatch(/opacity-\d+/);
        expect(b!.className).toContain("cursor-not-allowed");
      }
    }
  });

  it("do not call their handlers when pressed while a turn runs", async () => {
    const c = await render(TWO_MESSAGES, true);
    await click(buttonIn(c, "u1", "Edit"));
    await click(buttonIn(c, "u2", "Fork"));
    await click(buttonIn(c, "u2", "Edit"));
    expect(edited).toEqual([]);
    expect(forked).toEqual([]);
  });

  it("light up again, with their own titles and handlers, when the turn ends", async () => {
    const c = await render(TWO_MESSAGES, true);
    expect(isInert(buttonIn(c, "u2", "Edit")!)).toBe(true);

    await view!.rerender(rowsFor(TWO_MESSAGES, false));
    await settle();

    const edit = buttonIn(c, "u2", "Edit")!;
    const fork = buttonIn(c, "u2", "Fork")!;
    expect(isInert(edit)).toBe(false);
    expect(isInert(fork)).toBe(false);
    expect(edit.title).toBe("Edit this message (continue in the same tab)");
    expect(edit.className).not.toMatch(/opacity-\d+/);
    await click(edit);
    await click(fork);
    expect(edited).toEqual([["em ko làm", "u1", "u2"]]);
    expect(forked).toEqual([["em ko làm", "u1"]]);
  });

  it("are not offered at all on a message that is not a prompt the person sent, running or not", async () => {
    const summary = userMsg("u1", "This session is being continued from a previous conversation…", { compaction: { trigger: "auto" } } as Partial<ChatMessage>);
    for (const streaming of [false, true]) {
      const c = await render([summary], streaming);
      expect(buttonIn(c, "u1", "Edit")).toBeNull();
      expect(buttonIn(c, "u1", "Fork")).toBeNull();
      await view!.unmount();
      view = null;
    }
  });

  it("keep the row wrapping on a 390px phone, with no fixed width on the dimmed buttons", async () => {
    Object.defineProperty(window, "innerWidth", { value: 390, configurable: true });
    const c = await render(TWO_MESSAGES, true);
    const edit = buttonIn(c, "u1", "Edit")!;
    const row = edit.parentElement!;
    // jsdom-style DOMs have no layout, so the guard is on what lets the row overflow: it must wrap,
    // and no button may pin a width or refuse to wrap its label. Real geometry is the e2e's job.
    expect(row.className).toContain("flex-wrap");
    for (const label of ["Edit", "Fork"] as const) {
      const cls = buttonIn(c, "u1", label)!.className;
      expect(cls).not.toMatch(/(^|\s)(min-|max-)?w-\S+/);
      expect(cls).not.toContain("whitespace-nowrap");
    }
    // Every button of the row is a direct child of the one wrapping row.
    expect(buttonIn(c, "u1", "Fork")!.parentElement).toBe(row);
  });
});

describe("chat-tab", () => {
  it("hands MessageList its Edit and Fork handlers whether or not a turn runs", () => {
    const src = readFileSync(new URL("../../src/web/components/chat/chat-tab.tsx", import.meta.url), "utf8");
    expect(src).not.toMatch(/onFork=\{!isStreaming/);
    expect(src).not.toMatch(/onEdit=\{!isStreaming/);
    expect(src).toMatch(/onFork=\{handleFork\}/);
    expect(src).toMatch(/onEdit=\{handleEdit\}/);
  });
});
