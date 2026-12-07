import { describe, expect, test } from "bun:test";
import { createChatLifecycle } from "../../../../src/services/chat-control/chat-lifecycle.ts";
import type { LiveChatState } from "../../../../src/services/chat-control/chat-control.ts";
import { NextMessageSuggestionService, type SuggestionDeps } from "../../../../src/services/next-message-suggestions/next-message-suggestions.service.ts";
import { memoryBudgetStore, SuggestionBudget, UNUSED_STREAK } from "../../../../src/services/next-message-suggestions/suggestion-budget.ts";
import { resolveSuggestionSettings, type NextMessageSuggestionSettings } from "../../../../src/shared/next-message-suggestions.ts";
import { OneShotError } from "../../../../src/providers/one-shot-error.ts";
import type { OneShotInput, OneShotResult } from "../../../../src/types/chat.ts";

const SID = "s-1";
const flush = () => new Promise((r) => setTimeout(r, 5));

function harness(opts: {
  settings?: Partial<NextMessageSuggestionSettings>;
  answer?: (input: OneShotInput) => Promise<OneShotResult>;
  codexAnswer?: (input: OneShotInput) => Promise<OneShotResult>;
  live?: Partial<LiveChatState>;
  memoryShort?: boolean;
  scrub?: (t: string) => string;
} = {}) {
  const lifecycle = createChatLifecycle();
  const published: any[] = [];
  const calls: OneShotInput[] = [];
  const codexCalls: OneShotInput[] = [];
  const store = memoryBudgetStore();
  const budget = new SuggestionBudget(store, () => Date.parse("2026-12-08T10:00:00"));
  let live: LiveChatState = { phase: "idle", running: false, projectName: "p", providerId: "codex", queuedCards: 0, turnOrigin: "ws", turnId: "t1", ...opts.live };
  let n = 0;
  const deps: SuggestionDeps = {
    on: (name, fn) => lifecycle.on(name, fn as never),
    settings: () => resolveSuggestionSettings({ enabled: true, ...opts.settings }),
    liveState: () => live,
    hasBackgroundWork: () => false,
    sessionFacts: () => ({ planMode: false, design: false }),
    provider: (id) => {
      if (id === "claude") return { id, completeOnce: async (i) => { calls.push(i); return (opts.answer ?? (async () => ({ text: "<next>run the tests</next>", inputTokens: 1200, outputTokens: 10, costUsd: 0.0003 })))(i); } };
      if (id === "codex") return {
        id, listModels: async () => [{ value: "gpt-big", isDefault: true }, { value: "gpt-mini" }],
        ...(opts.codexAnswer && { completeOnce: async (i: OneShotInput) => { codexCalls.push(i); return opts.codexAnswer!(i); } }),
      };
      if (id === "cursor") return { id };
      return undefined;
    },
    publish: (_sid, ev) => published.push(ev),
    scrub: opts.scrub ?? ((t) => t),
    heldSecretIn: () => false,
    memoryShort: async () => opts.memoryShort ?? false,
    budget,
    log: { info() {}, warn() {}, debug() {} },
    newId: () => `sg-${++n}`,
  };
  const svc = new NextMessageSuggestionService(deps);
  svc.start();
  const turn = (text: string, answer: string, end: Partial<Parameters<typeof lifecycle.emit<"turn_ended">>[1]> = {}, origin: any = "ws") => {
    lifecycle.emit("user_message", { sessionId: SID, text, origin, imageCount: 0, projectName: "p", providerId: live.providerId });
    lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: answer } });
    lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: live.providerId, ...end });
  };
  return { svc, lifecycle, published, calls, codexCalls, store, budget, turn, setLive: (l: Partial<LiveChatState>) => { live = { ...live, ...l }; } };
}

describe("next-message suggestion service", () => {
  test("a turn the person typed gets a Haiku suggestion, published and charged", async () => {
    const h = harness();
    h.turn("fix the parser", "Fixed. Want me to run the tests?");
    await flush();
    expect(h.calls).toHaveLength(1);
    expect(h.calls[0]!.model).toBe("claude-haiku-5-5");
    expect(h.calls[0]!.prompt).toContain("fix the parser");
    expect(h.calls[0]!.noThinking).toBe(true);
    expect(h.published).toEqual([{ type: "next_message_suggestion", sessionId: SID, id: "sg-1", turnId: "t1", text: "run the tests" }]);
    expect(h.svc.current(SID)?.text).toBe("run the tests");
    expect(h.budget.spentToday()).toBeCloseTo(0.0003);
  });

  test("a turn a schedule started spends nothing", async () => {
    const h = harness({ live: { turnOrigin: "schedule" } });
    h.turn("nightly check", "All good.", {}, "schedule");
    await flush();
    expect(h.calls).toHaveLength(0);
    expect(h.svc.lastSkip.get(SID)).toBe("not-a-person");
  });

  test("a message from a script over the socket is not a person", async () => {
    const h = harness();
    h.lifecycle.emit("user_message", { sessionId: SID, text: "tick", origin: "ws", traceOrigin: "scheduler" as never, imageCount: 0, projectName: "p", providerId: "codex" });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "ok" } });
    h.lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "codex" });
    await flush();
    expect(h.calls).toHaveLength(0);
  });

  test("the next message withdraws the suggestion and counts it unused", async () => {
    const h = harness();
    h.turn("fix it", "Done.");
    await flush();
    h.lifecycle.emit("user_message", { sessionId: SID, text: "something else", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    expect(h.published.at(-1)).toEqual({ type: "next_message_suggestion_cleared", sessionId: SID, id: "sg-1" });
    expect(h.svc.current(SID)).toBeNull();
    expect(h.store.state?.unusedStreak).toBe(1);
  });

  test("a used suggestion resets the back-off", async () => {
    const h = harness();
    h.turn("fix it", "Done.");
    await flush();
    h.svc.feedback("sg-1", "used");
    h.lifecycle.emit("user_message", { sessionId: SID, text: "run the tests", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    expect(h.store.state?.unusedStreak).toBe(0);
  });

  test("typing while the one-shot runs aborts it and nothing is shown", async () => {
    let release!: () => void;
    const h = harness({
      answer: (i) => new Promise((resolve, reject) => {
        i.signal?.addEventListener("abort", () => reject(new OneShotError("ABORTED", "cancelled")));
        release = () => resolve({ text: "<next>late</next>", inputTokens: 1, outputTokens: 1 });
      }),
    });
    h.turn("fix it", "Done.");
    await flush();
    h.lifecycle.emit("user_message", { sessionId: SID, text: "never mind", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    release();
    await flush();
    expect(h.published.filter((e) => e.type === "next_message_suggestion")).toHaveLength(0);
  });

  test("a new turn under way when the answer arrives makes it stale", async () => {
    let release!: () => void;
    const h = harness({ answer: () => new Promise((r) => { release = () => r({ text: "<next>commit</next>", inputTokens: 1, outputTokens: 1 }); }) });
    h.turn("fix it", "Done.");
    await flush();
    h.setLive({ running: true, turnId: "t2" });
    release();
    await flush();
    expect(h.published).toHaveLength(0);
    expect(h.svc.lastSkip.get(SID)).toBe("superseded");
  });

  test("over the daily cap: no call", async () => {
    const h = harness({ settings: { daily_budget_usd: 0.0002 } });
    h.turn("a", "b");
    await flush();
    h.lifecycle.emit("user_message", { sessionId: SID, text: "c", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    h.turn("d", "e");
    await flush();
    expect(h.calls).toHaveLength(1);
    expect(h.svc.lastSkip.get(SID)).toBe("budget");
  });

  test("a cap of 0 means no suggestions", async () => {
    const h = harness({ settings: { daily_budget_usd: 0 } });
    h.turn("a", "b");
    await flush();
    expect(h.calls).toHaveLength(0);
  });

  test("after 20 unused in a row only every 4th eligible turn gets one", async () => {
    const h = harness();
    h.store.save({ day: "2026-12-08", spentUsd: 0, unusedStreak: UNUSED_STREAK, skippedSinceOffer: 0 });
    const fresh = new SuggestionBudget(h.store, () => Date.parse("2026-12-08T10:00:00"));
    const allowed = Array.from({ length: 8 }, () => fresh.admit());
    expect(allowed).toEqual([false, false, false, true, false, false, false, true]);
  });

  test("no Claude account: benched, the chat's own provider answers on its cheapest model", async () => {
    const h = harness({
      answer: async () => { throw new OneShotError("NO_ACCOUNT", "signed out"); },
      codexAnswer: async () => ({ text: "<next>commit this</next>", inputTokens: 1000, outputTokens: 5 }),
    });
    h.turn("fix it", "Done, tests pass.");
    await flush();
    expect(h.codexCalls).toHaveLength(1);
    expect(h.codexCalls[0]!.model).toBe("gpt-mini");
    expect(h.svc.current(SID)?.text).toBe("commit this");
    // Priced from tokens: Codex reports no cost.
    expect(h.budget.spentToday()).toBeGreaterThan(0);
    // Benched: the next turn goes straight to the fallback.
    h.lifecycle.emit("user_message", { sessionId: SID, text: "x", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    h.turn("y", "z");
    await flush();
    expect(h.calls).toHaveLength(1);
    expect(h.codexCalls).toHaveLength(2);
  });

  test("a provider with no one-shot and no Claude: no suggestion", async () => {
    const h = harness({ answer: async () => { throw new OneShotError("NO_ACCOUNT", "signed out"); }, live: { providerId: "cursor" } });
    h.turn("fix it", "Done.");
    await flush();
    expect(h.published).toHaveLength(0);
    expect(h.svc.lastSkip.get(SID)).toBe("no-provider");
  });

  test("short of memory: no process started", async () => {
    const h = harness({ memoryShort: true });
    h.turn("fix it", "Done.");
    await flush();
    expect(h.calls).toHaveLength(0);
    expect(h.svc.lastSkip.get(SID)).toBe("memory");
  });

  test("what the model is shown went through the scrubber, and no tool output or subagent text", async () => {
    const h = harness({ scrub: (t) => t.replaceAll("hunter2", "[vault:pw]") });
    h.lifecycle.emit("user_message", { sessionId: SID, text: "use hunter2 for the demo login", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "tool_result", output: "SECRET TOOL OUTPUT" } });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "subagent says", parentToolUseId: "a1" } });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "Set it up." } });
    h.lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "codex" });
    await flush();
    const prompt = h.calls[0]!.prompt;
    expect(prompt).not.toContain("hunter2");
    expect(prompt).toContain("[vault:pw]");
    expect(prompt).not.toContain("SECRET TOOL OUTPUT");
    expect(prompt).not.toContain("subagent says");
  });

  test("a turn that called a vault tool gets no suggestion", async () => {
    const h = harness();
    h.lifecycle.emit("user_message", { sessionId: SID, text: "log me in", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "tool_use", tool: "mcp__ppm-sessions__vault_read", input: {} } });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "Logged in." } });
    h.lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "codex" });
    await flush();
    expect(h.calls).toHaveLength(0);
    expect(h.svc.lastSkip.get(SID)).toBe("vault");
  });

  test("Claude native: shown under the same rules, no one-shot, not charged", async () => {
    const h = harness({ settings: { claude_native: true }, live: { providerId: "claude" } });
    h.turn("fix it", "Done.");
    h.svc.nativeSuggestion(SID, "run the tests");
    await flush();
    expect(h.calls).toHaveLength(0);
    expect(h.svc.current(SID)?.source).toBe("native");
    expect(h.budget.spentToday()).toBe(0);
  });

  test("Claude native arriving before its turn is handled is still used", async () => {
    const h = harness({ settings: { claude_native: true }, live: { providerId: "claude" } });
    h.lifecycle.emit("user_message", { sessionId: SID, text: "fix it", origin: "ws", imageCount: 0, projectName: "p", providerId: "claude" });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "Done." } });
    h.svc.nativeSuggestion(SID, "commit this");
    h.lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "claude" });
    await flush();
    expect(h.svc.current(SID)?.text).toBe("commit this");
  });

  test("Claude native on an automated turn is dropped", async () => {
    const h = harness({ settings: { claude_native: true }, live: { providerId: "claude", turnOrigin: "watch" } });
    h.turn("watch", "news", {}, "watch");
    h.svc.nativeSuggestion(SID, "commit this");
    await flush();
    expect(h.svc.current(SID)).toBeNull();
  });

  test("a turn that read the vault is not context for the next one", async () => {
    const h = harness();
    h.lifecycle.emit("user_message", { sessionId: SID, text: "what is my bank PIN", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "tool_use", tool: "vault_read", input: {} } });
    h.lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "It is 4 8 1 5." } });
    h.lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "codex" });
    h.turn("now fix the parser", "Fixed.");
    await flush();
    expect(h.calls).toHaveLength(1);
    expect(h.calls[0]!.prompt).not.toContain("4 8 1 5");
    expect(h.calls[0]!.prompt).not.toContain("bank PIN");
    expect(h.calls[0]!.prompt).toContain("fix the parser");
  });

  test("while off, nothing of a chat is kept", async () => {
    let on = false;
    const h = harness();
    const lifecycle = createChatLifecycle();
    const svc = new NextMessageSuggestionService({
      on: (n, fn) => lifecycle.on(n, fn as never), settings: () => resolveSuggestionSettings({ enabled: on }),
      liveState: () => ({ phase: "idle", running: false, projectName: "p", providerId: "codex", queuedCards: 0, turnOrigin: "ws", turnId: "t1" }),
      hasBackgroundWork: () => false, sessionFacts: () => ({ planMode: false, design: false }),
      provider: (id) => id === "claude" ? { id, completeOnce: async (i) => { h.calls.push(i); return { text: "<next>ok go</next>", inputTokens: 1, outputTokens: 1 }; } } : undefined,
      publish: () => {}, scrub: (t) => t, heldSecretIn: () => false, memoryShort: async () => false,
      budget: new SuggestionBudget(memoryBudgetStore()), log: { info() {}, warn() {}, debug() {} },
      now: () => (on ? 10_000 : 0),
    });
    svc.start();
    lifecycle.emit("user_message", { sessionId: SID, text: "early secret plan", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "noted" } });
    lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "codex" });
    on = true;
    lifecycle.emit("user_message", { sessionId: SID, text: "fix it", origin: "ws", imageCount: 0, projectName: "p", providerId: "codex" });
    lifecycle.emit("stream", { sessionId: SID, event: { type: "text", content: "Done." } });
    lifecycle.emit("turn_ended", { sessionId: SID, outcome: "done", projectName: "p", providerId: "codex" });
    await flush();
    expect(h.calls).toHaveLength(1);
    expect(h.calls[0]!.prompt).not.toContain("early secret plan");
  });

  test("a chat renamed while its call runs gets the suggestion under its new id", async () => {
    let release!: () => void;
    const h = harness({ answer: () => new Promise((r) => { release = () => r({ text: "<next>commit this</next>", inputTokens: 1, outputTokens: 1 }); }) });
    h.turn("fix it", "Done.");
    await flush();
    h.lifecycle.emit("migrated", { oldSessionId: SID, newSessionId: "s-new" });
    release();
    await flush();
    expect(h.svc.current("s-new")?.text).toBe("commit this");
    expect(h.published.at(-1)?.sessionId).toBe("s-new");
  });

  test("a Claude-native suggestion arriving while the next turn runs is dropped", async () => {
    const h = harness({ settings: { claude_native: true }, live: { providerId: "claude" } });
    h.setLive({ running: true });
    h.svc.nativeSuggestion(SID, "stale one");
    h.setLive({ running: false });
    h.turn("next", "answer");
    await flush();
    expect(h.svc.current(SID)).toBeNull();
  });

  test("a renamed chat keeps its suggestion", async () => {
    const h = harness();
    h.turn("fix it", "Done.");
    await flush();
    h.lifecycle.emit("migrated", { oldSessionId: SID, newSessionId: "s-2" });
    expect(h.svc.current("s-2")?.text).toBe("run the tests");
    expect(h.svc.current(SID)).toBeNull();
  });
});
