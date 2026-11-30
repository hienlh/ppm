import { isPpmServer, mcpParts } from "./smart-call.ts";

/**
 * Tools that only read or only show something, so Smart runs them without asking. A curated list of
 * names: the MCP `readOnlyHint` annotation never reaches PPM's permission hook, so it cannot be read
 * from the server. A name not here is never assumed to be read-only; it goes on to the judge.
 *
 * An MCP server's name is the user's own choice, so the browser tools are matched by a server name
 * that says what it is (`playwright`, `chrome-devtools`) together with the tool's own name.
 */

/**
 * Claude Code built-ins that read, list, search, plan or report, and change nothing outside the chat.
 * A subagent (`Agent`, `Task`) and a skill (`Skill`) are here too: they act only through tool calls
 * of their own, and every one of those passes the same checks.
 */
export const READ_ONLY_BUILTINS: ReadonlySet<string> = new Set([
  "Read", "Glob", "Grep", "LS", "NotebookRead", "WebSearch", "WebFetch", "ToolSearch",
  "TodoWrite", "TodoRead", "BashOutput", "TaskOutput", "ListMcpResourcesTool", "ReadMcpResourceTool",
  "Agent", "Task", "Skill", "TaskCreate", "TaskUpdate", "TaskList", "TaskGet",
  // A message to one of the chat's own agents (an agent team): it reaches an AI of this session,
  // never a person, and that agent's own calls are checked like any other.
  "SendMessage",
]);

/** Playwright MCP tools that look at the page without acting on it. */
const PLAYWRIGHT_READS = new Set([
  "browser_snapshot", "browser_take_screenshot", "browser_wait_for", "browser_console_messages",
  "browser_network_requests", "browser_network_request", "browser_find",
]);

/** chrome-devtools MCP tools that look without acting. */
const DEVTOOLS_READS = new Set([
  "take_snapshot", "take_screenshot", "wait_for", "list_console_messages", "get_console_message",
  "list_network_requests", "get_network_request", "list_pages", "performance_analyze_insight", "get_css_styles",
]);

/** Read tools of PPM's own MCP servers that hold no card of their own. */
const PPM_READS = new Set([
  "session_status", "search_sessions", "list_session_turns", "read_session_turns", "read_terminal",
  "ppm_task_list", "ppm_task_get", "ppm_task_project", "session_schedule_list", "db_query",
]);

export function isReadOnlyTool(tool: string): boolean {
  if (READ_ONLY_BUILTINS.has(tool)) return true;
  const mcp = mcpParts(tool);
  if (!mcp) return false;
  const server = mcp.server.toLowerCase();
  if (/playwright/.test(server)) return PLAYWRIGHT_READS.has(mcp.name);
  if (/chrome[-_]?devtools|devtools/.test(server)) return DEVTOOLS_READS.has(mcp.name);
  if (isPpmServer(mcp.server)) return PPM_READS.has(mcp.name);
  return false;
}
