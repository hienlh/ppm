import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import "../../../../test-setup.ts";
import { mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getDb, setSessionMigratedTo } from "../../../../../src/services/db.service.ts";
import { createChatLifecycle, type ChatLifecycle, type ChatLifecycleEvents } from "../../../../../src/services/chat-control/chat-lifecycle.ts";
import type { LiveChatState } from "../../../../../src/services/chat-control/chat-control.ts";
import type { MemoryWait } from "../../../../../src/services/memory-guard/memory-waits.ts";
import type { DeliverOutcome } from "../../../../../src/services/ppm-tasks/ppm-tasks-deliver.ts";
import { createTask, updateTask } from "../../../../../src/services/ppm-tasks/ppm-tasks.service.ts";
import { enableOnManagerAssigned } from "../../../../../src/services/ppm-tasks/ppm-tasks-projects.service.ts";
import { createChildCheckRunner, type ChildCheckEnv } from "../../../../../src/services/ppm-tasks/child-check/child-check-runner.ts";
import {
  MEMORY_WAIT_ALERT_MS, MEMORY_WAIT_REPEAT_MS, WAKE_ANSWER_MS, type ChatTarget, type MemoryWaitNews,
} from "../../../../../src/services/ppm-tasks/child-check/child-chat-alerts.ts";
import { liveChatTarget } from "../../../../../src/services/ppm-tasks/child-check/child-chat-target.ts";
import { recordSpawn } from "../../../../../src/services/session-collab/session-links.service.ts";
import { chatOf, freshProject, PROJECT_PATH, USER, type Fixture } from "../ppm-tasks-fixture.ts";

const MIN = 60_000;
const T0 = Date.parse("2026-12-09T17:00:00Z");
const MANAGER = "manager-chat-1";
const CHILD = "child-chat-1";

let f: Fixture;
let dir: string;
let file: string;
let clock: number;
let live: LiveChatState | null;
let lifecycle: ChatLifecycle;
let wakes: Array<{ at: number; projectKey: string; lines: string[] }>;
let wakeAnswer: DeliverOutcome;
let cards: Array<{ title: string; body: string; tasks: unknown[] }>;
let news: MemoryWaitNews[];
let waits: MemoryWait[];
let targets: Map<string, ChatTarget>;
let runner: ReturnType<typeof createChildCheckRunner> | null;

function env(over: Partial<ChildCheckEnv> = {}): ChildCheckEnv {
  return {
    now: () => clock,
    liveState: () => live,
    sessionExists: () => true,
    providerOf: () => "claude",
    chatTitle: () => "Child chat",
    locate: async () => ({ path: file, subagentsDir: join(dir, "subagents") }),
    subagentActivity: async () => null,
    wake: async (projectKey, lines) => { wakes.push({ at: clock, projectKey, lines }); return wakeAnswer; },
    postCard: (_k, _n, _m, title, body, tasks) => { cards.push({ title, body, tasks }); },
    emit: () => {},
    lifecycle,
    chatTarget: (id) => targets.get(id) ?? null,
    memoryWaits: async () => waits,
    freeMB: async () => 7.5 * 1024,
    tellAssistant: (n) => { news.push(...n); },
    ...over,
  };
}

function start(over: Partial<ChildCheckEnv> = {}) {
  runner = createChildCheckRunner(env(over));
  runner.start();
  return runner;
}

const target = (o: Partial<ChatTarget> = {}): ChatTarget => ({
  projectKey: f.projectKey, projectName: "demo", managed: true, task: null, chatTitle: "Build the release", ...o,
});

function turnEnded(o: Partial<ChatLifecycleEvents["turn_ended"]> = {}): void {
  lifecycle.emit("turn_ended", { sessionId: CHILD, outcome: "failed", error: "Claude Code process exited with code 1", projectName: "demo", providerId: "claude", ...o });
}

const wait = (o: Partial<MemoryWait> = {}): MemoryWait => ({
  sessionId: CHILD, projectName: "demo", providerId: "claude", freeGB: 12, note: "run the full tsc", since: T0, expiresAt: T0 + 4 * 60 * MIN, ...o,
});

/** A task handed off to the child at T0, its transcript last written a minute later. */
function handOff(title: string) {
  const t = createTask({ projectKey: f.projectKey, title }, USER);
  const task = updateTask(t.id, { workingSessionId: chatOf(CHILD) }, t.revision, USER);
  getDb().query("UPDATE tasks SET handed_off_at = ? WHERE id = ?").run(T0, task.id);
  writeFileSync(file, `${JSON.stringify({ type: "assistant", timestamp: new Date(T0 + MIN).toISOString(), message: { content: [{ type: "text", text: "Working." }] } })}\n`);
  utimesSync(file, (T0 + MIN) / 1000, (T0 + MIN) / 1000);
  return task;
}

async function tickAt(at: number): Promise<void> {
  clock = at;
  await runner!.tick();
}

beforeEach(() => {
  f = freshProject();
  getDb().query(
    "INSERT INTO manager_chats (project_key, project_path, session_id, provider_id, assigned_by, assigned_at) VALUES (?, ?, ?, 'claude', 'user', 1)",
  ).run(f.projectKey, PROJECT_PATH, MANAGER);
  enableOnManagerAssigned(f.projectKey, PROJECT_PATH);
  dir = mkdtempSync(join(tmpdir(), "ppm-chat-alerts-"));
  file = join(dir, "child.jsonl");
  writeFileSync(file, "");
  clock = T0;
  live = null;
  lifecycle = createChatLifecycle();
  wakes = [];
  wakeAnswer = { ok: true, sessionId: MANAGER, delivered: "started" };
  cards = [];
  news = [];
  waits = [];
  targets = new Map([[CHILD, target()]]);
  runner = null;
});
afterEach(() => {
  runner?.stop();
  rmSync(dir, { recursive: true, force: true });
});

describe("a failed turn of a manager's chat", () => {
  it("wakes the manager once at the next tick, naming the chat and the error", async () => {
    start();
    turnEnded();
    await tickAt(T0 + MIN);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.projectKey).toBe(f.projectKey);
    expect(wakes[0]!.lines[0]).toBe(
      `- chat "Build the release" (${CHILD}): its turn failed (an error: Claude Code process exited with code 1); it stopped there and nothing will restart it`,
    );
    await tickAt(T0 + 2 * MIN);
    await tickAt(T0 + 60 * MIN);
    expect(wakes).toHaveLength(1);
  });

  it("is told once more if it fails again after the nudge, then not again until a turn ends normally", async () => {
    start();
    turnEnded();
    await tickAt(T0 + MIN);
    turnEnded();
    await tickAt(T0 + 2 * MIN);
    turnEnded();
    await tickAt(T0 + 3 * MIN);
    expect(wakes).toHaveLength(2);
    turnEnded({ outcome: "done" });
    turnEnded();
    await tickAt(T0 + 4 * MIN);
    expect(wakes).toHaveLength(3);
  });

  it("is not told for a chat the manager did not hand work to, nor for an Assistant session", async () => {
    targets.set(CHILD, target({ managed: false }));
    targets.set("assistant-session-1", undefined as never);
    start();
    turnEnded();
    turnEnded({ sessionId: "assistant-session-1" });
    await tickAt(T0 + MIN);
    expect(wakes).toEqual([]);
  });

  it("is not told when the user stopped the turn or the provider was only busy", async () => {
    start();
    turnEnded({ outcome: "stopped", cancelledBy: "ws" });
    turnEnded({ error: "429 rate limit exceeded" });
    turnEnded({ turnStillRunning: true });
    await tickAt(T0 + MIN);
    expect(wakes).toEqual([]);
  });

  it("is dropped when someone writes to the chat before the tick", async () => {
    start();
    turnEnded();
    lifecycle.emit("user_message", { sessionId: CHILD, text: "go on", origin: "ws", imageCount: 0, projectName: "demo", providerId: "claude" });
    await tickAt(T0 + MIN);
    expect(wakes).toEqual([]);
  });

  it("asks a busy manager again at the next tick", async () => {
    wakeAnswer = { ok: false, reason: "busy", error: "busy" };
    start();
    turnEnded();
    await tickAt(T0 + MIN);
    wakeAnswer = { ok: true, sessionId: MANAGER, delivered: "started" };
    await tickAt(T0 + 2 * MIN);
    await tickAt(T0 + 3 * MIN);
    expect(wakes).toHaveLength(2);
    expect(wakes[1]!.lines[0]).toContain("its turn failed");
  });

  it("of a handed-off task is told with the task, and the checker then says nothing more about it", async () => {
    const task = handOff("Ship 0.27.2");
    targets.set(CHILD, target({ task: { id: task.id, number: task.number, title: task.title, projectKey: f.projectKey } }));
    start();
    turnEnded();
    await tickAt(T0 + 2 * MIN);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toContain('demo/1 "Ship 0.27.2" — chat "Build the release"');
    expect(wakes[0]!.lines[0]).toContain("its turn failed");
    // Idle with no result: the checker would say "went idle" from here, about the same stop.
    for (let at = T0 + 3 * MIN; at <= T0 + 4 * 60 * MIN; at += MIN) await tickAt(at);
    expect(wakes).toHaveLength(1);
  });

  it("stays quiet about 'went idle' after it, but not about a stall once the manager nudged it", async () => {
    const task = handOff("Ship 0.27.2");
    start();
    turnEnded();
    await tickAt(T0 + 2 * MIN);
    expect(wakes).toHaveLength(1);
    // The manager nudges; the new turn runs and then writes nothing for a whole interval.
    lifecycle.emit("user_message", { sessionId: CHILD, text: "retry", origin: "session", imageCount: 0, projectName: "demo", providerId: "claude" });
    live = { phase: "streaming", running: true, projectName: "demo", providerId: "claude", queuedCards: 0 };
    for (let at = T0 + 3 * MIN; at <= T0 + 40 * MIN; at += MIN) await tickAt(at);
    expect(wakes).toHaveLength(2);
    expect(wakes[1]!.lines[0]).toContain(`demo/${task.number}`);
    expect(wakes[1]!.lines[0]).toContain("stalled, no new output");
  });

  it("goes on a card when the manager cannot be woken", async () => {
    wakeAnswer = { ok: false, reason: "budget", error: "used" };
    start();
    turnEnded();
    await tickAt(T0 + MIN);
    expect(cards).toHaveLength(1);
    expect(cards[0]!.title).toBe("1 handed-off chat needs a look");
    expect(cards[0]!.body).toContain("its turn failed");
    expect(cards[0]!.tasks).toEqual([]);
    await tickAt(T0 + 2 * MIN);
    expect(cards).toHaveLength(1);
  });
});

describe("a memory wait that lasts", () => {
  it("is told to the manager and the Assistant once, at 30 minutes, with what it needs and what is free", async () => {
    waits = [wait()];
    start();
    await tickAt(T0 + MEMORY_WAIT_ALERT_MS - MIN);
    expect(wakes).toEqual([]);
    expect(news).toEqual([]);
    await tickAt(T0 + MEMORY_WAIT_ALERT_MS);
    const line = `waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now; its note: 'run the full tsc'`;
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toBe(`- chat "Build the release" (${CHILD}): ${line}`);
    expect(news).toEqual([{ key: `memwait:${CHILD}:${T0}:1`, sessionId: CHILD, projectName: "demo", text: `Chat "Build the release" (${CHILD}): ${line}`, at: T0 + MEMORY_WAIT_ALERT_MS }]);
    for (let at = T0 + MEMORY_WAIT_ALERT_MS + MIN; at < T0 + 3 * 60 * MIN; at += 10 * MIN) await tickAt(at);
    expect(wakes).toHaveLength(1);
    expect(news).toHaveLength(1);
  });

  it("asked again right after it was woken is one wait: told again only past an hour in all, then never", async () => {
    waits = [wait()];
    start();
    await tickAt(T0 + 30 * MIN);
    await tickAt(T0 + 40 * MIN);
    waits = [];
    await tickAt(T0 + 42 * MIN);
    waits = [wait({ since: T0 + 45 * MIN })];
    await tickAt(T0 + MEMORY_WAIT_REPEAT_MS - MIN);
    expect(wakes).toHaveLength(1);
    await tickAt(T0 + MEMORY_WAIT_REPEAT_MS);
    expect(wakes).toHaveLength(2);
    expect(wakes[1]!.lines[0]).toContain("for 60 min");
    expect(news).toHaveLength(2);
    waits = [wait({ since: T0 + 65 * MIN })];
    for (let at = T0 + 66 * MIN; at < T0 + 5 * 60 * MIN; at += 10 * MIN) await tickAt(at);
    expect(wakes).toHaveLength(2);
    expect(news).toHaveLength(2);
  });

  it("of a handed-off task's chat goes on a card after the manager stayed busy for 15 ticks", async () => {
    const task = handOff("Run the tests");
    targets.set(CHILD, target({ task: { id: task.id, number: task.number, title: task.title, projectKey: f.projectKey } }));
    wakeAnswer = { ok: false, reason: "busy", error: "busy" };
    waits = [wait()];
    start();
    for (let at = T0 + 30 * MIN; at <= T0 + 46 * MIN; at += MIN) await tickAt(at);
    expect(cards).toHaveLength(1);
    expect(cards[0]!.body).toContain("busy for 15 minutes");
    expect(cards[0]!.body).toContain("waiting for free memory");
  });

  it("of a chat that is not the manager's is news for the Assistant only", async () => {
    targets.set(CHILD, target({ managed: false }));
    waits = [wait({ note: undefined })];
    start();
    await tickAt(T0 + 30 * MIN);
    expect(wakes).toEqual([]);
    expect(news).toHaveLength(1);
    expect(news[0]!.text).toBe(`Chat "Build the release" (${CHILD}): waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now`);
  });

  it("keeps a handed-off chat from being reported as 'went idle' while it waits", async () => {
    const task = handOff("Run the tests");
    // The wait is short: the chat alerts say nothing yet, and the checker must not either.
    waits = [wait({ since: T0 + 2 * MIN })];
    start();
    await tickAt(T0 + 31 * MIN);
    expect(wakes).toEqual([]);
    const row = getDb().query("SELECT state FROM task_child_checks WHERE task_id = ?").get(task.id) as { state: string };
    expect(row.state).toBe("running");
    // Just woken: its wake message is on the way, so it is still not idle.
    waits = [];
    let woken = true;
    runner!.stop();
    start({ recentlyWoken: () => woken });
    await tickAt(T0 + 32 * MIN);
    expect(wakes).toEqual([]);
    // Woken a while ago, and idle again with no result: now it went idle.
    woken = false;
    await tickAt(T0 + 33 * MIN);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toContain("finished without a result (went idle)");
  });
});

describe("a wake no turn answers", () => {
  const woken = (o: Partial<ChatLifecycleEvents["woken"]> = {}) =>
    lifecycle.emit("woken", { sessionId: CHILD, kind: "memory", detail: "memory came back (12 GB free asked)", projectName: "demo", providerId: "claude", ...o });

  it("is told to the manager once, 5 minutes after the wake", async () => {
    start();
    woken();
    await tickAt(T0 + WAKE_ANSWER_MS - MIN);
    expect(wakes).toEqual([]);
    await tickAt(T0 + WAKE_ANSWER_MS);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toBe(
      `- chat "Build the release" (${CHILD}): PPM woke it 5 min ago (memory came back (12 GB free asked)) and no turn has answered; it may be stuck`,
    );
    for (let at = T0 + WAKE_ANSWER_MS + MIN; at < T0 + 60 * MIN; at += 5 * MIN) await tickAt(at);
    woken();
    await tickAt(T0 + 70 * MIN);
    expect(wakes).toHaveLength(1);
  });

  it("is answered by the turn that ends after it, a card, or a turn still running at the deadline", async () => {
    start();
    woken();
    turnEnded({ outcome: "done" });
    woken({ sessionId: "other-chat-1" });
    targets.set("other-chat-1", target());
    lifecycle.emit("approval_shown", { sessionId: "other-chat-1", card: { requestId: "r1", tool: "AskUserQuestion", input: {}, isQuestion: true } as never, projectName: "demo", providerId: "claude" });
    await tickAt(T0 + 6 * MIN);
    expect(wakes).toEqual([]);
    woken();
    live = { phase: "streaming", running: true, projectName: "demo", providerId: "claude", queuedCards: 0 };
    await tickAt(T0 + 12 * MIN);
    expect(wakes).toEqual([]);
    live = null;
    turnEnded({ outcome: "done" });
    await tickAt(T0 + 13 * MIN);
    expect(wakes).toEqual([]);
  });

  it("queued behind a running turn is not answered by that turn's end", async () => {
    start();
    woken({ queued: true });
    turnEnded({ outcome: "done" });
    await tickAt(T0 + 5 * MIN);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toContain("no turn has answered");
  });

  it("queued while the running turn was ending is answered by its own turn", async () => {
    start();
    // The memory guard sent at T0; the turn it queued behind ended before the send returned.
    turnEnded({ outcome: "done" });
    woken({ queued: true, sentAt: T0 });
    turnEnded({ outcome: "done" });
    await tickAt(T0 + 10 * MIN);
    expect(wakes).toEqual([]);
  });

  it("queued behind a long turn gets its 5 minutes from that turn's end", async () => {
    start();
    woken({ queued: true, sentAt: T0 });
    clock = T0 + 8 * MIN;
    turnEnded({ outcome: "done" });
    await tickAt(T0 + 8 * MIN);
    await tickAt(T0 + 12 * MIN);
    expect(wakes).toEqual([]);
    await tickAt(T0 + 13 * MIN);
    expect(wakes).toHaveLength(1);
  });

  it("is answered under the id its provider renamed the chat to", async () => {
    start();
    woken();
    lifecycle.emit("migrated", { oldSessionId: CHILD, newSessionId: "renamed-chat-1" });
    turnEnded({ sessionId: "renamed-chat-1", outcome: "done" });
    targets.set("renamed-chat-1", target());
    await tickAt(T0 + 10 * MIN);
    expect(wakes).toEqual([]);
  });

  it("of a background task is told too, except right after the user stopped the chat", async () => {
    start();
    turnEnded({ outcome: "stopped", cancelledBy: "ws" });
    woken({ kind: "background", detail: "its background task `sleep 7200` ended (killed)" });
    await tickAt(T0 + 6 * MIN);
    expect(wakes).toEqual([]);
    clock = T0 + 10 * MIN;
    woken({ kind: "background", detail: "its background task `sleep 7200` ended (killed)" });
    await tickAt(T0 + 15 * MIN);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toContain("its background task `sleep 7200` ended (killed) 5 min ago and no turn has answered; it may be stuck");
  });

  it("of a chat the manager did not hand work to is not told", async () => {
    targets.set(CHILD, target({ managed: false }));
    start();
    woken();
    await tickAt(T0 + 10 * MIN);
    expect(wakes).toEqual([]);
  });

  it("a turn that fails after the wake is told as the failure, not twice", async () => {
    start();
    woken();
    turnEnded();
    await tickAt(T0 + 6 * MIN);
    expect(wakes).toHaveLength(1);
    expect(wakes[0]!.lines[0]).toContain("its turn failed");
  });
});

describe("liveChatTarget", () => {
  it("is the manager's when it opened the chat (through another) or the chat works an open task", () => {
    chatOf(MANAGER);
    chatOf("middle-chat-1");
    chatOf(CHILD);
    chatOf("user-chat-1");
    recordSpawn("middle-chat-1", MANAGER);
    recordSpawn(CHILD, "middle-chat-1");
    expect(liveChatTarget(CHILD)).toMatchObject({ projectKey: f.projectKey, managed: true, task: null });
    expect(liveChatTarget("user-chat-1")!.managed).toBe(false);
    expect(liveChatTarget(MANAGER)!.managed).toBe(false);
    const t = createTask({ projectKey: f.projectKey, title: "Fix it" }, USER);
    updateTask(t.id, { workingSessionId: "user-chat-1" }, t.revision, USER);
    expect(liveChatTarget("user-chat-1")).toMatchObject({ managed: true, task: { id: t.id, title: "Fix it" } });
    expect(liveChatTarget("unknown-chat-9")).toBeNull();
  });

  it("finds the task of a chat that was renamed after the task named it", () => {
    chatOf("draft-chat-01");
    const t = createTask({ projectKey: f.projectKey, title: "Port it" }, USER);
    updateTask(t.id, { workingSessionId: "draft-chat-01" }, t.revision, USER);
    chatOf("thread-chat-01");
    setSessionMigratedTo("draft-chat-01", "thread-chat-01");
    expect(liveChatTarget("thread-chat-01")).toMatchObject({ managed: true, task: { id: t.id } });
  });
});
