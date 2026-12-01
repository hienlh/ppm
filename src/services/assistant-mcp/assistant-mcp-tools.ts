import {
  CHAT_ANSWER_APPROVAL_TOOL, CHAT_LIST_SESSIONS_TOOL, CHAT_READ_MESSAGES_TOOL, CHAT_SEARCH_TOOL,
  CHATS_ATTENTION_TOOL, DB_LIST_CONNECTIONS_TOOL, DB_QUERY_TOOL, PPM_CLI_REFERENCE_TOOL, PROJECT_ADD_TOOL, PROJECTS_LIST_TOOL,
  CHAT_WATCH_TOOL, CHAT_UNWATCH_TOOL, CHAT_LIST_WATCHES_TOOL, CARD_WITHDRAW_TOOL, CARD_LOOKUP_TOOL,
} from "../../shared/assistant-tool-names.ts";
import { UI_TOOL_DEFINITIONS } from "./assistant-ui-tools.ts";
import { MAX_ACTIVE_WATCHES, NOTIFY_KINDS } from "../assistant-watch/watch-state.ts";
import { UI_COMMAND_TOOL_DEFINITIONS, UI_NAV_TOOL_DEFINITIONS, UI_READ_TAB_DEFINITION } from "./assistant-ui-tool-definitions.ts";
import { GIT_TOOL_DEFINITIONS } from "./assistant-git-tool-definitions.ts";
import { SCHEDULE_TOOL_DEFINITIONS } from "./assistant-schedule-tool-definitions.ts";
import { TUNNEL_TOOL_DEFINITIONS } from "./assistant-tunnel-tool-definitions.ts";
import { PROJECT_TOOL_DEFINITIONS } from "./assistant-project-tool-definitions.ts";
import { CHAT_TOOL_DEFINITIONS } from "./assistant-chat-tool-definitions.ts";
import { DB_CONNECTION_TOOL_DEFINITIONS } from "./assistant-db-connection-tool-definitions.ts";
import { NOTEBOOK_TOOL_DEFINITIONS } from "./assistant-notebook-tool-definitions.ts";
import { TERMINAL_TYPE_TOOL_DEFINITION } from "./assistant-terminal-type-tool-definition.ts";
import { MANAGER_TOOL_DEFINITIONS } from "./assistant-manager-tool-definitions.ts";
import { SYSTEM_TOOL_DEFINITIONS } from "./assistant-system-tool-definitions.ts";
import { SETTINGS_TOOL_DEFINITIONS } from "../assistant-settings-tools/settings-tool-definitions.ts";
import { ORG_TOOL_DEFINITIONS } from "./assistant-org-tools.ts";

/**
 * The tools the Assistant's MCP endpoint serves, and how long a call may take. The names each
 * provider knows them by are in `assistant-tool-names.ts`. Reading needs no approval; a call that
 * would change something (a database write, answering a chat's card, closing a tab with unsaved
 * work) or read a tab's content from outside the registered projects asks the user inside the
 * endpoint first. The tools that work on the user's screen are defined beside their handlers.
 */

export interface AssistantMcpAccess {
  url: string;
  token: string;
}

/** Environment variable the Codex app-server reads the bearer token from. */
export const CODEX_ASSISTANT_MCP_TOKEN_ENV = "PPM_ASSISTANT_MCP_TOKEN";

/**
 * The providers' own timeout for one call: the longest either holds, because a call that changes
 * data waits for the user's approval for as long as the user takes (until PPM restarts), and an
 * approved query is the user's to run to the end. About 24.8 days, not "no limit", because
 * neither provider offers one: Claude clamps a server's `timeout` to 2^31 − 1 ms (the longest a
 * JS timer holds), and leaving it unset is worse — an HTTP server's call is then cut after five
 * minutes without a byte, which a waiting approval never sends. Codex's `tool_timeout_sec` gets
 * the same figure in seconds.
 */
export const ASSISTANT_MCP_TIMEOUT_MS = 2_147_483_647;
/**
 * How long the endpoint lets a call's connection stay silent, in Bun's `server.timeout` seconds:
 * 0 lifts its idle limit for that request (measured: a request held 5 s past a 2 s idle limit
 * still answered), so a call is ended only by its answer or by the caller closing it.
 */
export const ASSISTANT_MCP_HOLD_OPEN_SECONDS = 0;

export const MAX_SESSIONS_LISTED = 100;
export const MAX_SEARCH_RESULTS = 50;
export const MAX_MESSAGES_READ = 100;

const PROJECT = { type: "string", description: "Name of a registered PPM project, as projects_list gives it." };
const READ_ONLY = { readOnlyHint: true, openWorldHint: false };
const object = (properties: Record<string, unknown>, required: string[] = []) => ({
  type: "object", properties, required, additionalProperties: false,
});

export const ASSISTANT_TOOL_DEFINITIONS = [
  {
    name: PROJECTS_LIST_TOOL,
    title: "List PPM projects",
    description: "List the projects registered in PPM, with their folders. Every other tool takes one of these names.",
    inputSchema: object({}),
    annotations: READ_ONLY,
  },
  {
    name: PROJECT_ADD_TOOL,
    title: "Add a PPM project",
    description: "Register a folder on this machine as a PPM project, so chats, a manager chat and every other tool can "
      + "work there. Always asks the user first, showing the folder. Refused, before asking, for a drive, the home folder "
      + "or anything holding it, and PPM's own data folder: the user adds those themselves. Call projects_list first; "
      + "a folder already registered is refused.",
    inputSchema: object({
      path: { type: "string", minLength: 1, description: "The folder's full path, e.g. D:\\Projects\\app or /home/me/app." },
      name: { type: "string", minLength: 1, description: "The project's name in PPM (default: the folder's name)." },
    }, ["path"]),
    annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
  },
  {
    name: CHAT_LIST_SESSIONS_TOOL,
    title: "List a project's chats",
    description: "List a project's chat sessions, pinned first, then most recently active. `query` keeps only "
      + "chats whose title contains it; use chat_search to look inside the messages.",
    inputSchema: object({
      project: PROJECT,
      query: { type: "string", description: "Only chats whose title contains this text." },
      limit: { type: "integer", minimum: 1, maximum: MAX_SESSIONS_LISTED, description: "How many (default 30)." },
      offset: { type: "integer", minimum: 0, description: "How many to skip, for the next page." },
    }, ["project"]),
    annotations: READ_ONLY,
  },
  {
    name: CHAT_SEARCH_TOOL,
    title: "Search a project's chats",
    description: "Search a project's chats by title and message text. Each hit names its session id, provider "
      + "and a snippet; read the conversation with chat_read_messages.",
    inputSchema: object({
      project: PROJECT,
      query: { type: "string", minLength: 1, description: "Words to look for." },
      limit: { type: "integer", minimum: 1, maximum: MAX_SEARCH_RESULTS, description: "How many hits (default 20)." },
    }, ["project", "query"]),
    annotations: READ_ONLY,
  },
  {
    name: CHAT_READ_MESSAGES_TOOL,
    title: "Read a chat",
    description: "Read the newest messages of one chat session in a project, oldest first. To read further back, "
      + "call again with `before` set to the `start` the previous answer gave.",
    inputSchema: object({
      project: PROJECT,
      sessionId: { type: "string", description: "The session id, from chat_list_sessions or chat_search." },
      providerId: { type: "string", enum: ["claude", "codex"], description: "The session's provider, when known." },
      limit: { type: "integer", minimum: 1, maximum: MAX_MESSAGES_READ, description: "How many messages (default 30)." },
      before: { type: "integer", minimum: 0, description: "Read the messages before this index." },
    }, ["project", "sessionId"]),
    annotations: READ_ONLY,
  },
  {
    name: DB_LIST_CONNECTIONS_TOOL,
    title: "List database connections",
    description: "List the database connections saved in PPM that the user made available to the AI: id, name, "
      + "engine, folder and whether it is read-only. Credentials are never shown.",
    inputSchema: object({}),
    annotations: READ_ONLY,
  },
  {
    name: DB_QUERY_TOOL,
    title: "Run a SQL query",
    description: "Run SQL on a saved connection and get its rows (at most 200, long values shortened) or how many "
      + "rows it changed. A query PPM can prove only reads (SELECT/WITH/SHOW/EXPLAIN calling ordinary functions: "
      + "aggregates, string, date, math, casts) runs at once on the read-only path. Anything else is shown to the user "
      + "in full and runs only if they approve; a read-only connection never runs a write.",
    inputSchema: object({
      connectionId: { type: ["integer", "string"], description: "The connection's id or name, from db_list_connections." },
      sql: { type: "string", minLength: 1, description: "The SQL to run." },
    }, ["connectionId", "sql"]),
    annotations: { readOnlyHint: false, destructiveHint: true, openWorldHint: false },
  },
  ...UI_TOOL_DEFINITIONS,
  ...UI_NAV_TOOL_DEFINITIONS,
  UI_READ_TAB_DEFINITION,
  ...UI_COMMAND_TOOL_DEFINITIONS,
  {
    name: CHATS_ATTENTION_TOOL,
    title: "What needs the user",
    description: "Overview of what waits on the user across projects: the PPM Assistant's own cards still open "
      + "(assistantCards: a manager's needs-decision or urgent report, a manager chat's approval or question, a held "
      + "rules change, a paused budget; id, project, kind, title, when it was sent; any age, `since` does not apply), "
      + "then the user's chats, open or not: cards waiting for an answer (with what each would run), chats running, "
      + "cards lost to a restart, chats stopped on an error, finished chats not yet read, and finished ones already "
      + "read. Each group lists at most 20. Never asks.",
    inputSchema: object({
      project: { ...PROJECT, description: "Only this project's chats." },
      since: { type: "string", description: "Finished and stopped chats from \"today\" (default) or the last hours, e.g. \"6h\" (up to 168h). Open Assistant cards are listed whatever their age." },
    }),
    annotations: READ_ONLY,
  },
  {
    name: CHAT_ANSWER_APPROVAL_TOOL,
    title: "Answer another chat's card",
    description: "Answer the card a chat is waiting on (take the ids from chats_attention). Always asks the user first, "
      + "denying included; the confirmation repeats exactly what the card would run. A question card is answered with "
      + "`answersById` (question id → list of chosen option labels or typed text; one entry unless the question allows "
      + "several); `deny` skips it. A card PPM cannot show in full here can only be denied.",
    inputSchema: object({
      project: PROJECT,
      sessionId: { type: "string", description: "The chat's session id." },
      requestId: { type: "string", description: "The waiting card's id." },
      decision: { type: "string", enum: ["allow", "deny"], description: "Allow (or answer) the card, or deny (or skip) it." },
      answersById: { type: "object", additionalProperties: { type: "array", items: { type: "string" } }, description: "A question card's answers." },
    }, ["project", "sessionId", "requestId", "decision"]),
    annotations: { readOnlyHint: false, destructiveHint: true, openWorldHint: false },
  },
  {
    name: CARD_WITHDRAW_TOOL,
    title: "Withdraw cards from Waiting on you",
    description: "Only when the user turned on card withdrawal (Settings → Tools → Cards). Withdraws report cards "
      + "(needs_decision, urgent, done, failed; ids from chats_attention, whole or the first 8 characters) that no longer "
      + "need the user: a newer card replaced them, or the user says they handled it. In a turn the user started, any "
      + "project's report cards; in a turn PPM started, only cards you wrote yourself. Never a chat's approval or question "
      + "card, a rules change or a budget card. At most 5 per turn. Each card says why, and the user can bring it back.",
    inputSchema: object({
      cards: { type: "array", items: { type: "string" }, minItems: 1, maxItems: 5, description: "The cards' ids." },
      reason: { type: "string", description: "Why, in a few words the user reads on the card." },
      supersededBy: { type: "string", description: "The id of an open card that replaces them, when one does." },
    }, ["cards", "reason"]),
    annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
  },
  {
    name: CARD_LOOKUP_TOOL,
    title: "Look up a card",
    description: "One of your cards in full, by its id or its first 8 characters (from chats_attention, the answered-cards "
      + "list in your context, or a card the user quotes): kind, project, status, title, body, choices or draft, who answered "
      + "it, how (OK, which choice, a reply, Allow or Deny, dismissed), when and where (PPM or Telegram), what that answer "
      + "set off, and what came after (the manager's answer to a reply, cards that chat filed next, a withdrawal). Leave "
      + "`card` out to list the cards the user answered most recently, latest first: use it when the user says they pressed "
      + "the wrong card. In a turn from Telegram, a project that shows card titles only there keeps its details out. Never asks.",
    inputSchema: object({
      card: { type: "string", description: "The card's id, or at least its first 4 characters. Leave out to list the latest answers." },
      limit: { type: "integer", minimum: 1, maximum: 20, description: "How many of the latest answers to list (default 10)." },
    }),
    annotations: READ_ONLY,
  },
  {
    name: PPM_CLI_REFERENCE_TOOL,
    title: "PPM CLI reference",
    description: "How to run the `ppm` command line against this PPM: how a command finds this PPM and prints the one it "
      + "reached, that writes go through the running server, which commands need no server, which steps only the user "
      + "takes, and the secret rule. Without `group`, that plus an index of the command groups; with `group`, that group's "
      + "commands and options. For what the Assistant's own tools do not cover (extensions, rarer git operations "
      + "such as worktrees, settings): projects, chats, git, schedules, forwards and database connections have tools of their own, "
      + "with cards. Running a command is a shell call, which asks the user; a refusal from an AI chat is advice, not a lock.",
    inputSchema: object({
      group: { type: "string", description: "A command group, such as \"config\", \"db\", \"ext\", or \"core\" for the top-level commands." },
    }),
    annotations: READ_ONLY,
  },
  {
    name: CHAT_WATCH_TOOL,
    title: "Watch a chat",
    description: "Ask PPM to tell you when one of a project's chats finishes its run: when it ends (finished, stopped "
      + "by an error, or cut off by a PPM restart) PPM wakes this conversation for a short report, even after a "
      + "restart. While watched, the chat's approval cards and questions always go to the user directly, whatever "
      + "`notifyOn` says, and never wake you. A chat that already finished after "
      + "the user asked is reported at once instead; an idle chat is watched through its next run. Expires after 24 "
      + `hours; at most ${MAX_ACTIVE_WATCHES} at a time. Never asks.`,
    inputSchema: object({
      project: PROJECT,
      sessionId: { type: "string", description: "The chat's session id." },
      providerId: { type: "string", enum: ["claude", "codex"], description: "The chat's provider, when known." },
      notifyOn: {
        type: "array", minItems: 1, uniqueItems: true, items: { type: "string", enum: [...NOTIFY_KINDS] },
        description: "Which ends of the run wake you for a report (default both): `done` a finished run, `stopped` one ended by an "
          + "error or a restart. It does not affect the chat's approval cards, which always go to the user.",
      },
    }, ["project", "sessionId"]),
    annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
  },
  {
    name: CHAT_UNWATCH_TOOL,
    title: "Stop watching a chat",
    description: "Stop a watch this conversation set, including news it has not reported yet. Never asks.",
    inputSchema: object({
      watchId: { type: "string", description: "The watch's id, from chat_watch or chat_list_watches." },
    }, ["watchId"]),
    annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
  },
  {
    name: CHAT_LIST_WATCHES_TOOL,
    title: "List watched chats",
    description: "The chats this conversation watches, with what happened to each: watching, reported, or waiting to be reported.",
    inputSchema: object({}),
    annotations: READ_ONLY,
  },
  ...NOTEBOOK_TOOL_DEFINITIONS,
  // The families that work through PPM's own routes, in the order of their names in `ASSISTANT_TOOLS`.
  ...GIT_TOOL_DEFINITIONS,
  ...SCHEDULE_TOOL_DEFINITIONS,
  ...TUNNEL_TOOL_DEFINITIONS,
  ...SYSTEM_TOOL_DEFINITIONS,
  ...PROJECT_TOOL_DEFINITIONS,
  ...CHAT_TOOL_DEFINITIONS,
  ...DB_CONNECTION_TOOL_DEFINITIONS,
  ...MANAGER_TOOL_DEFINITIONS,
  TERMINAL_TYPE_TOOL_DEFINITION,
  ...SETTINGS_TOOL_DEFINITIONS,
  ...ORG_TOOL_DEFINITIONS,
] as const;
