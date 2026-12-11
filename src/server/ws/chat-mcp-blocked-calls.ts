/**
 * Tells when a chat's call to an MCP server was refused for want of a sign-in — the one moment a
 * sign-in notice is made (`raiseMcpSignInCards`). Two ways:
 *
 * - `refused`: the chat called a tool of a server its CLI reported as `needs-auth` at init (the CLI
 *   offers such a server only an authenticate stand-in, which cannot finish in a chat with no
 *   terminal). Certain: told at once.
 * - `suspect`: a call to a server that counted as connected came back as an error whose words look
 *   like an expired or revoked sign-in. Words are not proof — a database's "password authentication
 *   failed" or a fetched page's 401 read the same — so the caller asks the chat's own CLI to
 *   reconnect that server and tells only when it then reports `needs-auth`.
 *
 * PPM's own servers (`ppm-db`, `ppm-sessions`, …) are never told: they have no sign-in. A server
 * that is only configured, and never called, is never told either. Each server is told once per
 * chat while PPM runs (a notice the user dismissed does not come back for the same chat), and each
 * is checked at most once per chat while PPM runs.
 */
import { looksLikeMcpAuthFailure, mcpServerOfTool } from "../../shared/mcp-sign-in-card.ts";

export interface McpCallState {
  mcpNeedsAuth?: string[];
  mcpConnected?: string[];
  /** MCP calls still waiting for their result: tool-use id → tool name. */
  mcpCallsInFlight?: Map<string, string>;
  /** Servers this chat was already told about. */
  mcpSignInNoticed?: Set<string>;
  /** Servers whose unauthorized-looking error was already checked with the CLI. */
  mcpSignInChecked?: Set<string>;
}

/** The most in-flight MCP calls remembered; past it the oldest are forgotten. */
const IN_FLIGHT_MAX = 200;

/** PPM's own MCP servers: no OAuth, so never a sign-in to ask for. */
export const isPpmOwnMcpServer = (name: string): boolean => /^ppm[-_]/i.test(name);

const NONE = { refused: [] as string[], suspect: [] as string[] };

function told(state: McpCallState, server: string | null): string[] {
  if (!server || isPpmOwnMcpServer(server)) return [];
  const noticed = (state.mcpSignInNoticed ??= new Set());
  if (noticed.has(server)) return [];
  noticed.add(server);
  return [server];
}

/** Marks a call to a server refused for want of a sign-in, confirmed by the CLI: told once. */
export const confirmMcpSignInRefusal = (state: McpCallState, server: string): string[] => told(state, server);

/**
 * What this event says: a call `refused` for want of a sign-in (each told once), or a call whose
 * error `suspect`s one, to be checked with the CLI (each checked once). Both empty for anything else.
 */
export function mcpBlockedServers(
  state: McpCallState,
  ev: { type?: unknown; tool?: unknown; toolUseId?: unknown; isError?: unknown; output?: unknown },
): { refused: string[]; suspect: string[] } {
  if (ev.type === "tool_use") {
    if (typeof ev.tool !== "string" || !ev.tool.startsWith("mcp__")) return NONE;
    const blocked = mcpServerOfTool(ev.tool, state.mcpNeedsAuth);
    if (blocked) return { refused: told(state, blocked), suspect: [] };
    if (typeof ev.toolUseId === "string") {
      const calls = (state.mcpCallsInFlight ??= new Map());
      calls.set(ev.toolUseId, ev.tool);
      if (calls.size > IN_FLIGHT_MAX) calls.delete(calls.keys().next().value!);
    }
    return NONE;
  }
  if (ev.type === "tool_result" && typeof ev.toolUseId === "string") {
    const tool = state.mcpCallsInFlight?.get(ev.toolUseId);
    if (!tool) return NONE;
    state.mcpCallsInFlight!.delete(ev.toolUseId);
    if (ev.isError !== true || !looksLikeMcpAuthFailure(ev.output)) return NONE;
    const server = mcpServerOfTool(tool, [...(state.mcpConnected ?? []), ...(state.mcpNeedsAuth ?? [])]);
    if (!server || isPpmOwnMcpServer(server) || state.mcpSignInNoticed?.has(server)) return NONE;
    const checked = (state.mcpSignInChecked ??= new Set());
    if (checked.has(server)) return NONE;
    checked.add(server);
    return { refused: [], suspect: [server] };
  }
  return NONE;
}
