/**
 * Bookmark button on the AI answer's action bar (ppm/181): same turn, shared marked state
 * (including session + sdkUuid resolution without clientId), and opening-prompt label as the
 * user-message button, shown only on the last assistant message of each turn for Claude and Codex
 * sessions — and hidden when the turn's prompt is unknown.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { act } = await import("react");
const { MessageRows, turnBookmarkPlan } = await import("../../src/web/components/chat/message-rows.tsx");
const { useSessionBookmarks } = await import("../../src/web/stores/session-bookmarks-store.ts");
const { useSessionTurnsStore } = await import("../../src/web/stores/session-turns-store.ts");
const { useTurnBindingStore } = await import("../../src/web/stores/turn-binding-store.ts");
type ChatMessage = import("../../src/types/chat.ts").ChatMessage;
type SessionBookmark = import("../../src/shared/session-bookmarks.ts").SessionBookmark;
type SessionTurn = import("../../src/lib/session-turns.ts").SessionTurn;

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

function resetStores() {
  useSessionBookmarks.setState({ lists: {} });
  useTurnBindingStore.setState({ bindings: {}, uuidBindings: {} });
  useSessionTurnsStore.setState({ bySession: {} });
}

describe("turnBookmarkPlan", () => {
  afterEach(resetStores);

  it("maps only the last assistant message of each multi-block turn to its opening prompt", () => {
    const u1 = userMsg("u1", "First prompt", { turnId: "turn-0001", turnN: 1 });
    const a1 = assistantMsg("a1", "Step 1", { turnId: "turn-0001", turnN: 1 });
    const a2 = assistantMsg("a2", "Final answer 1", { turnId: "turn-0001", turnN: 1 });
    const u2 = userMsg("u2", "Second prompt", { turnId: "turn-0002", turnN: 2 });
    const a3 = assistantMsg("a3", "Final answer 2", { turnId: "turn-0002", turnN: 2 });

    const plan = turnBookmarkPlan([u1, a1, a2, u2, a3]);
    expect([...plan.assistantTargets.entries()]).toEqual([
      [2, { owner: u1, prompt: "First prompt" }],
      [4, { owner: u2, prompt: "Second prompt" }],
    ]);
    expect([...plan.steeredUserPrompt.entries()]).toEqual([]);
  });

  it("keeps one entry on the turn's last assistant across mid-turn non-prompt records and system notices", () => {
    const u1 = userMsg("u1", "Run the build", { turnId: "turn-0001", turnN: 1 });
    const a1 = assistantMsg("a1", "Starting...", { turnId: "turn-0001", turnN: 1 });
    const notif = userMsg("u-sys", "<task-notification><status>completed</status></task-notification>", { notPrompt: true, turnId: "turn-0001", turnN: 1 });
    const compact = systemMsg("sys-1", "Context compacted here", { synthetic: true });
    const a2 = assistantMsg("a2", "All done", { turnId: "turn-0001", turnN: 1 });

    const plan = turnBookmarkPlan([u1, a1, notif, compact, a2]);
    expect([...plan.assistantTargets.entries()]).toEqual([[4, { owner: u1, prompt: "Run the build" }]]);
  });

  it("keeps a steered Codex user message inside the opening turn and maps its label to the opening prompt", () => {
    const u1 = userMsg("u1", "Fix login", { turnId: "turn-codex-1", turnN: 1 });
    const a1 = assistantMsg("a1", "Looking at login...", { turnId: "turn-codex-1", turnN: 1 });
    const steered = userMsg("u2", "Also check signup", { turnId: "turn-codex-1", turnN: 1 });
    const a2 = assistantMsg("a2", "Fixed both", { turnId: "turn-codex-1", turnN: 1 });

    const plan = turnBookmarkPlan([u1, a1, steered, a2]);
    expect([...plan.assistantTargets.entries()]).toEqual([[3, { owner: u1, prompt: "Fix login" }]]);
    expect([...plan.steeredUserPrompt.entries()]).toEqual([[2, "Fix login"]]);
  });

  it("handles steered live Codex messages via bound clientIds", () => {
    useTurnBindingStore.getState().bind("c1", "turn-live-codex");
    useTurnBindingStore.getState().bind("c2", "turn-live-codex");
    const u1 = userMsg("u1", "Opening live prompt", { clientId: "c1" });
    const a1 = assistantMsg("final-1", "Mid-turn answer");
    const u2 = userMsg("u2", "Steered live prompt", { clientId: "c2" });
    const a2 = assistantMsg("final-2", "Final answer");

    const plan = turnBookmarkPlan([u1, a1, u2, a2]);
    expect([...plan.assistantTargets.entries()]).toEqual([[3, { owner: u1, prompt: "Opening live prompt" }]]);
    expect([...plan.steeredUserPrompt.entries()]).toEqual([[2, "Opening live prompt"]]);
  });

  it("uses turnId prompt lookup for a mid-turn slice and omits the slot when no prompt is known", () => {
    const a1 = assistantMsg("a1", "Part 1", { turnId: "turn-0005", turnN: 5 });
    const a2 = assistantMsg("a2", "Part 2", { turnId: "turn-0005", turnN: 5 });
    const u6 = userMsg("u6", "Next question", { turnId: "turn-0006", turnN: 6 });
    const a3 = assistantMsg("a3", "Next answer", { turnId: "turn-0006", turnN: 6 });

    const withoutPrompt = turnBookmarkPlan([a1, a2, u6, a3]);
    expect([...withoutPrompt.assistantTargets.entries()]).toEqual([
      [3, { owner: u6, prompt: "Next question" }],
    ]);

    const withPrompt = turnBookmarkPlan([a1, a2, u6, a3], {
      knownPromptsByTurnId: new Map([["turn-0005", "Prompt for turn 5"]]),
    });
    expect([...withPrompt.assistantTargets.entries()]).toEqual([
      [1, { owner: null, prompt: "Prompt for turn 5" }],
      [3, { owner: u6, prompt: "Next question" }],
    ]);
  });

  it("never borrows the previous turn's prompt when an assistant carries a different turnId", () => {
    const u1 = userMsg("u1", "Earlier prompt", { turnId: "turn-0001", turnN: 1 });
    const a2 = assistantMsg("a2", "Orphan answer for turn 2", { turnId: "turn-0002", turnN: 2 });

    expect([...turnBookmarkPlan([u1, a2]).assistantTargets.entries()]).toEqual([]);
    expect([...turnBookmarkPlan([u1, a2], {
      knownPromptsByTurnId: new Map([["turn-0002", "Prompt for turn 2"]]),
    }).assistantTargets.entries()]).toEqual([
      [1, { owner: null, prompt: "Prompt for turn 2" }],
    ]);
  });

  it("ignores orphan and synthetic assistant messages with no prompt or turnId", () => {
    const sys = systemMsg("sys", "Error");
    const orphan = assistantMsg("a0", "Stray answer");
    const u1 = userMsg("u1", "Real prompt", { turnId: "turn-0001", turnN: 1 });
    const a1 = assistantMsg("a1", "Real answer", { turnId: "turn-0001", turnN: 1 });
    const synth = assistantMsg("a-synth", "Compaction replay", { synthetic: true });

    const plan = turnBookmarkPlan([sys, orphan, u1, a1, synth]);
    expect([...plan.assistantTargets.entries()]).toEqual([[3, { owner: u1, prompt: "Real prompt" }]]);
  });

  it("attaches to the latest prompt after an unanswered prompt", () => {
    const u1 = userMsg("u1", "Aborted prompt", { turnId: "turn-0001", turnN: 1 });
    const u2 = userMsg("u2", "Answered prompt", { turnId: "turn-0002", turnN: 2 });
    const a2 = assistantMsg("a2", "Answer", { turnId: "turn-0002", turnN: 2 });

    const plan = turnBookmarkPlan([u1, u2, a2]);
    expect([...plan.assistantTargets.entries()]).toEqual([[2, { owner: u2, prompt: "Answered prompt" }]]);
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
  resetStores();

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
  resetStores();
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

  it("uses the opening prompt label on Codex steered turns whether saved from AI bar or steered user bar", async () => {
    const rows = [
      userMsg("u1", "Fix login flow", { turnId: "turn-codex-01", turnN: 2 }),
      assistantMsg("a1", "Checking login...", { turnId: "turn-codex-01", turnN: 2 }),
      userMsg("u2", "And check logout too", { turnId: "turn-codex-01", turnN: 2 }),
      assistantMsg("a2", "Fixed both login and logout.", { turnId: "turn-codex-01", turnN: 2 }),
    ];
    const { container } = await renderRows(rows, { providerId: "codex" });

    expect(bookmarkButtonIn(container, "a1")).toBeNull();
    expect(bookmarkButtonIn(container, "a2")).not.toBeNull();

    // Save from the steered user message (u2): label must still be the opening prompt (u1), not u2.
    await click(bookmarkButtonIn(container, "u2"));
    await settle();

    expect(bookmarkButtonIn(container, "u1")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "u2")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "a2")!.getAttribute("aria-label")).toBe("Bookmarked");
    const userPut = apiState.requests.find((r) => r.method === "PUT");
    expect(userPut?.url).toContain("/bookmarks/turn-codex-01");
    expect(userPut?.body).toEqual({ turnN: 2, label: "Fix login flow" });

    // Remove from AI bar, then save again from AI bar: still uses the opening prompt.
    await click(bookmarkButtonIn(container, "a2"));
    await settle();
    expect(bookmarkButtonIn(container, "u1")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(bookmarkButtonIn(container, "u2")!.getAttribute("aria-label")).toBe("Bookmark");

    await click(bookmarkButtonIn(container, "a2"));
    await settle();
    const puts = apiState.requests.filter((r) => r.method === "PUT");
    expect(puts[1]?.body).toEqual({ turnN: 2, label: "Fix login flow" });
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

  it("hides the Bookmark button on a mid-turn slice when no prompt is known for that turnId", async () => {
    const rows = [
      assistantMsg("a5", "Answer headline\nMore details below", { turnId: "turn-0005", turnN: 5 }),
    ];
    const { container } = await renderRows(rows);

    expect(bookmarkButtonIn(container, "a5")).toBeNull();
  });

  it("uses the prompt looked up by turnId on a mid-turn slice (never the AI answer text)", async () => {
    const sid = nextSession("midturn");
    const turns: SessionTurn[] = [
      { n: 5, turnId: "turn-0005", messageId: "u5", at: TS, prompt: "Original prompt for turn 5\nsecond line", calls: [] },
    ];
    useSessionTurnsStore.getState().publish(sid, turns, true);

    const rows = [
      assistantMsg("a5", "Answer headline\nMore details below", { turnId: "turn-0005", turnN: 5 }),
    ];
    const { container } = await renderRows(rows, { sessionId: sid });

    const aiBtn = bookmarkButtonIn(container, "a5");
    expect(aiBtn).not.toBeNull();

    await click(aiBtn);
    await settle();

    expect(bookmarkButtonIn(container, "a5")!.getAttribute("aria-label")).toBe("Bookmarked");
    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-0005");
    expect(putReq?.body).toEqual({ turnN: 5, label: "Original prompt for turn 5" });
  });

  it("hides the button on a different-turnId assistant whose prompt is absent instead of using earlier or AI text", async () => {
    const rows = [
      userMsg("u1", "Old prompt", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a1", "Old turn answer", { turnId: "turn-0001", turnN: 1 }),
      assistantMsg("a2", "New turn answer", { turnId: "turn-0002", turnN: 2 }),
    ];
    const { container } = await renderRows(rows);

    expect(bookmarkButtonIn(container, "a2")).toBeNull();
  });

  it("shares session + sdkUuid binding across AI and user buttons when there is no clientId or turnId", async () => {
    apiState.resolveUuid["sdk-u-only"] = "turn-uuid-only";
    const rows = [
      userMsg("u-uuid-only", "Prompt without clientId", { sdkUuid: "sdk-u-only" }),
      assistantMsg("a-uuid-only", "Answer without clientId", { sdkUuid: "sdk-a-only" }),
    ];
    const { container } = await renderRows(rows, { providerId: "claude" });

    expect(bookmarkButtonIn(container, "u-uuid-only")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(bookmarkButtonIn(container, "a-uuid-only")!.getAttribute("aria-label")).toBe("Bookmark");

    // Click from the AI side: resolves by sdkUuid, shares binding by session + uuid, marks BOTH buttons.
    await click(bookmarkButtonIn(container, "a-uuid-only"));
    await settle();

    expect(bookmarkButtonIn(container, "a-uuid-only")!.getAttribute("aria-label")).toBe("Bookmarked");
    expect(bookmarkButtonIn(container, "u-uuid-only")!.getAttribute("aria-label")).toBe("Bookmarked");
    const putReq = apiState.requests.find((r) => r.method === "PUT");
    expect(putReq?.url).toContain("/bookmarks/turn-uuid-only");
    expect(putReq?.body).toEqual({ label: "Prompt without clientId" });

    // Remove from the user side: reuses the shared session + uuid binding (no extra /turns resolve) and unmarks both.
    const resolveCallsBefore = apiState.requests.filter((r) => r.url.includes("/turns?")).length;
    await click(bookmarkButtonIn(container, "u-uuid-only"));
    await settle();

    expect(bookmarkButtonIn(container, "u-uuid-only")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(bookmarkButtonIn(container, "a-uuid-only")!.getAttribute("aria-label")).toBe("Bookmark");
    expect(apiState.requests.some((r) => r.method === "DELETE" && r.url.includes("/bookmarks/turn-uuid-only"))).toBe(true);
    expect(apiState.requests.filter((r) => r.url.includes("/turns?")).length).toBe(resolveCallsBefore);

    // Another session with the same sdkUuid must not inherit the first session's binding.
    await view!.unmount();
    view = null;
    apiState.resolveUuid["sdk-u-only"] = "turn-other-sess";
    const other = await renderRows(rows, { providerId: "claude" });
    await click(bookmarkButtonIn(other.container, "a-uuid-only"));
    await settle();
    expect(apiState.requests.some((r) => r.method === "PUT" && r.url.includes("/bookmarks/turn-other-sess"))).toBe(true);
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
