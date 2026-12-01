import { createMcpHttpHandler, type Json } from "../mcp-http-endpoint.ts";
import { isAssistantSession } from "../assistant/assistant-session.ts";
import { getSessionProvider, resolveMigratedSession } from "../db.service.ts";
import {
  CHAT_LIST_SESSIONS_TOOL, CHAT_READ_MESSAGES_TOOL, CHAT_SEARCH_TOOL, CLAUDE_ASSISTANT_MCP_SERVER, DB_LIST_CONNECTIONS_TOOL,
  DB_QUERY_TOOL, PROJECT_ADD_TOOL, PROJECTS_LIST_TOOL, UI_CLOSE_TAB_TOOL, UI_FOCUS_TAB_TOOL, UI_GET_STATE_TOOL, UI_OPEN_TAB_TOOL,
  UI_LIST_COMMANDS_TOOL, UI_MOVE_TAB_TOOL, UI_READ_TAB_TOOL, UI_REVEAL_PATH_TOOL, UI_OPEN_FILE_BROWSER_TOOL, UI_RUN_COMMAND_TOOL, UI_SWITCH_PROJECT_TOOL,
  CHATS_ATTENTION_TOOL, CHAT_ANSWER_APPROVAL_TOOL, CARD_WITHDRAW_TOOL, CARD_LOOKUP_TOOL, PPM_CLI_REFERENCE_TOOL,
  CHAT_WATCH_TOOL, CHAT_UNWATCH_TOOL, CHAT_LIST_WATCHES_TOOL, NOTEBOOK_ADD_TOOL, NOTEBOOK_EDIT_TOOL, NOTEBOOK_DELETE_TOOL,
  TERMINAL_TYPE_TOOL,
} from "../../shared/assistant-tool-names.ts";
import { terminalTypeTool } from "./assistant-terminal-type-tool.ts";
import { chatListWatchesTool, chatUnwatchTool, chatWatchTool } from "./assistant-watch-tools.ts";
import { notebookAddTool, notebookDeleteTool, notebookEditTool } from "./assistant-notebook-tools.ts";
import { chatAnswerApproval, chatsAttentionTool, ppmCliReferenceTool } from "./assistant-hub-tools.ts";
import { cardWithdrawTool } from "./assistant-card-withdraw-tool.ts";
import { cardLookupTool } from "./assistant-card-lookup-tool.ts";
import { ASSISTANT_MCP_HOLD_OPEN_SECONDS, ASSISTANT_TOOL_DEFINITIONS } from "./assistant-mcp-tools.ts";
import { assistantMcpTokens, type AssistantMcpTokenBinding } from "./assistant-mcp-tokens.ts";
import { chatListSessions, chatReadMessages, chatSearch, projectsList } from "./assistant-read-tools.ts";
import { projectAddTool } from "./assistant-project-add-tool.ts";
import { PROJECTS_CHANGED_EVENT } from "../../shared/projects-events.ts";
import { broadcastGlobalEvent } from "../../server/ws/global.ts";
import { dbListConnections, dbQuery } from "./assistant-db-tools.ts";
import { errorResult } from "./assistant-tool-output.ts";
import { uiGetState } from "./assistant-ui-tools.ts";
import { uiCloseTab, uiFocusTab, uiMoveTab, uiOpenTab, uiSwitchProject } from "./assistant-ui-nav-tools.ts";
import { uiRevealPath } from "./assistant-reveal-path.ts";
import { uiOpenFileBrowser } from "./assistant-open-file-browser.ts";
import { uiReadTab } from "./assistant-ui-read-tool.ts";
import { uiListCommands, uiRunCommand } from "./assistant-ui-command-tools.ts";
import { approvalAskerFor } from "./assistant-approval-broker.ts";
import { callFamilyTool } from "./assistant-tool-family.ts";
import { assistantTurnProvenance } from "../assistant/assistant-turn-provenance.ts";
import { ownToolBringsOutsideText } from "../assistant/assistant-outside-text.ts";
import { SETTINGS_TOOLS } from "../../shared/assistant-settings-tool-names.ts";
import { ORG_ASSISTANT_TOOLS } from "../../shared/assistant-org-tool-names.ts";
import { ORG_OFF_MESSAGE } from "../../shared/org-tools.ts";
import { isOrgEnabled } from "../org/org-settings.ts";
import { getAssistantSettings } from "../assistant/assistant-settings.service.ts";

/**
 * `/api/assistant-mcp` — the PPM Assistant's own tools, for one Assistant session's agent (the
 * MCP plumbing is `mcp-http-endpoint.ts`). Mounted before PPM's auth: the caller is a Claude or
 * Codex subprocess, and its per-session token is the whole credential. A token is honoured only
 * while its session is still an Assistant session — checked on every request, following a
 * provider's rename of the id — so a token that outlives its session, or one minted for an
 * ordinary chat, reaches nothing.
 */

type ToolCall = (binding: AssistantMcpTokenBinding, name: string, args: Record<string, unknown>, signal?: AbortSignal) => Promise<Json>;

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/**
 * Why a tool is not offered now, or null: the settings tools only while the user has turned them on
 * (Settings → PPM Assistant → Changes, or the "PPM has new features" question). Read per request,
 * so turning them off hides them from the next `tools/list` and refuses a call already planned.
 */
export function assistantToolOff(
  name: string,
  settingsToolsOn: () => boolean = () => getAssistantSettings().settings_tools === true,
  orgOn: () => boolean = isOrgEnabled,
): string | null {
  // The org chart's read tool follows the chart's own switch (the tour's new-features step).
  if ((ORG_ASSISTANT_TOOLS as readonly string[]).includes(name)) return orgOn() ? null : ORG_OFF_MESSAGE;
  if (!(SETTINGS_TOOLS as readonly string[]).includes(name)) return null;
  return settingsToolsOn() ? null : "The settings tools are off: the user turns them on in Settings → PPM Assistant → Changes.";
}

export function createAssistantMcpHandler(deps: {
  resolveToken: (token: string | null) => AssistantMcpTokenBinding | null;
  isAssistant: (sessionId: string) => boolean;
  callTool: ToolCall;
  unavailable?: (name: string) => string | null;
}) {
  return createMcpHttpHandler<AssistantMcpTokenBinding>({
    serverName: CLAUDE_ASSISTANT_MCP_SERVER,
    tokenRequired: "A PPM Assistant session token is required",
    resolveToken: (token) => {
      const binding = deps.resolveToken(token);
      return binding && deps.isAssistant(binding.sessionId) ? binding : null;
    },
    tools: ASSISTANT_TOOL_DEFINITIONS,
    unavailable: (name) => (deps.unavailable ?? assistantToolOff)(name),
    holdOpenSeconds: ASSISTANT_MCP_HOLD_OPEN_SECONDS,
    callTool: (binding, name, args, signal) => deps.callTool(binding, name, isObj(args) ? args : {}, signal),
  });
}

/**
 * Runs one of the Assistant's tools for the session `binding` names. A tool that may change
 * something asks the user through `ask`, bound to this session and to this HTTP call: the
 * provider closing the call withdraws the question.
 */
export const callAssistantTool: ToolCall = async ({ sessionId }, name, args, signal) => {
  const ask = approvalAskerFor(sessionId, signal);
  const turnSession = resolveMigratedSession(sessionId);
  // Read before this call marks the turn: whether the turn was clean when the call arrived is
  // what a tool that may skip its card decides on.
  const provenanceAtCall = assistantTurnProvenance.provenance(turnSession);
  // Anything but the few tools that answer with PPM's or the user's own data can bring outside
  // text into this turn (chat titles, a tab, a commit message, a schedule's prompt, database
  // rows): its messages to manager chats then say so.
  if (ownToolBringsOutsideText(name)) assistantTurnProvenance.markUntrusted(turnSession, "read");
  switch (name) {
    case PROJECTS_LIST_TOOL: return projectsList();
    case PROJECT_ADD_TOOL: return projectAddTool(args, ask, { announce: () => broadcastGlobalEvent({ type: PROJECTS_CHANGED_EVENT }) });
    case CHAT_LIST_SESSIONS_TOOL: return chatListSessions(args);
    case CHAT_SEARCH_TOOL: return chatSearch(args);
    case CHAT_READ_MESSAGES_TOOL: return chatReadMessages(args);
    case DB_LIST_CONNECTIONS_TOOL: return dbListConnections();
    case DB_QUERY_TOOL:
      return dbQuery(args, { actor: "agent", callerIp: null, callerUa: `PPM Assistant (session ${sessionId})` }, ask, undefined, { signal });
    case UI_GET_STATE_TOOL: return uiGetState(sessionId);
    case UI_OPEN_TAB_TOOL: return uiOpenTab(sessionId, args);
    case UI_FOCUS_TAB_TOOL: return uiFocusTab(sessionId, args);
    case UI_SWITCH_PROJECT_TOOL: return uiSwitchProject(sessionId, args);
    case UI_CLOSE_TAB_TOOL: return uiCloseTab(sessionId, args, ask);
    case UI_MOVE_TAB_TOOL: return uiMoveTab(sessionId, args);
    case UI_REVEAL_PATH_TOOL: return uiRevealPath(sessionId, args);
    case UI_OPEN_FILE_BROWSER_TOOL: return uiOpenFileBrowser(sessionId, args);
    case UI_READ_TAB_TOOL: return uiReadTab(sessionId, args, ask);
    case UI_LIST_COMMANDS_TOOL: return uiListCommands(sessionId, args);
    case UI_RUN_COMMAND_TOOL: return uiRunCommand(sessionId, args, ask);
    case CHATS_ATTENTION_TOOL: return chatsAttentionTool(args);
    case CHAT_ANSWER_APPROVAL_TOOL: return chatAnswerApproval(args, ask);
    case CARD_WITHDRAW_TOOL: return cardWithdrawTool(sessionId, args);
    case CARD_LOOKUP_TOOL: return cardLookupTool(sessionId, args);
    case PPM_CLI_REFERENCE_TOOL:
      return ppmCliReferenceTool(args, getSessionProvider(resolveMigratedSession(sessionId)) ?? getSessionProvider(sessionId));
    case CHAT_WATCH_TOOL: return chatWatchTool(sessionId, args);
    case CHAT_UNWATCH_TOOL: return chatUnwatchTool(sessionId, args);
    case CHAT_LIST_WATCHES_TOOL: return chatListWatchesTool(sessionId);
    case NOTEBOOK_ADD_TOOL: return notebookAddTool(sessionId, args);
    case NOTEBOOK_EDIT_TOOL: return notebookEditTool(sessionId, args);
    case NOTEBOOK_DELETE_TOOL: return notebookDeleteTool(sessionId, args);
    case TERMINAL_TYPE_TOOL: return terminalTypeTool({ sessionId, provenanceAtCall }, args);
    // The git, schedule and tunnel tools: each family dispatches its own, with a route caller
    // confined to the routes that family declared.
    default: return callFamilyTool(name, { sessionId, ask, signal, provenanceAtCall }, args) ?? errorResult(`Unknown tool: ${name.slice(0, 60)}`);
  }
};

/**
 * Judged by the id the session goes by now: Codex renames a new chat during its first turn,
 * after the token was minted under the old id, and deleting the renamed session removes only
 * the new id's row — the old one, still marked, must not keep the token alive.
 */
export function isLiveAssistantSession(sessionId: string): boolean {
  return isAssistantSession(resolveMigratedSession(sessionId));
}

export const assistantMcpHandler = createAssistantMcpHandler({
  resolveToken: (token) => assistantMcpTokens.resolve(token),
  isAssistant: isLiveAssistantSession,
  callTool: callAssistantTool,
});
