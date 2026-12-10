import type { AskForApproval } from "./codex-protocol.ts";
import { isUncheckedBypass, type CodexPermission } from "./codex-permission-map.ts";

/**
 * Changing a live Codex chat's permission mode. Codex fixes a turn's approval and sandbox policy
 * when the turn starts — there is no request that changes them mid-turn (codex-cli 0.163's
 * app-server schema has none) — so a new mode reaches a running chat in three steps:
 *
 * 1. Every later `turn/start` names the new policy (an override persists into later turns anyway,
 *    so naming it each time is harmless and survives a respawn).
 * 2. The running turn is interrupted at a safe point: no tool call running. A call still waiting
 *    for its approval has not started, so it does not hold the stop back; a command, a write, an
 *    MCP call or a spawned agent that is running does.
 * 3. Once codex reports the turn over, the chat goes on: a message the user queued opens the next
 *    turn, and with none PPM sends a continue of its own (`mode_continue`).
 *
 * Unchecked Bypass sets the user's MCP servers to nothing at all, every other mode sets them to
 * ask (`planSmartMcpPrompts`), and that is thread configuration, read when the thread is started
 * or resumed. A change across that line therefore also respawns the app-server and resumes the
 * thread before the chat goes on.
 */

/** `TurnStartParams.sandboxPolicy` for a session sandbox mode (codex-cli 0.163's schema). */
export type CodexSandboxPolicy = { type: "dangerFullAccess" } | { type: "readOnly" } | { type: "workspaceWrite" };

export interface CodexTurnPolicy {
  approvalPolicy: AskForApproval;
  sandboxPolicy: CodexSandboxPolicy;
}

/** What a `turn/start` names to run under `permission`. `workspaceWrite` keeps the thread's own roots. */
export function codexTurnPolicy(permission: CodexPermission): CodexTurnPolicy {
  const sandboxPolicy: CodexSandboxPolicy = permission.sandbox === "danger-full-access"
    ? { type: "dangerFullAccess" }
    : permission.sandbox === "workspace-write" ? { type: "workspaceWrite" } : { type: "readOnly" };
  return { approvalPolicy: permission.approvalPolicy, sandboxPolicy };
}

/** Whether moving from `from` to `to` changes how the thread's own MCP servers were set up. */
export function needsRespawnForMode(from: CodexPermission, to: CodexPermission): boolean {
  return isUncheckedBypass(from) !== isUncheckedBypass(to);
}

/**
 * Whether the running turn may be stopped now: every tool call still open is one codex is waiting
 * to have approved, which has not started and runs nothing.
 */
export function atSafePoint(runningToolIds: ReadonlySet<string>, waitingForApproval: ReadonlySet<string>): boolean {
  for (const id of runningToolIds) if (!waitingForApproval.has(id)) return false;
  return true;
}
