import { afterAll, afterEach, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
installDom();
const React = await import("react");
const { act } = React;
const { useChat } = await import("../../src/web/hooks/use-chat");
afterAll(uninstallDom);

/**
 * A Claude CLI that started a background shell answers its end in a turn of its own once the turn that started it is
 * over: no user message comes before it, the server only sends `phase_changed`, the turn's text and its `done`. That
 * turn's answer is a message of its own. It used to take the previous turn's message over: its text replaced the
 * answer above it on screen until a reload read both back from the transcript.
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
  send(_data: string): void { /* the hook's own frames ("ready") are not part of this check */ }
  close(): void { this.readyState = FakeSocket.CLOSED; }
}
installGlobal("WebSocket", FakeSocket);

/** The chat's transcript as `GET …/messages` answers it, set per test. */
let history: { id: string; role: "user" | "assistant"; content: string; timestamp: string }[] = [];
installGlobal("fetch", async (input: string | URL | Request) => {
  const url = String(input instanceof Request ? input.url : input);
  const data = url.includes("/chat/sessions/") && url.includes("/messages") ? { messages: history, versionMap: {} } : [];
  return new Response(JSON.stringify({ ok: true, data }), { status: 200, headers: { "Content-Type": "application/json" } });
});

let shown: { id: string; role: string; content: string }[] = [];
function Chat() {
  const { messages } = useChat("chat-1", "claude", "alpha");
  shown = messages.map((m) => ({ id: m.id, role: m.role, content: m.content }));
  return <div>{messages.map((m) => <p key={m.id} data-role={m.role}>{m.content}</p>)}</div>;
}

const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
/** Frames delivered in one go, the way they arrive when the CLI writes a short turn at once. */
const serverSends = (...frames: object[]) => act(async () => {
  for (const frame of frames) FakeSocket.last!.onmessage!({ data: JSON.stringify(frame) });
});
/** Longer than the hook's 100 ms streaming flush, so the text is drawn before what follows it. */
const FLUSHED = 250;
const answers = () => shown.filter((m) => m.role === "assistant").map((m) => m.content);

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
});

const BACKGROUND_END = "Background task bash_bg_1 finished.";
/** The CLI's own turn, its text and its end written together. */
const cliOwnTurn = [
  { type: "phase_changed", phase: "streaming" },
  { type: "text", content: BACKGROUND_END },
  { type: "done", sessionId: "chat-1", resultSubtype: "success" },
  { type: "phase_changed", phase: "idle" },
];

test("a turn the CLI opens after the last one ended keeps the answer above it, live", async () => {
  await openChat();
  await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: "noted" });
  await wait(FLUSHED);
  await serverSends({ type: "done", sessionId: "chat-1", resultSubtype: "success" }, { type: "phase_changed", phase: "idle" });
  expect(answers()).toEqual(["noted"]);

  await serverSends(...cliOwnTurn);
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", BACKGROUND_END]);
  expect(mounted!.container.textContent).toContain("noted");
});

test("a turn the CLI opens keeps the answer read from the transcript, after a reload", async () => {
  history = [
    { id: "u-1", role: "user", content: "BG 10\nHOLD 4", timestamp: "2026-12-24T05:00:00.000Z" },
    { id: "a-1", role: "assistant", content: "noted", timestamp: "2026-12-24T05:00:04.000Z" },
  ];
  await openChat();
  expect(answers()).toEqual(["noted"]);

  // Streamed slowly enough to be drawn before its end.
  await serverSends({ type: "phase_changed", phase: "streaming" }, { type: "text", content: BACKGROUND_END });
  await wait(FLUSHED);
  expect(answers()).toEqual(["noted", BACKGROUND_END]);
  await serverSends({ type: "done", sessionId: "chat-1", resultSubtype: "success" }, { type: "phase_changed", phase: "idle" });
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
  await serverSends({ type: "done", sessionId: "chat-1", resultSubtype: "success" }, { type: "phase_changed", phase: "idle" });
  expect(answers()).toEqual(["first second"]);

  // The CLI's own turn after it, written in one go, is the one answer of its own beside it.
  await serverSends(...cliOwnTurn);
  await wait(FLUSHED);
  expect(answers()).toEqual(["first second", BACKGROUND_END]);
});
