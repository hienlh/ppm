/**
 * Bookmark button on the AI answer's action bar (ppm/181): same turn, shared marked state, and
 * same prompt-derived label as the user-message button, shown only on the last assistant message
 * of each turn for Claude and Codex sessions.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { act } = await import("react");
const { MessageRows, turnBookmarkOwners } = await import("../../src/web/components/chat/message-rows.tsx");
const { useSessionBookmarks } = await import("../../src/web/stores/session-bookmarks-store.ts");
const { useTurnBindingStore } = await import("../../src/web/stores/turn-binding-store.ts");
type ChatMessage = import("../../src/types/chat.ts").ChatMessage;
type SessionBookmark = import("../../src/shared/session-bookmarks.ts").SessionBookmark;

const TS = "2026-12-16T07:00:00.000Z";

function userMsg(id: string, content: string, extra: Partial<ChatMessage> = {}): ChatMessage {
  return { id, role: "user", content, timestamp: TS, ...extra };
}

function assistantMsg(id: string, content: string, extra: Partial<ChatMessage> = {}): ChatMessage {
  return { id, role: "assistant", content, timestamp: TS, ...extra };
}

function systemMsg(id: string, content: string, extra: Partial<ChatMessage> = {}): ChatMessage {
  return { id, role: "system", content, timestamp: TS, ...extra };
}

describe("turnBookmarkOwners", () => {
  afterEach(() => {
    useTurnBindingStore.setState({ bindings: {} });
  });

  it("maps only the last assistant message of each multi-block turn to its opening prompt", () => {
    const u1 = userMsg("u1", "First prompt", { turnId: "turn-0001", turnN: 1 });
    const a1 = assistantMsg("a1", "Step 1", { turnId: "turn-0001", turnN: 1 });
    const a2 = assistantMsg("a2", "Final answer 1", { turnId: "turn-0001", turnN: 1 });
    const u2 = userMsg("u2", "Second prompt", { turnId: "turn-0002", turnN: 2 });
    const a3 = assistantMsg("a3", "Final answer 2", { turnId: "turn-0002", turnN: 2 });

    const owners = turnBookmarkOwners([u1, a1, a2, u2, a3]);
    expect([...owners.entries()]).toEqual([
      [2, u1],
      [4, u2],
    ]);
  });

  it("keeps one entry on the turn's last assistant across mid-turn non-prompt records and system notices", () => {
    const u1 = userMsg("u1", "Run the build", { turnId: "turn-0001", turnN: 1 });
    const a1 = assistantMsg("a1", "Starting...", { turnId: "turn-0001", turnN: 1 });
    const notif = userMsg("u-sys", "<task-notification><status>completed</status></task-notification>", { notPrompt: true, turnId: "turn-0001", turnN: 1 });
    const compact = systemMsg("sys-1", "Context compacted here", { synthetic: true });
    const a2 = assistantMsg("a2", "All done", { turnId: "turn-0001", turnN: 1 });

    const owners = turnBookmarkOwners([u1, a1, notif, compact, a2]);
    expect([...owners.entries()]).toEqual([[4, u1]]);
  });

  it("keeps a steered Codex user message inside the opening turn", () => {
    const u1 = userMsg("u1", "Fix login", { turnId: "turn-codex-1", turnN: 1 });
    const a1 = assistantMsg("a1", "Looking at login...", { turnId: "turn-codex-1", turnN: 1 });
    const steered = userMsg("u2", "Also check signup", { turnId: "turn-codex-1", turnN: 1 });
    const a2 = assistantMsg("a2", "Fixed both", { turnId: "turn-codex-1", turnN: 1 });

    const owners = turnBookmarkOwners([u1, a1, steered, a2]);
    expect([...owners.entries()]).toEqual([[3, u1]]);
  });

  it("handles steered live Codex messages via bound clientIds", () => {
    useTurnBindingStore.getState().bind("c1", "turn-live-codex");
    useTurnBindingStore.getState().bind("c2", "turn-live-codex");
    const u1 = userMsg("u1", "Opening live prompt", { clientId: "c1" });
    const a1 = assistantMsg("final-1", "Mid-turn answer");
    const u2 = userMsg("u2", "Steered live prompt", { clientId: "c2" });
    const a2 = assistantMsg("final-2", "Final answer");

    const owners = turnBookmarkOwners([u1, a1, u2, a2]);
    expect([...owners.entries()]).toEqual([[3, u1]]);
  });

  it("creates a promptless slot when a slice opens mid-turn on stamped assistant messages", () => {
    const a1 = assistantMsg("a1", "Part 1", { turnId: "turn-0005", turnN: 5 });
    const a2 = assistantMsg("a2", "Part 2", { turnId: "turn-0005", turnN: 5 });
    const u6 = userMsg("u6", "Next question", { turnId: "turn-0006", turnN: 6 });
    const a3 = assistantMsg("a3", "Next answer", { turnId: "turn-0006", turnN: 6 });

    const owners = turnBookmarkOwners([a1, a2, u6, a3]);
    expect([...owners.entries()]).toEqual([
      [1, null],
      [3, u6],
    ]);
  });

  it("never borrows the previous turn's prompt when an assistant carries a different turnId", () => {
    const u1 = userMsg("u1", "Earlier prompt", { turnId: "turn-0001", turnN: 1 });
    const a2 = assistantMsg("a2", "Orphan answer for turn 2", { turnId: "turn-0002", turnN: 2 });

    const owners = turnBookmarkOwners([u1, a2]);
    expect([...owners.entries()]).toEqual([[1, null]]);
  });

  it("ignores orphan and synthetic assistant messages with no prompt or turnId", () => {
    const sys = systemMsg("sys", "Error");
    const orphan = assistantMsg("a0", "Stray answer");
    const u1 = userMsg("u1", "Real prompt", { turnId: "turn-0001", turnN: 1 });
    const a1 = assistantMsg("a1", "Real answer", { turnId: "turn-0001", turnN: 1 });
    const synth = assistantMsg("a-synth", "Compaction replay", { synthetic: true });

    const owners = turnBookmarkOwners([sys, orphan, u1, a1, synth]);
    expect([...owners.entries()]).toEqual([[3, u1]]);
  });

  it("attaches to the latest prompt after an unanswered prompt", () => {
    const u1 = userMsg("u1", "Aborted prompt", { turnId: "turn-0001", turnN: 1 });
    const u2 = userMsg("u2", "Answered prompt", { turnId: "turn-0002", turnN: 2 });
    const a2 = assistantMsg("a2", "Answer", { turnId: "turn-0002", turnN: 2 });

    const owners = turnBookmarkOwners([u1, u2, a2]);
    expect([...owners.entries()]).toEqual([[2, u2]]);
  });
});

interface FakeApiState {
  bookmarks: Map<string, SessionBookmark[]>;
  requests: Array<{ method: string; url: string; body?: Record<string, unknown> }>;
  resolveUuid: Record<string, string>;
}

let apiState: FakeApiState;
let view: Mounted | null = null;
let sessionSeq = 0;

function nextSession(prefix = "sess"): string {
  return `${prefix}-${++sessionSeq}`;
}

function rowEl(root: ParentNode, msgId: string): HTMLElement {
  const el = root.querySelector<HTMLElement>(`[data-msg-id="${msgId}"]`);
  if (!el) throw new Error(`Row ${msgId} not found`);
  return el;
}

function bookmarkButtonIn(root: ParentNode, msgId: string): HTMLButtonElement | null {
  const row = rowEl(root, msgId);
  return [...row.querySelectorAll<HTMLButtonElement>("button")]
    .find((b) => b.getAttribute("aria-label") === "Bookmark" || b.getAttribute("aria-label") === "Bookmarked")
    ?? null;
}

const settle = (ms = 20) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

beforeEach(() => {
  apiState = {
    bookmarks: new Map(),
    requests: [],
    resolveUuid: {},
  };
  useSessionBookmarks.setState({ lists: {} });
  useTurnBindingStore.setState({ bindings: {} });

  installGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
    const method = (init?.method ?? "GET").toUpperCase();
    const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : undefined;
    apiState.requests.push({ method, url, body });

    const bmMatch = url.match(/\/chat\/sessions\/([^/]+)\/bookmarks(?:\/([^/?]+))?/);
    if (bmMatch) {
      const sid = decodeURIComponent(bmMatch[1]!);
      const turnId = bmMatch[2] ? decodeURIComponent(bmMatch[2]) : undefined;
      const list = apiState.bookmarks.get(sid) ?? [];
      if (method === "GET") {
        return new Response(JSON.stringify({ ok: true, data: list }), { headers: { "Content-Type": "application/json" } });
      }
      if (method === "PUT" && turnId) {
        const entry: SessionBookmark = {
          turnId,
          ...(typeof body?.turnN === "number" ? { turnN: body.turnN } : {}),
          label: String(body?.label ?? ""),
          createdAt: TS,
        };
        const next = [...list.filter((b) => b.turnId !== turnId), entry]
          .sort((a, b) => (a.turnN ?? Infinity) - (b.turnN ?? Infinity));
        apiState.bookmarks.set(sid, next);
        return new Response(JSON.stringify({ ok: true, data: next }), { headers: { "Content-Type": "application/json" } });
      }
      if (method === "DELETE" && turnId) {
        const next = list.filter((b) => b.turnId !== turnId);
        apiState.bookmarks.set(sid, next);
        return new Response(JSON.stringify({ ok: true, data: next }), { headers: { "Content-Type": "application/json" } });
      }
    }

    const resolveMatch = url.match(/\/turns\?.*resolve=([^&]+)/);
    if (resolveMatch && method === "GET") {
      const uuid = decodeURIComponent(resolveMatch[1]!);
      const turnId = apiState.resolveUuid[uuid];
      return new Response(
        JSON.stringify({ ok: true, data: { resolved: turnId ? { turnId } : null } }),
        { headers: { "Content-Type": "application/json" } },
      );
    }

    return new Response(JSON.stringify({ ok: true, data: {} }), { headers: { "Content-Type": "application/json" } });
  });
});

afterEach(async () => {
  await view?.unmount();
  view = null;
  await settle(10);
  useSessionBookmarks.setState({ lists: {} });
  useTurnBindingStore.setState({ bindings: {} });
});

async function renderRows(rows: ChatMessage[], opts: {
  projectName?: string;
  sessionId?: string;
  providerId?: string;
  isStreaming?: boolean;
} = {}) {
  const {
    projectName = "demo",
    sessionId = nextSession(),
    providerId = "claude",
    isStreaming = false,
  } = opts;
  const userOrdinals = rows.map((m) => (m.role === "user" ? 1 : 0));
  view = await mount(
    <MessageRows
      rows={rows}
      userOrdinals={userOrdinals}
      userOrdinalOffset={0}
      isStreaming={isStreaming}
      projectName={projectName}
      sessionId={sessionId}
      providerId={providerId}
      historyPredecessorId={null}
      onReply={() => {}}
    />,
  );
  await settle();
  return { container: view.container, sessionId };
}

describe("<MessageRows> AI-answer Bookmark button", () => {
  it("renders only on the last assistant message of a turn and shares state with the user button", async () => {
    const rows = [
      userMsg("u1", "Explain React memo\nwith an example", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a1", "Intermediate step", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a2", "Here is the final explanation.", { turnId: "turn-0001", turnN: 1 }),
    ];
    const { container } = await renderRows(rows, { providerId: "claude" });

    // Intermediate assistant block has no Bookmark button; last assistant block has one.
    expect(bookmarkButtonIn(container, "a1")).toBeNull();
    const userBtn = bookmarkButtonIn(container, "u1");
    const aiBtn = bookmarkButtonIn(container, "a2");
    expect(userBtn).not.toBeNull();
    expect(aiBtn).not.toBeNull();

    // Same tooltip and initial label as the user-side button.
    expect(aiBtn!.title).toBe(userBtn!.title);
    expect(aiBtn!.getAttribute("aria-label")).toBe("Bookmark");
    expect(userBtn!.getAttribute("aria-label")).toBe("Bookmark");

    // Bookmark from the AI action bar -> user button also shows Bookmarked, label = prompt's first line.
    await click(aiBtn);
    await settle();

    expect(bookmarkButtonIn(container, "a2")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "a2")!.title).toBe("Remove this turn's bookmark");
    expect(bookmarkButtonIn(container, "u1")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "u1")!.title).toBe("Remove this turn's bookmark");

    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-0001");
    expect(putReq?.body).toEqual({ turnN: 1, label: "Explain React memo" });

    // Toggle off from the user button -> both buttons revert to unmarked.
    await click(bookmarkButtonIn(container, "u1"));
    await settle();

    expect(bookmarkButtonIn(container, "u1")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(bookmarkButtonIn(container, "a2")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(apiState.requests.some((r) => r.method === "DELETE" && r.url.includes("/bookmarks/turn-0001"))).toBe(true);

    // Reverse direction: bookmark from user bar, toggle off from AI bar.
    await click(bookmarkButtonIn(container, "u1"));
    await settle();
    expect(bookmarkButtonIn(container, "a2")!.getAttribute("aria-label")).toBe("Bookmarked");

    await click(bookmarkButtonIn(container, "a2"));
    await settle();
    expect(bookmarkButtonIn(container, "u1")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(bookmarkButtonIn(container, "a2")!.getAttribute("aria-label")).toBe("Bookmark");
  });

  it("works for Codex chats and places one button on a steered turn's final answer using the opening prompt", async () => {
    const rows = [
      userMsg("u1", "Fix login flow", { turnId: "turn-codex-01", turnN: 2 }),
      assistantMsg("a1", "Checking login...", { turnId: "turn-codex-01", turnN: 2 }),
      userMsg("u2", "And check logout too", { turnId: "turn-codex-01", turnN: 2 }),
      assistantMsg("a2", "Fixed both login and logout.", { turnId: "turn-codex-01", turnN: 2 }),
    ];
    const { container } = await renderRows(rows, { providerId: "codex" });

    expect(bookmarkButtonIn(container, "a1")).toBeNull();
    const aiBtn = bookmarkButtonIn(container, "a2");
    expect(aiBtn).not.toBeNull();

    await click(aiBtn);
    await settle();

    expect(bookmarkButtonIn(container, "u1")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "a2")!.getAttribute("aria-label")).toBe("Bookmarked");
    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-codex-01");
    expect(putReq?.body).toEqual({ turnN: 2, label: "Fix login flow" });
  });

  it("places only one Bookmark button when a turn is split by a non-prompt user record", async () => {
    const rows = [
      userMsg("u1", "Run tests", { turnId: "turn-split-1", turnN: 1 }),
      assistantMsg("a1", "Launching tests...", { turnId: "turn-split-1", turnN: 1 }),
      userMsg("u-notif", "<task-notification><status>completed</status></task-notification>", { notPrompt: true, turnId: "turn-split-1", turnN: 1 }),
      assistantMsg("a2", "All tests passed.", { turnId: "turn-split-1", turnN: 1 }),
    ];
    const { container } = await renderRows(rows);

    expect(bookmarkButtonIn(container, "a1")).toBeNull();
    expect(bookmarkButtonIn(container, "a2")).not.toBeNull();
  });

  it("falls back to the answer's visible text when the turn's user prompt is not in the loaded rows", async () => {
    const rows = [
      assistantMsg("a5", "Answer headline\nMore details below", { turnId: "turn-0005", turnN: 5 }),
    ];
    const { container } = await renderRows(rows);

    const aiBtn = bookmarkButtonIn(container, "a5");
    expect(aiBtn).not.toBeNull();

    await click(aiBtn);
    await settle();

    expect(bookmarkButtonIn(container, "a5")!.getAttribute("aria-label")).toBe("Bookmarked");
    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-0005");
    expect(putReq?.body).toEqual({ turnN: 5, label: "Answer headline" });
  });

  it("never borrows an earlier turn's answer text for a promptless fallback label", async () => {
    const rows = [
      userMsg("u1", "Old prompt", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a1", "Old turn answer", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a2", "New turn answer", { turnId: "turn-0002", turnN: 2 }),
    ];
    const { container } = await renderRows(rows);

    const aiBtn = bookmarkButtonIn(container, "a2");
    expect(aiBtn).not.toBeNull();
    await click(aiBtn);
    await settle();

    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-0002");
    expect(putReq?.body).toEqual({ turnN: 2, label: "New turn answer" });
  });

  it("waits for a live turn's id via clientId binding and marks both buttons once bound", async () => {
    const rows = [
      userMsg("u-live", "Live prompt text", { clientId: "client-live-1" }),
      assistantMsg("final-live", "Live answer text"),
    ];
    const { container } = await renderRows(rows, { providerId: "codex" });

    const aiBtn = bookmarkButtonIn(container, "final-live");
    expect(aiBtn).not.toBeNull();

    await click(aiBtn);
    // Waiting state shows spinning Loader2 and has not written yet.
    expect(aiBtn!.querySelector(".animate-spin")).not.toBeNull();
    expect(apiState.requests.some((r) => r.method === "PUT")).toBe(false);

    // Server delivers turn_started binding client-live-1 -> turn-live-01.
    await act(async () => {
      useTurnBindingStore.getState().bind("client-live-1", "turn-live-01");
      await new Promise((r) => setTimeout(r, 260));
    });
    await settle();

    expect(bookmarkButtonIn(container, "final-live")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "u-live")!.getAttribute("aria-label")).toBe("Bookmarked");
    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-live-01");
    expect(putReq?.body).toEqual({ label: "Live prompt text" });
  });

  it("resolves a live turn via assistant sdkUuid and syncs the user button through the binding store", async () => {
    apiState.resolveUuid["sdk-a-99"] = "turn-uuid-99";
    const rows = [
      userMsg("u-uuid", "Prompt via uuid", { clientId: "client-uuid-99" }),
      assistantMsg("final-uuid", "Answer via uuid", { sdkUuid: "sdk-a-99" }),
    ];
    const { container } = await renderRows(rows, { providerId: "claude" });

    await click(bookmarkButtonIn(container, "final-uuid"));
    await settle();

    expect(bookmarkButtonIn(container, "final-uuid")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "u-uuid")!.getAttribute("aria-label")).toBe("Bookmarked");
    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-uuid-99");
    expect(putReq?.body).toEqual({ label: "Prompt via uuid" });
  });

  it("hides the Bookmark button where the user button is hidden (no session, no project, other provider, streaming, orphan)", async () => {
    const turnRows = [
      userMsg("u1", "Hello", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a1", "Hi there", { turnId: "turn-0001", turnN: 1 }),
    ];

    // No sessionId yet.
    const noSession = await renderRows(turnRows, { sessionId: "" });
    expect(bookmarkButtonIn(noSession.container, "u1")).toBeNull();
    expect(bookmarkButtonIn(noSession.container, "a1")).toBeNull();
    await view!.unmount();
    view = null;

    // No projectName.
    const noProject = await renderRows(turnRows, { projectName: "" });
    expect(bookmarkButtonIn(noProject.container, "u1")).toBeNull();
    expect(bookmarkButtonIn(noProject.container, "a1")).toBeNull();
    await view!.unmount();
    view = null;

    // Provider other than claude/codex.
    const otherProvider = await renderRows(turnRows, { providerId: "antigravity" });
    expect(bookmarkButtonIn(otherProvider.container, "u1")).toBeNull();
    expect(bookmarkButtonIn(otherProvider.container, "a1")).toBeNull();
    await view!.unmount();
    view = null;

    // Streaming assistant message.
    const streamingRows = [
      userMsg("u1", "Hello", { clientId: "c-stream" }),
      assistantMsg("streaming-1", "Typing..."),
    ];
    const streaming = await renderRows(streamingRows, { isStreaming: true });
    expect(bookmarkButtonIn(streaming.container, "streaming-1")).toBeNull();
    await view!.unmount();
    view = null;

    // Orphan assistant message with no prompt and no turnId.
    const orphan = await renderRows([assistantMsg("a-orphan", "Unattached notice")]);
    expect(bookmarkButtonIn(orphan.container, "a-orphan")).toBeNull();
  });
});
