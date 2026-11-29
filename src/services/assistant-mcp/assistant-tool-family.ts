import type { Json } from "../mcp-http-endpoint.ts";
import { GIT_TOOLS } from "../../shared/assistant-git-tool-names.ts";
import { SCHEDULE_TOOLS } from "../../shared/assistant-schedule-tool-names.ts";
import { TUNNEL_TOOLS } from "../../shared/assistant-tunnel-tool-names.ts";
import { PROJECT_TOOLS } from "../../shared/assistant-project-tool-names.ts";
import type { AskApproval } from "./assistant-approval-broker.ts";
import type { AssistantProvenance } from "../../shared/assistant-provenance.ts";
import { createRouteCaller } from "./assistant-route-call.ts";
import type { CallPpmRoute, RouteRule } from "./assistant-route-rules.ts";
import { GIT_ROUTES, GIT_TOOL_HANDLERS } from "./assistant-git-tools.ts";
import { SCHEDULE_ROUTES, SCHEDULE_TOOL_HANDLERS } from "./assistant-schedule-tools.ts";
import { TUNNEL_ROUTES, TUNNEL_TOOL_HANDLERS } from "./assistant-tunnel-tools.ts";
import { PROJECT_ROUTES, PROJECT_TOOL_HANDLERS } from "./assistant-project-tools.ts";
import { CHAT_TOOLS } from "../../shared/assistant-chat-tool-names.ts";
import { CHAT_ROUTES, CHAT_TOOL_HANDLERS } from "./assistant-chat-tools.ts";
import { DB_CONNECTION_TOOLS } from "../../shared/assistant-db-connection-tool-names.ts";
import { DB_CONNECTION_ROUTES, DB_CONNECTION_TOOL_HANDLERS } from "./assistant-db-connection-tools.ts";
import { MANAGER_TOOLS } from "../../shared/assistant-manager-tool-names.ts";
import { MANAGER_ROUTES, MANAGER_TOOL_HANDLERS } from "./assistant-manager-tools.ts";
import { SYSTEM_TOOLS } from "../../shared/assistant-system-tool-names.ts";
import { SYSTEM_ROUTES, SYSTEM_TOOL_HANDLERS } from "./assistant-system-tools.ts";
import { SETTINGS_TOOLS } from "../../shared/assistant-settings-tool-names.ts";
import { SETTINGS_ROUTES, SETTINGS_TOOL_HANDLERS } from "../assistant-settings-tools/settings-tools.ts";
import { ORG_ASSISTANT_TOOLS } from "../../shared/assistant-org-tool-names.ts";
import { ORG_ROUTES, ORG_TOOL_HANDLERS } from "./assistant-org-tools.ts";

/**
 * The tool families that work through PPM's own routes — git, schedules, tunnels, projects, chats,
 * database connections, manager chats, and the system reads (which call no route) — and how the
 * endpoint reaches them. Each family owns its files (names, definitions, handlers and the routes
 * it may call), so they can grow side by side without editing a shared switch.
 *
 * A family's handler gets a route caller bound to that family's routes alone: a git tool cannot
 * reach a schedule or tunnel route even by building the path itself. Family files take what they
 * need from this module and from `assistant-route-call.ts` as *types only* (`import type`); their
 * runtime imports stay on the leaf `assistant-route-rules.ts`, so no family file can close an
 * import cycle with this dispatcher.
 */

export type ToolFamily = "git" | "schedule" | "tunnel" | "project" | "chat" | "dbconn" | "manager" | "system" | "settings" | "org";

/** What one call of a family tool is handed. */
export interface ToolContext {
  sessionId: string;
  /** Asks this session's user; a write runs only on `{ verdict: "approved" }`. Refuses by itself in a watch turn. */
  ask: AskApproval;
  /** Aborts when the provider closes the call. */
  signal?: AbortSignal;
  /** Reaches only the routes this tool's family declared. */
  callRoute: CallPpmRoute;
  /**
   * The turn's provenance as it stood when this call arrived, before the call itself marked the
   * turn: what a tool that may skip its card in a clean turn decides on. Absent means unknown,
   * which such a tool treats as not clean.
   */
  provenanceAtCall?: AssistantProvenance;
}

export type FamilyHandler = (ctx: ToolContext, args: Record<string, unknown>) => Promise<Json>;
export type FamilyHandlers = Readonly<Record<string, FamilyHandler>>;

/**
 * A tool as `tools/list` describes it; family definition files are lists of these. A type alias,
 * not an interface, so it stays assignable to the endpoint's `Json` (an interface has no implicit
 * index signature).
 */
export type AssistantToolDefinition = {
  name: string;
  title: string;
  description: string;
  inputSchema: Record<string, unknown>;
  annotations: { readOnlyHint: boolean; destructiveHint?: boolean; idempotentHint?: boolean; openWorldHint?: boolean };
};

export interface ToolFamilyEntry {
  family: ToolFamily;
  tools: readonly string[];
  handlers: FamilyHandlers;
  routes: readonly RouteRule[];
}

let families: readonly ToolFamilyEntry[] | null = null;

/**
 * The families, read on first use rather than at module load, so a family module still being
 * evaluated (were a cycle ever to form) is not captured half-built.
 */
export function toolFamilies(): readonly ToolFamilyEntry[] {
  families ??= [
    { family: "git", tools: GIT_TOOLS, handlers: GIT_TOOL_HANDLERS, routes: GIT_ROUTES },
    { family: "schedule", tools: SCHEDULE_TOOLS, handlers: SCHEDULE_TOOL_HANDLERS, routes: SCHEDULE_ROUTES },
    { family: "tunnel", tools: TUNNEL_TOOLS, handlers: TUNNEL_TOOL_HANDLERS, routes: TUNNEL_ROUTES },
    { family: "project", tools: PROJECT_TOOLS, handlers: PROJECT_TOOL_HANDLERS, routes: PROJECT_ROUTES },
    { family: "chat", tools: CHAT_TOOLS, handlers: CHAT_TOOL_HANDLERS, routes: CHAT_ROUTES },
    { family: "dbconn", tools: DB_CONNECTION_TOOLS, handlers: DB_CONNECTION_TOOL_HANDLERS, routes: DB_CONNECTION_ROUTES },
    { family: "manager", tools: MANAGER_TOOLS, handlers: MANAGER_TOOL_HANDLERS, routes: MANAGER_ROUTES },
    { family: "system", tools: SYSTEM_TOOLS, handlers: SYSTEM_TOOL_HANDLERS, routes: SYSTEM_ROUTES },
    { family: "settings", tools: SETTINGS_TOOLS, handlers: SETTINGS_TOOL_HANDLERS, routes: SETTINGS_ROUTES },
    { family: "org", tools: ORG_ASSISTANT_TOOLS, handlers: ORG_TOOL_HANDLERS, routes: ORG_ROUTES },
  ];
  return families;
}

const callers = new Map<ToolFamily, CallPpmRoute>();

/** The route caller confined to `family`'s declared routes. */
export function routeCallerFor(family: ToolFamily): CallPpmRoute {
  let caller = callers.get(family);
  if (!caller) {
    const entry = toolFamilies().find((f) => f.family === family);
    caller = createRouteCaller(entry?.routes ?? []);
    callers.set(family, caller);
  }
  return caller;
}

/** The family that serves `name`, with its handler; null for any other name. */
export function familyToolHandler(name: string): { family: ToolFamily; handler: FamilyHandler } | null {
  for (const entry of toolFamilies()) {
    // Own properties only: the name comes from the agent, and `constructor` or `__proto__` must
    // not resolve to something on Object.prototype.
    if (Object.hasOwn(entry.handlers, name)) return { family: entry.family, handler: entry.handlers[name]! };
  }
  return null;
}

/**
 * Runs the family tool `name`, or answers null when no family serves it. The handler gets the
 * caller of its own family only.
 */
export function callFamilyTool(
  name: string,
  base: Omit<ToolContext, "callRoute">,
  args: Record<string, unknown>,
  callerFor: (family: ToolFamily) => CallPpmRoute = routeCallerFor,
): Promise<Json> | null {
  const found = familyToolHandler(name);
  return found ? found.handler({ ...base, callRoute: callerFor(found.family) }, args) : null;
}
