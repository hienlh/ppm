/**
 * A turn the CLI opened by itself is a running turn, and a release that cuts one says so.
 *
 * 09/12/2026, chat 97762c36: a background `wait` ended, the CLI opened a turn for its task
 * notification, hit a 401 and was rebuilt. Five seconds later the watchdog released the new
 * subprocess as `idle_release`: the chat's phase only leaves `idle` at a turn's first content,
 * and this turn had none yet. Nothing was said — an INFO line, no error in the chat, no
 * `turn_ended` — and the chat sat silent for nineteen hours.
 */
import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import "../../test-setup.ts";
import { chatService } from "../../../src/services/chat.service.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { chatLifecycle } from "../../../src/services/chat-control/chat-lifecycle.ts";
import { traceWriter } from "../../../src/services/session-trace/trace-writer.ts";
import { readLastTurnStop } from "../../../src/services/session-trace/turn-stop-reader.ts";
import { chatWebSocket, dropIdleSubprocess, releaseQuietSubprocesses } from "../../../src/server/ws/chat.ts";

const ELEVEN_MINUTES = 11 * 60_000;

describe("a turn the CLI opened by itself", () => {
  let sessionId: string;
  let inFlight: boolean;
  let release!: () => void;
  let restore: Array<() => void>;
  let messages: any[];
  let socket: { data: { sessionId: string }; send: (json: string) => void };
  let aborts: Array<[string, string]>;
  /** The provider closes the stream with a `done` of its own after the abort. */
  let closingDone: boolean;

  beforeEach(async () => {
    const session = await chatService.createSession("mock", {});
    sessionId = session.id;
    inFlight = false;
    closingDone = false;
    aborts = [];
    restore = [];
    const gate = new Promise<void>((resolve) => { release = resolve; });
    // PPM's own turn answers and ends; the subprocess then stays up between turns, as a CLI does.
    const send = spyOn(chatService, "sendMessage").mockImplementation(async function* () {
      yield { type: "text", content: "the wait runs in the background" } as any;
      yield { type: "done", sessionId } as any;
      await gate;
      if (closingDone) yield { type: "done", sessionId } as any;
    });
    // Aborting ends the stream, the way closing the CLI's query does.
    const abort = spyOn(chatService, "abortQuery").mockImplementation((_p: string, id: string, reason: string) => {
      aborts.push([id, reason]);
      if (id === sessionId) release();
    });
    const provider = providerRegistry.get("mock") as any;
    const had = { hasStreamingSession: provider.hasStreamingSession, isTurnInFlight: provider.isTurnInFlight };
    provider.hasStreamingSession = (id: string) => id === sessionId && !aborts.some(([a]) => a === sessionId);
    provider.isTurnInFlight = (id: string) => id === sessionId && inFlight;
    restore.push(() => send.mockRestore(), () => abort.mockRestore(), () => {
      provider.hasStreamingSession = had.hasStreamingSession;
      provider.isTurnInFlight = had.isTurnInFlight;
    });

    messages = [];
    socket = { data: { sessionId }, send: (json: string) => messages.push(JSON.parse(json)) };
    chatWebSocket.open(socket as any);
    await chatWebSocket.message(socket as any, JSON.stringify({ type: "message", content: "wait for the plateau" }));
    for (let i = 0; i < 100 && !messages.some((m) => m.type === "done"); i++) await Bun.sleep(5);
    expect(messages.some((m) => m.type === "done")).toBe(true);
  });

  afterEach(() => {
    chatWebSocket.close(socket as any);
    release();
    for (const undo of restore) undo();
  });

  it("is not released as idle, nor under memory pressure, while it runs", () => {
    inFlight = true;
    const later = Date.now() + ELEVEN_MINUTES;
    // Other test files' chats may share the process; only this one is judged here.
    const mine = (picks: Array<{ sessionId: string; why: string }>) => picks.filter((p) => p.sessionId === sessionId);
    expect(mine(releaseQuietSubprocesses({ idleMinutes: 10, pressure: "none", now: later }))).toEqual([]);
    expect(mine(releaseQuietSubprocesses({ idleMinutes: 0, pressure: "block", now: later }))).toEqual([]);
    expect(aborts.filter(([id]) => id === sessionId)).toEqual([]);

    // Its result came: the chat is between turns again, and quiet long enough to release.
    inFlight = false;
    expect(mine(releaseQuietSubprocesses({ idleMinutes: 10, pressure: "none", now: later }))).toEqual([{ sessionId, why: "idle" }]);
    expect(aborts.filter(([id]) => id === sessionId)).toEqual([[sessionId, "idle_release"]]);
  });

  it("released anyway, it ends as a failed turn with an error the chat shows, now and after a reload", async () => {
    const ended: any[] = [];
    const off = chatLifecycle.on("turn_ended", (e) => { if (e.sessionId === sessionId) ended.push(e); });
    try {
      inFlight = true;
      dropIdleSubprocess(sessionId, "account_switch", "test");
      expect(aborts).toEqual([[sessionId, "account_switch"]]);
      for (let i = 0; i < 100 && ended.length === 0; i++) await Bun.sleep(5);

      expect(ended).toHaveLength(1);
      expect(ended[0].outcome).toBe("failed");
      const error = messages.find((m) => m.type === "error");
      expect(error?.message).toContain("did not finish");
      expect(messages.some((m) => m.type === "turn_stop" && m.stop?.message === error.message)).toBe(true);

      // What a tab opened later is told: the trace keeps the stop.
      traceWriter.flush();
      expect(readLastTurnStop(sessionId)?.message).toBe(error.message);
      await Bun.sleep(20);
      expect(ended).toHaveLength(1);
    } finally {
      off();
    }
  });

  it("released anyway, a `done` the provider sends after the abort still ends it once, as failed", async () => {
    const ended: any[] = [];
    const off = chatLifecycle.on("turn_ended", (e) => { if (e.sessionId === sessionId) ended.push(e); });
    try {
      inFlight = true;
      closingDone = true;
      dropIdleSubprocess(sessionId, "account_switch", "test");
      for (let i = 0; i < 100 && ended.length === 0; i++) await Bun.sleep(5);
      await Bun.sleep(30);
      expect(ended.map((e) => e.outcome)).toEqual(["failed"]);
    } finally {
      off();
    }
  });

  it("released between turns, it says nothing, as before", async () => {
    const ended: any[] = [];
    const off = chatLifecycle.on("turn_ended", (e) => { if (e.sessionId === sessionId) ended.push(e); });
    try {
      const before = messages.length;
      dropIdleSubprocess(sessionId, "account_switch", "test");
      await Bun.sleep(30);
      expect(aborts).toEqual([[sessionId, "account_switch"]]);
      expect(ended).toEqual([]);
      expect(messages.slice(before).filter((m) => m.type === "error" || m.type === "turn_stop")).toEqual([]);
    } finally {
      off();
    }
  });
});
