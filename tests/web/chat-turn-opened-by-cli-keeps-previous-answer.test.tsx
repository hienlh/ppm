import { afterAll, afterEach, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
installDom();
const React = await import("react");
const { act } = React;
const { useChat } = await import("../../src/web/hooks/use-chat");
afterAll(uninstallDom);

/**
 * A Claude CLI that started a background shell answers its end in a turn of its own once the turn that started it is
 * over: no user message comes before it. That turn's answer is a message of its own. It used to take the previous
 * turn's message over, so its text or its blocks replaced the answer above it on screen until a reload read both back
 * from the transcript. Such a turn may open with thinking or a tool rather than text, and the server may not have said
 * the chat is working yet, so none of this may rest on the phase: only the answer still streaming is continued.
 */

/** The chat's socket, as the server end of it: what the hook receives is what this test sends. */
class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static last: FakeSocket | null = null;
  readyState = FakeSocket.CONNECTING;
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(readonly url: string) { FakeSocket.last = this; }
  send(_data: string): void { /* the hook's own frames ("ready", "cancel") are not part of this check */ }
  close(): void { this.readyState = FakeSocket.CLOSED; }
}
installGlobal("WebSocket", FakeSocket);

/** The chat's transcript as `GET …/messages` answers it, set per test. */
let history: { id: string; role: "user" | "assistant"; content: string; timestamp: string; events?: object[] }[] = [];
installGlobal("fetch", async (input: string | URL | Request) => {
  const url = String(input instanceof Request ? input.url : input);
  const data = url.includes("/chat/sessions/") && url.includes("/messages") ? { messages: history, versionMap: {} } : [];
  return new Response(JSON.stringify({ ok: true, data }), { status: 200, headers: { "Content-Type": "application/json" } });
});

interface Shown { id: string; role: string; content: string; events: { type: string; content?: string; message?: string }[]; accountLabel?: string }
let shown: Shown[] = [];
let stop: (() => void) | null = null;
function Chat() {
  const { messages, cancelStreaming } = useChat("chat-1", "claude", "alpha");
  stop = cancelStreaming;
  shown = messages.map((m) => ({ id: m.id, role: m.role, content: m.content, events: (m.events ?? []) as Shown["events"], accountLabel: m.accountLabel }));
  return <div>{messages.map((m) => <p key={m.id} data-role={m.role}>{m.content}</p>)}</div>;
}

const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
/** Frames delivered in one go, the way they arrive when the CLI writes a short turn at once. */
const serverSends = (...frames: object[]) => act(async () => {
  for (const frame of frames) FakeSocket.last!.onmessage!({ data: JSON.stringify(frame) });
});
/** Longer than the hook's 100 ms streaming flush, so what came is drawn before what follows it. */
const FLUSHED = 250;
const answers = () => shown.filter((m) => m.role === "assistant").map((m) => m.content);
const assistants = () => shown.filter((m) => m.role === "assistant");
/** How many times a block of `type` is drawn across every answer. */
const drawn = (type: string) => shown.flatMap((m) => m.events).filter((e) => e.type === type).length;

let mounted: Mounted | null = null;
async function openChat(): Promise<void> {
  mounted = await mount(<Chat />);
  await wait(50);
  await act(async () => { const socket = FakeSocket.last!; socket.readyState = FakeSocket.OPEN; socket.onopen?.(); });
  await serverSends({ type: "session_state", sessionId: "chat-1", phase: "idle" });
  await wait(50);
}
afterEach(async () => {
  await mounted?.unmount();
  mounted = null;
  history = [];
  shown = [];
  stop = null;
});

const BACKGROUND_END = "Background task bash_bg_1 finished.";
const DONE = { type: "done", sessionId: "chat-1", resultSubtype: "success" };
const IDLE = { type: "phase_changed", phase: "idle" };
/** The CLI's own turn, its text and its end written together. */
const cliOwnTurn = [{ type: "phase_changed", phase: "streaming" }, { type: "text", content: BACKGROUND_END }, DONE, IDLE];
const THINKING = { type: "thinking", content: "Reading what the shell printed" };
const TOOL = { type: "tool_use", tool: "Read", toolUseId: "toolu_read", input: { file_path: "/tmp/bg.output" } };
const TOOL_RESULT = { type: "tool_result", toolUseId: "toolu_read", output: "done", isError: false };

/** Turn A, answered "noted" and over, as a tab that watched it shows it. */
async function heldTurnAnswered(): Promise<void> {
  await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: "noted" });
  await wait(FLUSHED);
  await serverSends(DONE, IDLE);
  expect(answers()).toEqual(["noted"]);
}
/** Turn A as a reload reads it back from the transcript. */
async function heldTurnFromTranscript(): Promise<void> {
  history = [
    { id: "u-1", role: "user", content: "BG 10\nHOLD 4", timestamp: "2026-12-24T05:00:00.000Z" },
    { id: "a-1", role: "assistant", content: "noted", timestamp: "2026-12-24T05:00:04.000Z", events: [{ type: "text", content: "noted" }] },
  ];
  await openChat();
  expect(answers()).toEqual(["noted"]);
}

test("a turn the CLI opens after the last one ended keeps the answer above it, live", async () => {
  await openChat();
  await heldTurnAnswered();
  await serverSends(...cliOwnTurn);
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", BACKGROUND_END]);
  expect(mounted!.container.textContent).toContain("noted");
});

test("a turn the CLI opens keeps the answer read from the transcript, after a reload", async () => {
  await heldTurnFromTranscript();
  await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: BACKGROUND_END });
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", BACKGROUND_END]);
  await serverSends(DONE, IDLE);
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", BACKGROUND_END]);
  expect(shown.find((m) => m.content === "noted")?.id).toBe("a-1");
});

test("one turn streamed over several flushes is still one answer", async () => {
  await openChat();
  await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: "first " });
  await wait(FLUSHED);
  await serverSends({ type: "phase_changed", phase: "thinking" }, { type: "phase_changed", phase: "streaming" }, { type: "text", content: "second" });
  await wait(FLUSHED);
  await serverSends(DONE, IDLE);
  expect(answers()).toEqual(["first second"]);
  await serverSends(...cliOwnTurn);
  await wait(FLUSHED);
  expect(answers()).toEqual(["first second", BACKGROUND_END]);
});

// The server only says the chat works once the first word streams: thinking and a tool come while it still reads idle.
for (const [opening, frames] of [["thinking", [THINKING]], ["a tool", [TOOL, TOOL_RESULT]]] as const) {
  test(`a turn the CLI opens with ${opening} before its text is one answer of its own, live`, async () => {
    await openChat();
    await heldTurnAnswered();
    await serverSends(...frames);
    await wait(FLUSHED);
    await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: BACKGROUND_END });
    await wait(FLUSHED);
    await serverSends(DONE, IDLE);
    await wait(FLUSHED);
    expect(answers()).toEqual(["noted", BACKGROUND_END]);
    expect(drawn(frames[0].type)).toBe(1);
    expect(assistants()[1]!.events.map((e) => e.type)).toEqual([...frames.map((f) => f.type), "text"]);
  });

  test(`a turn the CLI opens with ${opening} keeps the answer read from the transcript, after a reload`, async () => {
    await heldTurnFromTranscript();
    await serverSends(...frames);
    await wait(FLUSHED);
    expect(answers()).toEqual(["noted", ""]);
    await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: BACKGROUND_END });
    await wait(FLUSHED);
    await serverSends(DONE, IDLE);
    await wait(FLUSHED);
    expect(answers()).toEqual(["noted", BACKGROUND_END]);
    expect(shown.find((m) => m.id === "a-1")?.events).toEqual([{ type: "text", content: "noted" }]);
    expect(drawn(frames[0].type)).toBe(1);
  });
}

test("a turn the CLI opens that only runs a tool is a message of its own, live and after a reload", async () => {
  for (const before of [heldTurnAnswered, heldTurnFromTranscript]) {
    if (before === heldTurnAnswered) await openChat();
    await before();
    await serverSends({ type: "phase_changed", phase: "thinking" }, TOOL, TOOL_RESULT, DONE, IDLE);
    await wait(FLUSHED);
    expect(answers()).toEqual(["noted", ""]);
    expect(assistants()[0]!.events.some((e) => e.type === "text" && e.content === "noted")).toBe(true);
    expect(assistants()[1]!.events.map((e) => e.type)).toEqual(["tool_use", "tool_result"]);
    await mounted!.unmount();
    mounted = null;
    history = [];
  }
});

test("Stop on a turn the CLI opened keeps the answer above it, with the account that served the stopped turn", async () => {
  await openChat();
  await heldTurnAnswered();
  await serverSends(
    { type: "phase_changed", phase: "thinking" },
    { type: "account_info", accountId: "acc-2", accountLabel: "Work account" },
    { type: "text", content: "Looking at the" },
  );
  // Within the flush's 100 ms: what streamed is not drawn yet.
  await act(async () => { stop!(); });
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", "Looking at the"]);
  expect(assistants()[1]!.accountLabel).toBe("Work account");
  // A flush that was already scheduled draws nothing more: no empty answer under the stopped one.
  expect(shown.length).toBe(assistants().length);
});

test("Stop before a turn the CLI opened drew anything leaves the list as it was", async () => {
  await openChat();
  await heldTurnAnswered();
  await serverSends({ type: "phase_changed", phase: "thinking" });
  await act(async () => { stop!(); });
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted"]);
  expect(assistants()[0]!.events.map((e) => e.type)).toEqual(["text"]);
});

test("a reconnect replay of a turn the CLI opened, with no user message, rebuilds only that turn", async () => {
  await openChat();
  await heldTurnAnswered();
  await serverSends({ type: "phase_changed", phase: "thinking" }, THINKING);
  await wait(FLUSHED);
  // The socket comes back mid-turn: the server's greeting, then the running turn's events so far.
  await serverSends(
    { type: "session_state", sessionId: "chat-1", phase: "thinking" },
    { type: "turn_events", events: [THINKING, { type: "text", content: "Background task " }], userMessage: null },
  );
  await wait(FLUSHED);
  await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: "bash_bg_1 finished." });
  await wait(FLUSHED);
  await serverSends(DONE, IDLE);
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", BACKGROUND_END]);
  expect(drawn("thinking")).toBe(1);
});

test("an error while the chat is idle (a usage limit stopping the CLI's own turn) keeps the answer above it whole", async () => {
  await openChat();
  await heldTurnAnswered();
  const before = assistants()[0]!.events;
  await serverSends({ type: "error", message: "Usage limit reached for Work account" }, DONE, IDLE);
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted"]);
  expect(assistants()[0]!.events).toEqual(before);
  expect(shown.at(-1)).toMatchObject({ role: "system", content: "Usage limit reached for Work account" });
});

// A background shell's output streams while the chat is idle; it fills the shell's card and is no answer of its own.
const SHELL_OUTPUT = { type: "bash_output", toolUseId: "toolu_bg_1", content: "still sleeping\n", lineCount: 1 };

test("a background shell's output while the chat is idle adds no empty answer, live and after a reload", async () => {
  for (const before of [heldTurnAnswered, heldTurnFromTranscript]) {
    if (before === heldTurnAnswered) await openChat();
    await before();
    const was = shown.map((m) => ({ ...m }));
    await serverSends(SHELL_OUTPUT, { ...SHELL_OUTPUT, content: "done\n", lineCount: 2 });
    await wait(FLUSHED);
    expect(shown).toEqual(was);
    // The CLI's own turn after it is still an answer of its own.
    await serverSends(...cliOwnTurn);
    await wait(FLUSHED);
    expect(answers()).toEqual(["noted", BACKGROUND_END]);
    await mounted!.unmount();
    mounted = null;
    history = [];
  }
});

test("a message read within the first 100 ms of a turn the CLI opened, after a reload, keeps the answer read back", async () => {
  await heldTurnFromTranscript();
  await serverSends(
    { type: "phase_changed", phase: "thinking" },
    { type: "account_info", accountId: "acc-2", accountLabel: "Work account" },
    { type: "text", content: "The shell finished." },
    { type: "user_message", content: "and the logs?", clientMessageId: "queued-2" },
  );
  await wait(FLUSHED);
  await serverSends({ type: "text", content: "The logs are clean." }, DONE, IDLE);
  await wait(FLUSHED);
  expect(shown.map((m) => [m.role, m.content])).toEqual([
    ["user", "BG 10\nHOLD 4"],
    ["assistant", "noted"],
    ["assistant", "The shell finished."],
    ["user", "and the logs?"],
    ["assistant", "The logs are clean."],
  ]);
  expect(shown.find((m) => m.content === "noted")?.id).toBe("a-1");
  expect(shown.find((m) => m.content === "The shell finished.")?.accountLabel).toBe("Work account");
});

test("a message read within the first 100 ms of a turn the CLI opened splits that turn, not the answer above it", async () => {
  await openChat();
  await heldTurnAnswered();
  await serverSends(
    { type: "phase_changed", phase: "thinking" },
    { type: "text", content: "The shell finished." },
    // Read by the CLI before the first flush: a message queued while the chat was busy.
    { type: "user_message", content: "and the logs?", clientMessageId: "queued-1" },
  );
  await wait(FLUSHED);
  await serverSends({ type: "text", content: "The logs are clean." }, DONE, IDLE);
  await wait(FLUSHED);
  expect(shown.map((m) => [m.role, m.content])).toEqual([
    ["assistant", "noted"],
    ["assistant", "The shell finished."],
    ["user", "and the logs?"],
    ["assistant", "The logs are clean."],
  ]);
});
