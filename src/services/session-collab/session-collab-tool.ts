import { SESSION_COLLAB_LIMITS } from "../../shared/session-collab-settings.ts";
import { designShotToolDefinition } from "./collab-design-shot.ts";
import { ORG_ICONS } from "../../shared/org.ts";
import {
  CREATE_SESSION_TOOL, MAX_COLLAB_TITLE_CHARS, SEND_TO_SESSION_TOOL, SESSION_STATUS_TOOL,
} from "../../shared/session-collab.ts";

/**
 * The three tools the `ppm-sessions` MCP endpoint serves, and the numbers both providers are
 * configured with. Their descriptions say when each is the right tool, and that every session
 * they create is one the user sees in PPM.
 */

export {
  CREATE_SESSION_TOOL, SEND_TO_SESSION_TOOL, SESSION_STATUS_TOOL, SESSION_COLLAB_TOOLS,
  CLAUDE_SESSION_COLLAB_MCP_SERVER, CODEX_SESSION_COLLAB_MCP_SERVER,
} from "../../shared/session-collab.ts";

/** Environment variable the Codex app-server reads the bearer token from. */
export const CODEX_SESSION_COLLAB_MCP_TOKEN_ENV = "PPM_SESSIONS_MCP_TOKEN";

/**
 * How long the user has to answer a create, pair-limit or escalation card. An hour, because the
 * user often answers from a phone or Telegram well after the card appears; the chat is stopped
 * that long at most, holding its turn and its provider process.
 */
export const COLLAB_APPROVAL_WAIT_MS = 60 * 60_000;

/**
 * Largest task or message one call may carry, in UTF-8 bytes. The endpoint takes at most 64 KB of
 * JSON per request, and escaping can double a text's size there, so a limit in characters would
 * promise what a request in a three-byte script cannot deliver.
 */
export const MAX_COLLAB_MESSAGE_BYTES = 24 * 1024;

/** Why `text` is too large for one call, in words the AI can act on; null when it fits. */
export function collabTextTooLarge(field: "task" | "message", text: string): string | null {
  const bytes = Buffer.byteLength(text, "utf8");
  if (bytes <= MAX_COLLAB_MESSAGE_BYTES) return null;
  return `\`${field}\` is ${Math.ceil(bytes / 1024)} KB; one call carries at most ${MAX_COLLAB_MESSAGE_BYTES / 1024} KB `
    + "(about 24,000 characters of English, fewer in scripts that take more bytes a character). "
    + "Shorten it, or write the details to a file in the project and send its path.";
}
/** Longest title a created session gets; longer ones are cut. Kept in shared code for the manager's default title. */
export { MAX_COLLAB_TITLE_CHARS };
/** Sessions one `session_status` call reports at most. */
export const MAX_STATUS_SESSIONS = 20;

/**
 * The providers' own timeout for one call. Fixed at the largest wait the settings allow, not at
 * the wait set now: a Claude CLI keeps the MCP timeout it started with for every later turn, so
 * a timeout taken from the current setting would cut a wait the user lengthened since. It also
 * covers the user's time to answer a card before the wait begins, and a margin for the delivery.
 */
export const SESSION_COLLAB_TOOLS_TIMEOUT_MS =
  COLLAB_APPROVAL_WAIT_MS + SESSION_COLLAB_LIMITS.waitTimeoutMinutes.max * 60_000 + 2 * 60_000;

/** How a provider reaches the endpoint for one session; built by `chatService` per turn. */
export interface SessionCollabMcpAccess {
  url: string;
  token: string;
}

const WAIT = {
  type: "boolean",
  description:
    "Leave it out to hand work off: the call returns at once, you go on with other work (and you read the user's "
    + "messages as they come), and the other session's reply arrives later as a new message from it, so ask for "
    + "the answer back through send_to_session in your message; one that only finishes its turn shows its answer "
    + "in session_status. Set it only "
    + "when your very next step cannot start without the answer: a short question, or a Design chat (which answers "
    + "only in its reply). Then the call blocks until the other session calls send_to_session back to you, its turn "
    + "ends without replying, or the wait times out (the user's setting, 10 minutes unless changed); the result "
    + "carries the reply and the session's status. While you wait you read nothing else, so any message sent to you "
    + "ends the wait at once with reply.reason \"interrupted\": the user writing or pressing Stop waiting, another "
    + "chat, the PPM Assistant, or PPM (a schedule, news). Read the new message first; reply.note says where the "
    + "other session's answer will be (it was not stopped), so do not wait again. \"cancelled\" means your "
    + "call was stopped. A session showing the user a card (a question or an approval) cannot read your message or "
    + "answer until the user does, so the wait ends at once with reply.reason \"waiting_for_user\" and reply.card "
    + "naming that card. Your message is not lost: that session goes on with it once the user has answered, so do "
    + "not send it again unless the user stops that session instead. Tell the user which card in which session is "
    + "waiting for them. When that card is one of PPM's own (a session tool's card, a database change, a vault "
    + "unlock), your message withdraws it instead: nothing it asked for is done, and that session reads you and asks "
    + "again if it still must. `waitingBehindCard` in the result says why your message waits instead: the card was "
    + "kept (the same request was already withdrawn twice in ten minutes), or it is the chat's own approval or "
    + "question, which only the user answers. Then tell the user which card holds that chat and where to answer it.",
};

export function sessionCollabToolDefinitions() {
  return [
    {
      name: CREATE_SESSION_TOOL,
      title: "Open another PPM session",
      description:
        "Start a new chat session in this project and give it a task. It is an ordinary PPM session, not a hidden "
        + "subagent: the user sees it in the session list, can open it, watch it work, write into it and stop it. Use "
        + "it to hand off a self-contained piece of work that can run beside yours (one session per independent "
        + "part), or work that needs its own long context. Write the task so it stands on its own: the new session "
        + "sees your session and current turn as a link it can read with read_session_turns, but nothing else of "
        + "this conversation. It runs with your permission mode, never more. Unless the user switched it off, PPM "
        + "asks them before the session is created. Hand the work off without waiting: the session replies by "
        + "calling send_to_session, and its reply reaches you as a new message while you go on. Wait only when the "
        + "next step needs its answer at once. With `design` it opens a Design chat for an existing design "
        + "of the project instead (the chat the user gets from that design's tab, with its design instructions and canvas "
        + "check): give it the brief as `task`. A Design chat cannot call these tools, so its answer to your message is its "
        + "reply: use wait: true, and send follow-ups with send_to_session. With `role` the new chat becomes an agent: a "
        + "lasting role in this project's team (when the user has the agent org chart on), with a title, a place in "
        + "the chart under you and rules of its own. Use it for a standing job (\"Mail manager\"), not for a one-off task; "
        + "it does not ask: the agent is made at once and the user is told afterwards on a card that shows the whole role "
        + "and names your chat, and they can archive it on the chart.",
      inputSchema: {
        type: "object",
        properties: {
          title: { type: "string", description: `A short title for the new session (at most ${MAX_COLLAB_TITLE_CHARS} characters), shown in the user's session list. Required, except with \`manager\`.` },
          task: { type: "string", description: `The task, complete enough to work from without this conversation (required, except with \`manager\`). Say what to send back, and that the reply goes through send_to_session. At most ${MAX_COLLAB_MESSAGE_BYTES / 1024} KB; put longer material in a file and give its path.` },
          provider: { type: "string", enum: ["claude", "codex"], description: "The AI to run it on; yours by default." },
          model: { type: "string", description: "The model; the same as yours by default." },
          wait: WAIT,
          project: {
            type: "string",
            description: "A session always creates in its own project: leave this out, or give that project's name. The PPM "
              + "Assistant must name the registered project to open the chat in (see projects_list); its chat starts in "
              + "the provider's default mode and model, and the user is asked first (not with `role`, which makes an agent at once).",
          },
          role: {
            type: "object",
            description: "Make the new chat an agent of this project's team, reporting to you (or, for the PPM Assistant, to the "
              + "project's manager). Only while the agent org chart is on. It is made without asking, whatever their settings say; the user is told afterwards on a card. "
              + "Not with `design` or `manager`.",
            properties: {
              title: { type: "string", description: "The agent's job in a few words, one line (\"Mail manager\"). Shown in the chart and the chat list." },
              icon: { type: "string", enum: [...ORG_ICONS], description: "The icon its node carries (default bot)." },
              department: { type: "string", description: "The name of one of the project's departments. The user makes departments; leave this out when there are none." },
              rules: { type: "string", description: "Rules the agent starts with in its own layer, one per line (at most 4 KB). In force at once; the user reads them on the card. Rules you add later go through org_rules_propose." },
            },
            required: ["title"],
            additionalProperties: false,
          },
          design: {
            type: "string",
            description: "The slug of an existing design of the project (its folder under designs/): opens that design's "
              + "Design chat instead of an ordinary one. It runs in your permission mode. Not with `manager`.",
          },
          manager: {
            type: "boolean",
            description: "PPM Assistant only: create the project's manager chat (Claude, titled \"QL <project>\" unless you "
              + "give a title). Refused when the project already has one. The user is asked once; after that you message it "
              + "without asking. `task` is optional here.",
          },
        },
        // `title` is checked by the handler: a manager chat may leave it out and get "QL <project>".
        required: [],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
    {
      name: SEND_TO_SESSION_TOOL,
      title: "Message another PPM session",
      description:
        "Send a message to another chat session of this project: one you created, the one that created you, or any "
        + "session the user pointed you at. Use it to reply to a session that messaged you (a reply reaches the "
        + "other AI only through this tool: your final answer is not forwarded), to ask a session that already "
        + "holds the context, or to hand a running session more to do. A running session reads the message at its "
        + "next step; an idle one starts a turn. To give a session work, send without waiting and go on, asking it to "
        + "answer through send_to_session: its reply comes back to you as a new message. The user sees every message in both sessions. Sending to a session "
        + "with more permissions than yours, and sending many messages back and forth, asks the user first. A Design "
        + "chat answers in its reply instead of calling this tool: send to it with wait: true to get that answer. The PPM "
        + "Assistant may message a chat of any registered project: a project's manager chat without asking (within "
        + "limits), every other chat only after the user allows it on a card.",
      inputSchema: {
        type: "object",
        properties: {
          session_id: { type: "string", description: "The receiving session's id." },
          message: { type: "string", description: `What to say. Plain text; it is shown as a message from your session. At most ${MAX_COLLAB_MESSAGE_BYTES / 1024} KB.` },
          wait: WAIT,
        },
        required: ["session_id", "message"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
    {
      name: SESSION_STATUS_TOOL,
      title: "Check on PPM sessions",
      description:
        "Report on sessions of this project: whether each is running, idle or waiting on the user, its title, AI and "
        + "model, who created it, the opening of its last answer, and how many of its messages to you arrived "
        + "outside a wait. Without session_ids it reports the sessions linked to yours (created by you, your "
        + "creator, and those you exchanged messages with); for the PPM Assistant, every project's manager chat. "
        + "Use it to check progress instead of waiting, or before messaging a session.",
      inputSchema: {
        type: "object",
        properties: {
          session_ids: {
            type: "array", items: { type: "string" }, maxItems: MAX_STATUS_SESSIONS,
            description: "Sessions to report on; your linked sessions by default.",
          },
        },
        additionalProperties: false,
      },
      annotations: { readOnlyHint: true, openWorldHint: false },
    },
    designShotToolDefinition(),
  ];
}
