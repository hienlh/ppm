/**
 * A chat's next-message suggestion in `useChat`: taken from the event and from the connect
 * greeting, withdrawn by the server's clear, a new turn, or a send, dropped when it follows a turn
 * this tab saw superseded, and answered with feedback over the same socket.
 */
import { afterAll, afterEach, beforeEach, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "../../helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { useChat } = await import("../../../src/web/hooks/use-chat");
const { WsClient } = await import("../../../src/web/lib/ws-client");
const { api } = await import("../../../src/web/lib/api-client");

let chat: ReturnType<typeof useChat>;
let view: Mounted | null = null;
let receive: (event: MessageEvent) => void;
let sent: string[] = [];
let spies: Array<ReturnType<typeof spyOn>> = [];
function Probe() {
  chat = useChat("session", "claude", "proj");
  return null;
}
async function emit(frame: unknown) {
  await act(async () => receive(new MessageEvent("message", { data: JSON.stringify(frame) })));
}
const greeting = (extra: Record<string, unknown>) => ({
  type: "session_state", sessionId: "session", phase: "idle", pendingApproval: null, sessionTitle: null, ...extra,
});
const suggestionEvent = (id: string, turnId?: string, text = "Run the tests") => ({
  type: "next_message_suggestion", sessionId: "session", id, ...(turnId ? { turnId } : {}), text,
});

beforeEach(async () => {
  sent = [];
  spies = [
    spyOn(WsClient.prototype, "connect").mockImplementation(() => {}),
    spyOn(WsClient.prototype, "send").mockImplementation((data: string | ArrayBuffer) => { sent.push(String(data)); }),
    spyOn(WsClient.prototype, "onMessage").mockImplementation((handler) => { receive = handler; return () => {}; }),
    spyOn(api, "get").mockResolvedValue([] as never),
  ];
  view = await mount(<Probe />);
  await emit(greeting({}));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const spy of spies) spy.mockRestore();
});

it("takes the suggestion from its event and drops it on the matching clear", async () => {
  await emit(suggestionEvent("a", "t-1"));
  expect(chat.suggestion).toEqual({ id: "a", turnId: "t-1", text: "Run the tests" });
  await emit({ type: "next_message_suggestion_cleared", sessionId: "session", id: "other" });
  expect(chat.suggestion?.id).toBe("a");
  await emit({ type: "next_message_suggestion_cleared", sessionId: "session", id: "a" });
  expect(chat.suggestion).toBeNull();
});

it("takes the suggestion from an idle greeting, and a greeting without the field leaves it", async () => {
  await emit(greeting({ suggestion: { id: "g", text: "Commit it" } }));
  expect(chat.suggestion).toEqual({ id: "g", text: "Commit it" });
  await emit(greeting({}));
  expect(chat.suggestion?.id).toBe("g");
  await emit(greeting({ suggestion: null }));
  expect(chat.suggestion).toBeNull();
});

it("clears it when a turn starts or the chat leaves idle", async () => {
  await emit(suggestionEvent("a", "t-1"));
  await emit({ type: "turn_started", turnId: "t-2" });
  expect(chat.suggestion).toBeNull();

  await emit(suggestionEvent("b", "t-2"));
  expect(chat.suggestion?.id).toBe("b");
  await emit({ type: "phase_changed", phase: "thinking" });
  expect(chat.suggestion).toBeNull();
});

it("drops a suggestion that follows a turn this tab saw superseded", async () => {
  await emit({ type: "turn_started", turnId: "t-1" });
  await emit({ type: "turn_started", turnId: "t-2" });
  await emit({ type: "phase_changed", phase: "idle" });
  await emit(suggestionEvent("late", "t-1"));
  expect(chat.suggestion).toBeNull();
  await emit(suggestionEvent("fresh", "t-2"));
  expect(chat.suggestion?.id).toBe("fresh");
});

it("clears it when the person sends a message", async () => {
  await emit(suggestionEvent("a", "t-1"));
  await act(async () => chat.sendMessage("something else"));
  expect(chat.suggestion).toBeNull();
});

it("sends feedback over the chat socket", async () => {
  await act(async () => chat.sendSuggestionFeedback("a", "used"));
  expect(sent.map((m) => JSON.parse(m)).filter((m) => m.type === "suggestion_feedback"))
    .toEqual([{ type: "suggestion_feedback", id: "a", action: "used" }]);
});
