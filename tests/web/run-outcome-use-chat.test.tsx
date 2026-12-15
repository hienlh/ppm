/**
 * A chat's last-run line in `useChat` (ppm/154): taken from the `run_outcome` event and from an idle
 * greeting, only for a rough or failed run, and gone once a new turn starts or a message is sent.
 */
import { afterAll, afterEach, beforeEach, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { useChat } = await import("../../src/web/hooks/use-chat");
const { WsClient } = await import("../../src/web/lib/ws-client");
const { api } = await import("../../src/web/lib/api-client");

let chat: ReturnType<typeof useChat>;
let view: Mounted | null = null;
let receive: (event: MessageEvent) => void;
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
const outcome = (grade: string, id = 1) => ({
  id, sessionId: "session", project: "proj", providerId: "claude", turnId: "t", origin: "ws", startedAt: 0, endedAt: 1,
  grade, endKind: "done", subtype: "success", toolErrors: 3, errors: 0, approvalsDenied: 0, hardLimits: 0,
  corrected: false, costUsd: null, tokensIn: null, tokensOut: null,
});

beforeEach(async () => {
  spies = [
    spyOn(WsClient.prototype, "connect").mockImplementation(() => {}),
    spyOn(WsClient.prototype, "send").mockImplementation(() => {}),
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

it("takes a rough run from its event and ignores a clean one", async () => {
  await emit({ type: "run_outcome", sessionId: "session", outcome: outcome("rough") });
  expect(chat.runOutcome?.grade).toBe("rough");
  await emit({ type: "run_outcome", sessionId: "session", outcome: outcome("clean", 2) });
  expect(chat.runOutcome).toBeNull();
});

it("ignores an outcome that arrives while a new turn already runs", async () => {
  await emit({ type: "phase_changed", phase: "thinking" });
  await emit({ type: "run_outcome", sessionId: "session", outcome: outcome("failed") });
  expect(chat.runOutcome).toBeNull();
});

it("takes it from an idle greeting, and a greeting without the field leaves it", async () => {
  await emit(greeting({ runOutcome: outcome("failed") }));
  expect(chat.runOutcome?.grade).toBe("failed");
  await emit(greeting({}));
  expect(chat.runOutcome?.grade).toBe("failed");
  await emit(greeting({ runOutcome: null }));
  expect(chat.runOutcome).toBeNull();
});

it("clears it when the chat leaves idle or a message is sent", async () => {
  await emit({ type: "run_outcome", sessionId: "session", outcome: outcome("rough") });
  await emit({ type: "phase_changed", phase: "thinking" });
  expect(chat.runOutcome).toBeNull();

  await emit({ type: "phase_changed", phase: "idle" });
  await emit({ type: "run_outcome", sessionId: "session", outcome: outcome("rough", 3) });
  expect(chat.runOutcome?.id).toBe(3);
  await act(async () => { chat.sendMessage("again"); });
  expect(chat.runOutcome).toBeNull();
});
