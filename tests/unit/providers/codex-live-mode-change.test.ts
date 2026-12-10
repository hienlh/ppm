import { describe, it, expect } from "bun:test";
import { CodexAppServerProvider } from "../../../src/providers/codex-app-server/codex-provider.ts";
import { atSafePoint, codexTurnPolicy, needsRespawnForMode } from "../../../src/providers/codex-app-server/codex-mode-switch.ts";
import { permissionModeToCodex } from "../../../src/providers/codex-app-server/codex-permission-map.ts";

const tick = () => new Promise((r) => setTimeout(r, 0));

interface SentRequest { method: string; params: any }

/** A live session on a recording client, as `codex-turn-queue.test.ts` builds one. */
function makeLive(provider: any, sessionId: string, mode = "acceptEdits") {
  const sent: SentRequest[] = [];
  const pushed: any[] = [];
  const responses: Array<{ id: unknown; result: unknown }> = [];
  const live: any = {
    client: {
      isClosed: false,
      close() { this.isClosed = true; },
      respond(id: unknown, result: unknown) { responses.push({ id, result }); },
      respondError() {},
      request(method: string, params: any) {
        sent.push({ method, params });
        if (method === "turn/start") return Promise.resolve({ turn: { id: "turn-1", status: "inProgress" } });
        return Promise.resolve({});
      },
    },
    threadId: sessionId,
    cwd: "/tmp",
    channel: { push: (ev: any) => pushed.push(ev), done: () => {}, iterator: null },
    permission: permissionModeToCodex(mode),
    pendingApprovals: new Map(),
    answeredCodexIds: new Set(),
    history: [], transcript: [], currentAssistant: "", currentEvents: [],
    pendingTurns: [], subagentThreadIds: new Set(), runningTools: new Set(),
  };
  provider.live.set(sessionId, live);
  return { live, sent, pushed, responses };
}

const notify = (p: any, live: any, method: string, params: Record<string, unknown> = {}) =>
  p.handleNotification(live, { method, params: { threadId: live.threadId, ...params } });
const command = (id: string) => ({ type: "commandExecution", id, command: "npm test", status: "inProgress" });
const startCommand = (p: any, live: any, id: string) => notify(p, live, "item/started", { item: command(id) });
const endCommand = (p: any, live: any, id: string) =>
  notify(p, live, "item/completed", { item: { ...command(id), status: "completed", aggregatedOutput: "ok", exitCode: 0 } });
const interrupts = (sent: SentRequest[]) => sent.filter((r) => r.method === "turn/interrupt");
const turnStarts = (sent: SentRequest[]) => sent.filter((r) => r.method === "turn/start");

async function runningTurn(p: any, sessionId: string, mode = "acceptEdits") {
  const h = makeLive(p, sessionId, mode);
  p.startTurn(h.live, "do the work");
  await tick();
  notify(p, h.live, "turn/started", { turn: { id: "turn-1" } });
  return h;
}

describe("changing a live codex chat's mode", () => {
  it("idle: the next turn starts in the new policy", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent } = makeLive(p, "idle");
    p.respawnOn = async () => {};
    expect(await p.setLivePermissionMode("idle", "bypassPermissions")).toEqual({ ok: true, takesEffect: "next_turn" });
    p.startTurn(live, "go on");
    await tick();
    expect(turnStarts(sent)[0]!.params).toMatchObject({ approvalPolicy: "never", sandboxPolicy: { type: "dangerFullAccess" } });
    expect(interrupts(sent)).toEqual([]);
    p.cleanupAll();
  });

  it("waits for a running command to finish, then stops the turn and asks the chat to go on", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, pushed } = await runningTurn(p, "busy");
    p.respawnOn = async () => {};
    startCommand(p, live, "cmd-1");

    expect(await p.setLivePermissionMode("busy", "bypassPermissions")).toEqual({ ok: true, takesEffect: "safe_point" });
    // Never cut while the command runs.
    expect(interrupts(sent)).toEqual([]);

    endCommand(p, live, "cmd-1");
    expect(interrupts(sent).map((r) => r.params)).toEqual([{ threadId: "busy", turnId: "turn-1" }]);

    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "interrupted" } });
    await tick();
    const types = pushed.map((e) => e.type);
    // The continue comes after the stopped turn's done, so the chat is idle when it is sent.
    expect(types.indexOf("mode_continue")).toBeGreaterThan(types.lastIndexOf("done"));
    expect(pushed.find((e) => e.type === "mode_continue")).toEqual({ type: "mode_continue", mode: "bypassPermissions" });

    // The continue PPM then sends runs in the new policy.
    p.pushMessage("busy", "Continue where you left off.");
    await tick();
    expect(turnStarts(sent).at(-1)!.params).toMatchObject({ approvalPolicy: "never", sandboxPolicy: { type: "dangerFullAccess" } });
    p.cleanupAll();
  });

  it("stops at once when the only open call waits for its approval, declining it", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, responses, pushed } = await runningTurn(p, "waiting");
    startCommand(p, live, "cmd-2");
    p.handleServerRequest(live, { id: 77, method: "item/commandExecution/requestApproval", params: { threadId: "waiting", turnId: "turn-1", itemId: "cmd-2", command: "rm -rf build" } });
    expect(live.pendingApprovals.size).toBe(1);
    const card = pushed.find((e) => e.type === "approval_request");

    await p.setLivePermissionMode("waiting", "bypassPermissions");
    // The chat is told the card is gone, so it leaves the approval slot.
    expect(pushed.filter((e) => e.type === "approval_withdrawn")).toEqual([{ type: "approval_withdrawn", requestId: card.requestId }]);
    expect(interrupts(sent)).toHaveLength(1);
    // The card's call never ran; the chat asks again, in the new mode.
    expect(live.pendingApprovals.size).toBe(0);
    expect(responses.map((r) => r.id)).toEqual([77]);
    p.cleanupAll();
  });

  it("lets a message the user queued continue the chat instead of PPM's own", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, pushed } = await runningTurn(p, "queued");
    p.pushMessage("queued", "and then this", { priority: "later" });
    await p.setLivePermissionMode("queued", "default");
    expect(interrupts(sent)).toHaveLength(1);

    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "interrupted" } });
    await tick();
    expect(pushed.some((e) => e.type === "mode_continue")).toBe(false);
    const next = turnStarts(sent).at(-1)!.params;
    expect(next.input.at(-1).text).toBe("and then this");
    expect(next).toMatchObject({ approvalPolicy: "untrusted", sandboxPolicy: { type: "readOnly" } });
    p.cleanupAll();
  });

  it("sends no continue when the turn ended by itself before a safe point came", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, pushed } = await runningTurn(p, "ended");
    startCommand(p, live, "cmd-3");
    await p.setLivePermissionMode("ended", "plan");
    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "completed" } });
    await tick();
    expect(interrupts(sent)).toEqual([]);
    expect(pushed.some((e) => e.type === "mode_continue")).toBe(false);
    p.cleanupAll();
  });

  it("while a spawned agent runs, says the mode waits for it, and stops only once it is done", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, pushed } = await runningTurn(p, "agent", "bypassPermissions");
    p.respawnOn = async () => {};
    const agent = (kind: string) => ({ type: "subAgentActivity", id: `item-${kind}`, agentThreadId: "child-1", agentPath: "researcher", kind });
    notify(p, live, "item/started", { item: agent("started") });

    expect(await p.setLivePermissionMode("agent", "default")).toEqual({ ok: true, takesEffect: "safe_point", waitingFor: "agent" });
    // Nothing is cut while the agent works, and the chat is told the turn keeps its old mode.
    expect(interrupts(sent)).toEqual([]);
    expect(pushed.find((e) => e.type === "status_update")?.message).toContain("once the running agent finishes");
    expect(pushed.some((e) => e.type === "mode_applied")).toBe(false);

    notify(p, live, "item/completed", { item: agent("completed") });
    expect(interrupts(sent)).toHaveLength(1);
    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "interrupted" } });
    await tick();
    const types = pushed.map((e) => e.type);
    expect(types.indexOf("mode_applied")).toBeGreaterThan(types.lastIndexOf("done"));
    expect(types.indexOf("mode_continue")).toBeGreaterThan(types.indexOf("mode_applied"));
    p.cleanupAll();
  });

  it("puts the mode in force when the turn ends by itself before any safe point", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, pushed } = await runningTurn(p, "self-ended");
    startCommand(p, live, "cmd-9");
    await p.setLivePermissionMode("self-ended", "default");
    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "completed" } });
    await tick();
    expect(pushed.filter((e) => e.type === "mode_applied")).toEqual([{ type: "mode_applied", mode: "default" }]);
    expect(pushed.some((e) => e.type === "mode_continue")).toBe(false);
    p.cleanupAll();
  });

  it("closes the session when it cannot be restarted out of unchecked Bypass, mid-turn and idle", async () => {
    const p: any = new CodexAppServerProvider();
    const failing = async () => { throw new Error("no rollout found"); };
    const busy = await runningTurn(p, "fail-busy", "bypassPermissions");
    p.respawnOn = failing;
    await p.setLivePermissionMode("fail-busy", "default");
    notify(p, busy.live, "turn/completed", { turn: { id: "turn-1", status: "interrupted" } });
    await tick();
    await tick();
    expect(busy.pushed.some((e) => e.type === "error" && /could not be restarted/.test(e.message))).toBe(true);
    expect(busy.pushed.some((e) => e.type === "mode_continue")).toBe(false);
    expect(p.live.has("fail-busy")).toBe(false);

    const idle = makeLive(p, "fail-idle", "bypassPermissions");
    expect((await p.setLivePermissionMode("fail-idle", "acceptEdits")).ok).toBe(false);
    expect(p.live.has("fail-idle")).toBe(false);
    expect(idle.live.client.isClosed).toBe(true);
    p.cleanupAll();
  });

  it("a change made back before the stop cancels it: the turn goes on in the mode it already has", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, pushed } = await runningTurn(p, "back", "default");
    p.respawnOn = async () => { throw new Error("no respawn expected"); };
    startCommand(p, live, "cmd-b");
    expect((await p.setLivePermissionMode("back", "bypassPermissions")).takesEffect).toBe("safe_point");
    expect(await p.setLivePermissionMode("back", "default")).toEqual({ ok: true, takesEffect: "next_tool_call" });
    endCommand(p, live, "cmd-b");
    expect(interrupts(sent)).toEqual([]);
    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "completed" } });
    await tick();
    expect(pushed.some((e) => e.type === "mode_applied" || e.type === "mode_continue")).toBe(false);
    p.pushMessage("back", "next");
    await tick();
    expect(turnStarts(sent).at(-1)!.params).toMatchObject({ approvalPolicy: "untrusted", sandboxPolicy: { type: "readOnly" } });
    p.cleanupAll();
  });

  it("up then down in one turn ends in the lower mode, after the stop was already asked for too", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, sent, pushed } = await runningTurn(p, "updown", "default");
    p.respawnOn = async () => {};
    // Up to Bypass with no command running: the turn is interrupted at once.
    await p.setLivePermissionMode("updown", "bypassPermissions");
    expect(interrupts(sent)).toHaveLength(1);
    // Down again before codex reports the turn over: the stop goes on, in the lower mode.
    await p.setLivePermissionMode("updown", "plan");
    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "interrupted" } });
    await tick();
    expect(pushed.filter((e) => e.type === "mode_applied")).toEqual([{ type: "mode_applied", mode: "plan" }]);
    expect(pushed.find((e) => e.type === "mode_continue")).toEqual({ type: "mode_continue", mode: "plan" });
    p.pushMessage("updown", "continue");
    await tick();
    expect(turnStarts(sent).at(-1)!.params).toMatchObject({ approvalPolicy: "never", sandboxPolicy: { type: "readOnly" } });
    p.cleanupAll();
  });

  it("refuses a PPM Assistant chat, whose mode is its policy's", async () => {
    const p: any = new CodexAppServerProvider();
    const { live } = makeLive(p, "assistant");
    live.assistant = {};
    expect((await p.setLivePermissionMode("assistant", "bypassPermissions")).ok).toBe(false);
    expect((await p.setLivePermissionMode("nobody", "bypassPermissions")).ok).toBe(false);
    p.cleanupAll();
  });

  it("respawns before going on when the mode crosses unchecked Bypass, which changes the MCP setup", async () => {
    const p: any = new CodexAppServerProvider();
    const { live, pushed } = await runningTurn(p, "respawn", "bypassPermissions");
    const respawned: string[] = [];
    p.respawnOn = async (_live: unknown, threadId: string) => { respawned.push(threadId); };
    await p.setLivePermissionMode("respawn", "acceptEdits");
    expect(live.respawnForMode).toBe(true);
    notify(p, live, "turn/completed", { turn: { id: "turn-1", status: "interrupted" } });
    await tick();
    expect(respawned).toEqual(["respawn"]);
    expect(pushed.some((e) => e.type === "mode_continue")).toBe(true);
    p.cleanupAll();
  });
});

describe("codex-mode-switch", () => {
  it("names the turn policy of each mode", () => {
    expect(codexTurnPolicy(permissionModeToCodex("bypassPermissions"))).toEqual({ approvalPolicy: "never", sandboxPolicy: { type: "dangerFullAccess" } });
    expect(codexTurnPolicy(permissionModeToCodex("acceptEdits"))).toEqual({ approvalPolicy: "untrusted", sandboxPolicy: { type: "workspaceWrite" } });
    expect(codexTurnPolicy(permissionModeToCodex("default"))).toEqual({ approvalPolicy: "untrusted", sandboxPolicy: { type: "readOnly" } });
    expect(codexTurnPolicy(permissionModeToCodex("plan"))).toEqual({ approvalPolicy: "never", sandboxPolicy: { type: "readOnly" } });
  });

  it("respawns only across unchecked Bypass", () => {
    const bypass = permissionModeToCodex("bypassPermissions");
    const limited = permissionModeToCodex("bypassPermissions", { hardLimitsInBypass: true });
    expect(needsRespawnForMode(bypass, permissionModeToCodex("acceptEdits"))).toBe(true);
    expect(needsRespawnForMode(permissionModeToCodex("default"), bypass)).toBe(true);
    expect(needsRespawnForMode(permissionModeToCodex("default"), permissionModeToCodex("acceptEdits"))).toBe(false);
    expect(needsRespawnForMode(limited, permissionModeToCodex("acceptEdits"))).toBe(false);
  });

  it("is at a safe point only when every open call waits for its approval", () => {
    expect(atSafePoint(new Set(), new Set())).toBe(true);
    expect(atSafePoint(new Set(["a"]), new Set())).toBe(false);
    expect(atSafePoint(new Set(["a"]), new Set(["a"]))).toBe(true);
    expect(atSafePoint(new Set(["a", "b"]), new Set(["a"]))).toBe(false);
  });
});
