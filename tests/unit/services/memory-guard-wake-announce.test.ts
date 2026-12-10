import { describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { createChatLifecycle, type ChatLifecycleEvents } from "../../../src/services/chat-control/chat-lifecycle.ts";
import type { ChatControl, DeliverResult } from "../../../src/services/chat-control/chat-control.ts";
import { sendMemoryWake } from "../../../src/services/memory-guard/memory-guard.service.ts";
import type { WakeDecision } from "../../../src/services/memory-guard/memory-waits.ts";

const decision = (why: WakeDecision["why"]): WakeDecision => ({
  why, wait: { sessionId: "child-chat-1", projectName: "demo", providerId: "claude", freeGB: 12, since: 0, expiresAt: 1 },
});

function control(answer: DeliverResult): ChatControl {
  return {
    sendUserMessage: async () => answer,
    answerApproval: () => "stale", cancelTurn: () => false, liveState: () => null, listLive: () => [],
  } as ChatControl;
}

async function heardAfter(answer: DeliverResult, why: WakeDecision["why"] = "free"): Promise<Array<ChatLifecycleEvents["woken"]>> {
  const lifecycle = createChatLifecycle();
  const heard: Array<ChatLifecycleEvents["woken"]> = [];
  lifecycle.on("woken", (p) => heard.push(p));
  await sendMemoryWake(control(answer), lifecycle, decision(why), "[PPM] Memory is back");
  return heard;
}

describe("a memory wake that reached the chat", () => {
  it("is said on the lifecycle bus, under the id the chat goes by now", async () => {
    const before = Date.now();
    const heard = await heardAfter({ ok: true, sessionId: "child-chat-2", delivered: "started" });
    expect(heard).toEqual([
      { sessionId: "child-chat-2", kind: "memory", detail: "memory came back (12 GB free asked)", sentAt: expect.any(Number), projectName: "demo", providerId: "claude" },
    ]);
    // When the message went in: a turn ending after this is not the one it waited behind.
    expect(heard[0]!.sentAt!).toBeGreaterThanOrEqual(before);
    expect(heard[0]!.sentAt!).toBeLessThanOrEqual(Date.now());
  });

  it("says when it waits behind a running turn, and when the wait ran out instead", async () => {
    const [queued] = await heardAfter({ ok: true, sessionId: "child-chat-1", delivered: "queued" }, "expired");
    expect(queued).toMatchObject({ queued: true, detail: "its memory wait ran out (12 GB free asked)" });
  });

  it("that did not reach the chat is not said", async () => {
    expect(await heardAfter({ ok: false, error: "no such chat" })).toEqual([]);
  });
});
