/**
 * Tells when a chat's call to an MCP server was refused for want of a sign-in — the one moment a
 * sign-in notice is made (`raiseMcpSignInCards`). Two ways:
 *
 * - the chat called a tool of a server its CLI reported as `needs-auth` at init (the CLI offers such
 *   a server only an authenticate stand-in, which cannot finish in a chat with no terminal);
 * - a call to a server that counted as connected came back as an error saying it is unauthorized
 *   (a token that expired or was revoked mid-session).
 *
 * A server that is only configured, and never called, is never told. Each server is told once per
 * chat while PPM runs: a notice the user dismissed does not come back for the same chat.
 */
import { looksLikeMcpAuthFailure, mcpServerOfTool } from "../../shared/mcp-sign-in-card.ts";

export interface McpCallState {
  mcpNeedsAuth?: string[];
  mcpConnected?: string[];
  /** MCP calls still waiting for their result: tool-use id → tool name. */
  mcpCallsInFlight?: Map<string, string>;
  /** Servers this chat was already told about. */
  mcpSignInNoticed?: Set<string>;
}

/** The most in-flight MCP calls remembered; past it the oldest are forgotten. */
const IN_FLIGHT_MAX = 200;

function once(state: McpCallState, server: string | null): string[] {
  if (!server) return [];
  const noticed = (state.mcpSignInNoticed ??= new Set());
  if (noticed.has(server)) return [];
  noticed.add(server);
  return [server];
}

/** The servers this event shows a refused call to, each told once; empty for anything else. */
export function mcpBlockedServers(
  state: McpCallState,
  ev: { type?: unknown; tool?: unknown; toolUseId?: unknown; isError?: unknown; output?: unknown },
): string[] {
  if (ev.type === "tool_use") {
    if (typeof ev.tool !== "string" || !ev.tool.startsWith("mcp__")) return [];
    const blocked = mcpServerOfTool(ev.tool, state.mcpNeedsAuth);
    if (blocked) return once(state, blocked);
    if (typeof ev.toolUseId === "string") {
      const calls = (state.mcpCallsInFlight ??= new Map());
      calls.set(ev.toolUseId, ev.tool);
      if (calls.size > IN_FLIGHT_MAX) calls.delete(calls.keys().next().value!);
    }
    return [];
  }
  if (ev.type === "tool_result" && typeof ev.toolUseId === "string") {
    const tool = state.mcpCallsInFlight?.get(ev.toolUseId);
    if (!tool) return [];
    state.mcpCallsInFlight!.delete(ev.toolUseId);
    if (ev.isError !== true || !looksLikeMcpAuthFailure(ev.output)) return [];
    return once(state, mcpServerOfTool(tool, [...(state.mcpConnected ?? []), ...(state.mcpNeedsAuth ?? [])]));
  }
  return [];
}
