/**
 * A background task the chat started ends: its notification goes to the CLI, which should open a
 * turn to answer it. The chat says so on the lifecycle bus (`woken`), so the manager's checker can
 * tell when no turn ever comes (09/12/2026, chat 97762c36: a killed `wait`, then nineteen hours of
 * silence).
 */
import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import "../../test-setup.ts";
import { chatService } from "../../../src/services/chat.service.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { chatLifecycle, type ChatLifecycleEvents } from "../../../src/services/chat-control/chat-lifecycle.ts";
import { chatWebSocket } from "../../../src/server/ws/chat.ts";

describe("a background task that ends between turns", () => {
  let sessionId: string;
  let release!: () => void;
  let restore: Array<() => void>;
  let messages: any[];
  let socket: { data: { sessionId: string }; send: (json: string) => void };
  let heard: Array<ChatLifecycleEvents["woken"]>;
  /** What the subprocess emits after PPM's turn ended. */
  let later: any[];

  async function run(): Promise<void> {
    const session = await chatService.createSession("mock", {});
    sessionId = session.id;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const send = spyOn(chatService, "sendMessage").mockImplementation(async function* () {
      yield { type: "system", subtype: "task_started", taskId: "bg-task-1", taskStatus: "running" } as any;
      yield { type: "text", content: "the wait runs in the background" } as any;
      yield { type: "done", sessionId } as any;
      for (const ev of later) yield ev;
      await gate;
    });
    const abort = spyOn(chatService, "abortQuery").mockImplementation(() => { release(); });
    const provider = providerRegistry.get("mock") as any;
    const had = provider.hasStreamingSession;
    provider.hasStreamingSession = (id: string) => id === sessionId;
    restore.push(() => send.mockRestore(), () => abort.mockRestore(), () => { provider.hasStreamingSession = had; });
    messages = [];
    socket = { data: { sessionId }, send: (json: string) => messages.push(JSON.parse(json)) };
    chatWebSocket.open(socket as any);
    await chatWebSocket.message(socket as any, JSON.stringify({ type: "message", content: "start the wait" }));
    for (let i = 0; i < 100 && !messages.some((m) => m.type === "done"); i++) await Bun.sleep(5);
    await Bun.sleep(20);
  }

  beforeEach(() => {
    restore = [];
    heard = [];
    later = [];
    restore.push(chatLifecycle.on("woken", (p) => { if (p.sessionId === sessionId) heard.push(p); }));
  });

  afterEach(() => {
    chatWebSocket.close(socket as any);
    release?.();
    for (const undo of restore) undo();
  });

  it("says the chat was woken by its background task", async () => {
    later = [{ type: "system", subtype: "task_notification", taskId: "bg-task-1", taskStatus: "killed" }];
    await run();
    expect(heard).toHaveLength(1);
    expect(heard[0]).toMatchObject({ sessionId, kind: "background", projectName: expect.any(String), providerId: "mock" });
    expect(heard[0]!.detail).toBe("its background task bg-task-1 ended (killed)");
    expect(heard[0]!.queued).toBeUndefined();
  });

  it("says nothing for the end of a task it never saw start, or a progress tick", async () => {
    later = [
      { type: "system", subtype: "task_progress", taskId: "bg-task-1" },
      { type: "system", subtype: "task_notification", taskId: "bg-task-9", taskStatus: "completed" },
    ];
    await run();
    expect(heard).toEqual([]);
  });
});
