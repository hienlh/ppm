/**
 * A chat's new permission mode reaches its live subprocess at once, a running turn included: the
 * mode picker (`set_permission_mode`), a message carrying another mode, and `applyChatPermissionMode`
 * (session_set_mode, `ppm chat mode`) all hand it to `setLivePermissionMode`. A provider that can
 * only change mode between turns stops the turn at a safe point and asks for a continue
 * (`mode_continue`), which the chat sends as PPM's own message, origin `mode_change`.
 */
import { afterEach, beforeAll, expect, it } from "bun:test";
import "../../test-setup.ts";
import { chatService } from "../../../src/services/chat.service.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { applyChatPermissionMode, chatTargetMode, chatWebSocket, getSessionTurnState, modeChangeContinueMessage } from "../../../src/server/ws/chat.ts";
import { getStoredPermissionModeAnyAlias, setSessionMetadata, setSessionPermissionMode } from "../../../src/services/db.service.ts";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { until } from "../../helpers/queued-turns-provider.ts";
import type { AIProvider, ChatEvent, LiveModeSwitch, Session, SessionConfig, SendMessageOpts } from "../../../src/providers/provider.interface.ts";

/** A provider whose stream stays open; a test feeds it events and answers mode switches. */
class LiveModeProvider implements AIProvider {
  name = "Live mode provider";
  sessions = new Map<string, Session>();
  switches: Array<{ sessionId: string; mode: string }> = [];
  pushes: string[] = [];
  queries: Array<{ message: string; opts?: SendMessageOpts }> = [];
  aborts: string[] = [];
  answer: "next_tool_call" | "safe_point" | "refuse" = "next_tool_call";
  private queue = new Map<string, ChatEvent[]>();
  private wake = new Map<string, () => void>();
  private live = new Set<string>();

  constructor(readonly id: string) {}

  emit(sessionId: string, ...events: ChatEvent[]) {
    (this.queue.get(sessionId) ?? this.queue.set(sessionId, []).get(sessionId)!).push(...events);
    this.wake.get(sessionId)?.();
  }
  async createSession(config: SessionConfig): Promise<Session> {
    const id = crypto.randomUUID();
    const s: Session = { id, providerId: this.id, title: "Test", projectName: config.projectName, projectPath: config.projectPath, createdAt: new Date().toISOString() };
    this.sessions.set(id, s);
    if (config.projectPath) setSessionMetadata(id, config.projectName, config.projectPath);
    return s;
  }
  async resumeSession(sessionId: string): Promise<Session> { return this.sessions.get(sessionId)!; }
  async listSessions() { return []; }
  async deleteSession(sessionId: string) { this.sessions.delete(sessionId); }
  async *sendMessage(sessionId: string, message: string, opts?: SendMessageOpts): AsyncIterable<ChatEvent> {
    this.queries.push({ message, opts });
    this.live.add(sessionId);
    this.emit(sessionId, { type: "text", content: `working on: ${message}` });
    try {
      while (this.live.has(sessionId)) {
        const q = this.queue.get(sessionId) ?? [];
        while (q.length) yield q.shift()!;
        await new Promise<void>((r) => this.wake.set(sessionId, r));
      }
    } finally {
      this.live.delete(sessionId);
    }
  }
  pushMessage(sessionId: string, content: string): boolean {
    if (!this.live.has(sessionId)) return false;
    this.pushes.push(content);
    this.emit(sessionId, { type: "text", content: `working on: ${content}` });
    return true;
  }
  async setLivePermissionMode(sessionId: string, mode: string): Promise<LiveModeSwitch> {
    this.switches.push({ sessionId, mode });
    if (this.answer === "refuse") return { ok: false, reason: "the CLI refused" };
    return { ok: true, takesEffect: this.answer };
  }
  abortQuery(sessionId: string, reason?: string) {
    this.aborts.push(reason ?? "");
    this.live.delete(sessionId);
    this.wake.get(sessionId)?.();
  }
  resolveApproval() {}
  hasStreamingSession(sessionId: string) { return this.live.has(sessionId); }
}

const provider = new LiveModeProvider("live-mode");
beforeAll(() => providerRegistry.register(provider));

const sockets: any[] = [];
afterEach(() => {
  for (const socket of sockets.splice(0)) chatWebSocket.close(socket);
  provider.answer = "next_tool_call";
});

function connect(sessionId: string, data: Record<string, unknown> = {}) {
  const messages: any[] = [];
  const socket = { data: { sessionId, providerHint: provider.id, ...data }, send: (json: string) => messages.push(JSON.parse(json)) };
  sockets.push(socket);
  chatWebSocket.open(socket as any);
  return {
    messages,
    send: (msg: unknown) => chatWebSocket.message(socket as any, JSON.stringify(msg)),
  };
}

/** A chat with a turn running in `mode`; `inProject` gives it a project, which Smart approvals need. */
async function runningChat(mode: string, inProject = false) {
  const projectPath = inProject ? mkdtempSync(join(tmpdir(), "ppm-live-mode-")) : undefined;
  if (projectPath) {
    const { configService } = await import("../../../src/services/config.service.ts");
    configService.set("projects", [...configService.get("projects"), { name: "live-mode", path: projectPath }] as never);
  }
  const session = await chatService.createSession(provider.id, projectPath ? { projectName: "live-mode", projectPath } : {});
  setSessionPermissionMode(session.id, mode);
  const tab = connect(session.id, projectPath ? { projectName: "live-mode" } : {});
  await tab.send({ type: "message", content: "do the work", permissionMode: mode });
  await until(() => getSessionTurnState(session.id).running && provider.hasStreamingSession(session.id), "the turn to run");
  return { id: session.id, tab };
}

it("the picker switches a running turn's subprocess, and the chat's other devices take the pick over", async () => {
  const { id, tab } = await runningChat("acceptEdits");
  const other = connect(id);
  await tab.send({ type: "set_permission_mode", mode: "bypassPermissions" });
  await until(() => provider.switches.some((s) => s.sessionId === id), "the switch");
  expect(provider.switches.filter((s) => s.sessionId === id)).toEqual([{ sessionId: id, mode: "bypassPermissions" }]);
  // What Smart approvals read for the running turn is the new mode.
  expect(chatTargetMode(id, provider.id).mode).toBe("bypassPermissions");
  expect(getStoredPermissionModeAnyAlias(id)).toBe("bypassPermissions");
  expect(other.messages.some((m) => m.type === "permission_mode_changed" && m.mode === "bypassPermissions")).toBe(true);
  expect(tab.messages.some((m) => m.type === "permission_mode_changed")).toBe(false);
  // Nothing restarted the subprocess.
  expect(provider.aborts).toEqual([]);
  // A mode that is not one changes nothing.
  await tab.send({ type: "set_permission_mode", mode: "yolo" });
  await Bun.sleep(20);
  expect(getStoredPermissionModeAnyAlias(id)).toBe("bypassPermissions");
  provider.emit(id, { type: "done", sessionId: id });
});

it("a message carrying another mode switches the subprocess before the message reaches it", async () => {
  const { id, tab } = await runningChat("bypassPermissions");
  await tab.send({ type: "message", content: "and stop asking", permissionMode: "default" });
  await until(() => provider.pushes.includes("and stop asking"), "the push");
  expect(provider.switches.filter((s) => s.sessionId === id)).toEqual([{ sessionId: id, mode: "default" }]);
  expect(chatTargetMode(id, provider.id).mode).toBe("default");
  provider.emit(id, { type: "done", sessionId: id });
});

it("applyChatPermissionMode puts the mode in force live and restarts nothing", async () => {
  const { id } = await runningChat("default");
  expect(await applyChatPermissionMode(id, "acceptEdits")).toEqual({ sessionId: id, restart: "none", live: "next_tool_call" });
  expect(provider.aborts).toEqual([]);
  provider.emit(id, { type: "done", sessionId: id });
});

it("a turn stopped at a safe point goes on with PPM's continue, in the new mode", async () => {
  provider.answer = "safe_point";
  const { id, tab } = await runningChat("acceptEdits");
  expect((await applyChatPermissionMode(id, "bypassPermissions")).live).toBe("safe_point");
  // Until the turn that keeps the old policy is over, what the chat's approvals read is the old mode.
  expect(chatTargetMode(id, provider.id).mode).toBe("acceptEdits");
  // The provider stops the turn between two tool calls, then asks for the continue.
  provider.emit(id, { type: "done", sessionId: id }, { type: "mode_applied", mode: "bypassPermissions" }, { type: "mode_continue", mode: "bypassPermissions" });
  const text = modeChangeContinueMessage("bypassPermissions");
  await until(() => provider.pushes.includes(text), "the continue");
  expect(text).toContain("Bypass permissions");
  // Every device draws it, as a message from PPM rather than one any of them typed.
  await until(() => tab.messages.some((m) => m.type === "user_message" && m.content === text), "the continue's echo");
  expect(chatTargetMode(id, provider.id).mode).toBe("bypassPermissions");
  expect(tab.messages.some((m) => m.type === "mode_continue")).toBe(false);
  provider.emit(id, { type: "done", sessionId: id });
});

it("sends no continue of its own when a message is already on its way", async () => {
  provider.answer = "safe_point";
  const { id, tab } = await runningChat("acceptEdits");
  await applyChatPermissionMode(id, "plan");
  provider.emit(id, { type: "done", sessionId: id });
  await until(() => !getSessionTurnState(id).running, "the stopped turn to end");
  await tab.send({ type: "message", content: "plan it instead" });
  provider.emit(id, { type: "mode_continue", mode: "plan" });
  await Bun.sleep(50);
  expect(provider.pushes.filter((p) => p === modeChangeContinueMessage("plan"))).toEqual([]);
  provider.emit(id, { type: "done", sessionId: id });
});

it("a script's socket or a non-viewer never moves a running turn's mode", async () => {
  const { id } = await runningChat("acceptEdits");
  for (const data of [{ origin: "scheduler" }, { nonViewer: true }]) {
    const script = connect(id, data);
    // What a script schedule's `ctx.ai.chat` sends into a chat that already exists.
    await script.send({ type: "message", content: `from ${JSON.stringify(data)}`, permissionMode: "bypassPermissions" });
    await script.send({ type: "set_permission_mode", mode: "bypassPermissions" });
  }
  await until(() => provider.pushes.filter((p) => p.startsWith("from ")).length === 2, "the script messages");
  // The running turn's next tool call is still decided in Smart: nothing switched the subprocess.
  expect(provider.switches.filter((s) => s.sessionId === id)).toEqual([]);
  expect(chatTargetMode(id, provider.id).mode).toBe("acceptEdits");
  provider.emit(id, { type: "done", sessionId: id });
});

it("a card the provider withdraws for a new mode leaves the slot, so the next turn's card shows at once", async () => {
  const { id, tab } = await runningChat("default");
  provider.emit(id, { type: "approval_request", requestId: "old-card", tool: "Bash", input: { command: "rm -rf build" } });
  await until(() => tab.messages.some((m) => m.type === "approval_request" && m.requestId === "old-card"), "the first card");
  provider.emit(id, { type: "approval_withdrawn", requestId: "old-card" });
  await until(() => tab.messages.some((m) => m.type === "approval_resolved" && m.requestId === "old-card"), "the card to go");
  // The continue's card for the same call is shown, not queued behind a card nobody can answer.
  provider.emit(id, { type: "approval_request", requestId: "new-card", tool: "Bash", input: { command: "rm -rf build" } });
  await until(() => tab.messages.some((m) => m.type === "approval_request" && m.requestId === "new-card"), "the new card shown");
  const { getSessionTurnState } = await import("../../../src/server/ws/chat.ts");
  expect(getSessionTurnState(id).running).toBe(true);
  provider.emit(id, { type: "done", sessionId: id });
});

it("a pick the subprocess cannot take restarts it once the running turn is over", async () => {
  provider.answer = "refuse";
  const { id, tab } = await runningChat("bypassPermissions");
  await tab.send({ type: "set_permission_mode", mode: "default" });
  await until(() => provider.switches.some((s) => s.sessionId === id), "the switch attempt");
  // The running turn keeps its subprocess; the restart waits for it to end.
  expect(provider.aborts).toEqual([]);
  provider.emit(id, { type: "done", sessionId: id });
  await until(() => provider.aborts.length > 0, "the restart at the first idle moment");
  expect(getStoredPermissionModeAnyAlias(id)).toBe("default");
});

it("a script's socket keeps a chat's stored mode, so a tab opened later does not take its Bypass", async () => {
  const { id } = await runningChat("acceptEdits");
  const script = connect(id, { origin: "scheduler" });
  await script.send({ type: "message", content: "from the script", permissionMode: "bypassPermissions" });
  await until(() => provider.pushes.includes("from the script"), "the script message");
  expect(getStoredPermissionModeAnyAlias(id)).toBe("acceptEdits");
  // What a tab opened now (a reconnect, another device) is greeted with, and would send back.
  const later = connect(id);
  await until(() => later.messages.some((m) => "permissionMode" in m), "the greeting");
  expect(later.messages.find((m) => "permissionMode" in m)?.permissionMode).toBe("acceptEdits");
  provider.emit(id, { type: "done", sessionId: id });
});

it("a script's socket still gives the mode to a chat it opens", async () => {
  const session = await chatService.createSession(provider.id, {});
  const script = connect(session.id, { origin: "scheduler" });
  await script.send({ type: "message", content: "first words", permissionMode: "plan" });
  await until(() => provider.queries.some((q) => q.message === "first words"), "the chat's first turn");
  expect(getStoredPermissionModeAnyAlias(session.id)).toBe("plan");
  provider.emit(session.id, { type: "done", sessionId: session.id });
});

it("changing back while a stop is pending reaches the provider, and the lower mode is what applies", async () => {
  provider.answer = "safe_point";
  const { id } = await runningChat("default");
  await applyChatPermissionMode(id, "bypassPermissions");
  // The running turn still keeps Ask; going back to Ask must still be handed down.
  expect(chatTargetMode(id, provider.id).mode).toBe("default");
  await applyChatPermissionMode(id, "default");
  expect(provider.switches.filter((s) => s.sessionId === id).map((s) => s.mode)).toEqual(["bypassPermissions", "default"]);
  provider.emit(id, { type: "done", sessionId: id }, { type: "mode_applied", mode: "default" });
  await until(() => !getSessionTurnState(id).running, "the turn's end");
  expect(chatTargetMode(id, provider.id).mode).toBe("default");
});

it("no card for a request withdrawn while Smart approvals were still checking it", async () => {
  const { id, tab } = await runningChat("default", true);
  // `npm test` is no hard limit, so Ask checks it asynchronously before any card; the withdrawal
  // lands while that check runs.
  provider.emit(id,
    { type: "approval_request", requestId: "checked-card", tool: "Bash", input: { command: "npm test" } },
    { type: "approval_withdrawn", requestId: "checked-card" });
  await Bun.sleep(400);
  expect(tab.messages.some((m) => m.type === "approval_request" && m.requestId === "checked-card")).toBe(false);
  // The slot is free: the next card shows at once.
  provider.emit(id, { type: "approval_request", requestId: "next-card", tool: "Bash", input: { command: "rm -rf build" } });
  await until(() => tab.messages.some((m) => m.type === "approval_request" && m.requestId === "next-card"), "the next card");
  provider.emit(id, { type: "done", sessionId: id });
});
