/**
 * Sessions that open and message each other: the names, shapes and events the server's
 * `ppm-sessions` tools and the browser agree on. Every created session is an ordinary PPM session
 * the user can open, watch, chat into and stop.
 *
 * Claude addresses MCP tools as `mcp__<server>__<tool>`; Codex takes the server name from its
 * config key, where a hyphen is not a safe character. Neither is plain `ppm`, which a user may
 * already have as an MCP server of their own.
 */
import { CARD_TOOLS } from "./card-withdraw.ts";
import type { SessionPhase } from "../types/api.ts";
import type { ApprovalSummary } from "./assistant-approval.ts";
import { SESSION_SCHEDULE_TOOLS } from "./session-schedule-tools.ts";
import { VAULT_TOOLS } from "./vault.ts";
import { PPM_TASK_TOOLS } from "./ppm-task-tools.ts";
import { ORG_SESSION_TOOLS } from "./org-tools.ts";
import { CHAT_MODE_TOOLS, CHAT_MODEL_TOOLS } from "./chat-mode-tool.ts";
import { MANAGER_SPEC_TOOLS } from "./manager-approvals.ts";
import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";

export const CREATE_SESSION_TOOL = "create_session";
export const SEND_TO_SESSION_TOOL = "send_to_session";
export const SESSION_STATUS_TOOL = "session_status";
/** PNG screenshots of a design's variants, rendered on the server, to look at and to put on a report card. */
export const DESIGN_SCREENSHOT_TOOL = "design_screenshot";
/**
 * Review links of a design (`ppm-sessions`): `design_share_create` gives out a link anyone holding it can open, so it
 * asks the user on a card (`kind: "design_share"`) inside the tool; list and revoke run at once. Same switches and
 * intro group as the other session tools.
 */
export const DESIGN_SHARE_CREATE_TOOL = "design_share_create";
export const DESIGN_SHARE_LIST_TOOL = "design_share_list";
export const DESIGN_SHARE_REVOKE_TOOL = "design_share_revoke";
export const DESIGN_SHARE_TOOLS = [DESIGN_SHARE_CREATE_TOOL, DESIGN_SHARE_LIST_TOOL, DESIGN_SHARE_REVOKE_TOOL] as const;
export const SESSION_COLLAB_TOOLS = [CREATE_SESSION_TOOL, SEND_TO_SESSION_TOOL, SESSION_STATUS_TOOL, DESIGN_SCREENSHOT_TOOL] as const;
export type SessionCollabTool = (typeof SESSION_COLLAB_TOOLS)[number];

export const isSessionCollabTool = (name: unknown): name is SessionCollabTool =>
  (SESSION_COLLAB_TOOLS as readonly unknown[]).includes(name);

/**
 * A manager chat's report to the user through PPM Assistant. Served by the same endpoint, but no
 * Settings switch: it is listed for manager chats only, and always for them.
 */
export const REPORT_TO_ASSISTANT_TOOL = "report_to_assistant";
/**
 * Every tool the session tools' server can serve. Claude pre-approves all of them: a tool that
 * needs the user asks in a card of its own, so the manager's spec tools (whose one-time grant is
 * asked inside the tool) must not open a second "allow this tool" card on top.
 */
/** A manager writes to the PPM Assistant or to another project's manager chat (ppm/373). */
export const AI_MESSAGE_TOOLS = ["message_assistant", "message_manager"] as const;
/**
 * The tools that stand in for the `ppm` commands a chat's shell can no longer run (its chat token reaches few routes):
 * `ext_run`, `ext_install` and the worktree actions that change something ask on a card (`kind: "tool_action"`) unless
 * the chat runs in Bypass (the Assistant: unless Full mode lets the same command through);
 * `session_stop` and `session_delete` reach only the chats the caller opened. On for every chat, never switchable.
 */
export const CLI_REPLACEMENT_TOOLS = [
  "ext_list", "ext_run", "ext_install", "git_worktree", "design_create", "session_stop", "session_delete",
] as const;
export const SESSION_SERVER_TOOLS = [
  ...SESSION_COLLAB_TOOLS, ...AI_MESSAGE_TOOLS, ...DESIGN_SHARE_TOOLS, ...SESSION_SCHEDULE_TOOLS, REPORT_TO_ASSISTANT_TOOL, ...CARD_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...ORG_SESSION_TOOLS, ...CHAT_MODE_TOOLS, ...CHAT_MODEL_TOOLS, ...OPEN_FOR_USER_TOOLS,
  ...MANAGER_SPEC_TOOLS, ...CLI_REPLACEMENT_TOOLS,
] as const;

export const CLAUDE_SESSION_COLLAB_MCP_SERVER = "ppm-sessions";
export const CODEX_SESSION_COLLAB_MCP_SERVER = "ppm_sessions";

// ── Approvals ─────────────────────────────────────────────────────────────

/**
 * The `tool` of the `approval_request` a create or pair-limit card waits on. Not any provider's
 * name for a tool, so the chat can tell this approval from a provider's own and draw its own card.
 */
export const SESSION_COLLAB_APPROVAL = "ppm:session_collab";

export type SessionCollabApprovalKind = "create" | "pair_limit" | "escalation" | "message" | "schedule" | "org" | "mode" | "design_share" | "tool_action";

/**
 * Where the mode a message or a new chat runs in came from, as a card states it. `project-default`:
 * the mode the chat's project starts its chats in (`chat-permission-mode.ts`).
 */
export type SessionCollabModeSource = "running" | "stored" | "live" | "project-default" | "provider-default";

/**
 * Permission modes from least to most permissive, as PPM names them (`VALID_PERMISSION_MODES` in
 * `src/types/config.ts`; Codex sessions use the same names).
 */
export const PERMISSION_MODE_RANK: Readonly<Record<string, number>> = Object.freeze({
  plan: 0,
  default: 1,
  acceptEdits: 2,
  bypassPermissions: 3,
});

/**
 * How permissive a mode is. Callers pass each session's *effective* mode (its own, else its
 * provider's configured default). A mode PPM does not know ranks as the most permissive, so an
 * unknown target is asked about rather than trusted.
 */
export function permissionRank(mode: string | null | undefined): number {
  const rank = mode ? PERMISSION_MODE_RANK[mode] : undefined;
  return rank ?? PERMISSION_MODE_RANK.bypassPermissions!;
}

/**
 * Whether a message from a session in `senderMode` to one in `targetMode` lets the sender's AI
 * act with more rights than it has: such a send needs the user's approval (`kind: "escalation"`).
 */
export const isPermissionEscalation = (senderMode: string | null | undefined, targetMode: string | null | undefined): boolean =>
  permissionRank(targetMode) > permissionRank(senderMode);

/** The kinds of work a creator may declare for a new chat. */
export const SESSION_WORK_KINDS = ["media", "script", "codex-only", "code", "test", "review", "ops"] as const;

/** An AI asks to create a session; shown in the asking session. */
export interface SessionCollabCreateApproval {
  kind: "create";
  /** The proposed title, already sanitized by the server. */
  title: string;
  providerId: string;
  model: string | null;
  /** The whole task the new session would be given, line breaks kept: the user approves all of it. */
  task: string;
  /** Depth the new session would have (the asking session's depth + 1; 0 when the PPM Assistant asks). */
  depth: number;
  /** Set when the PPM Assistant asks: such a card is answered once, never for the whole session. */
  askedBy?: "assistant";
  /** The project the chat opens in, when it is not the asking session's own (the Assistant's create). */
  projectName?: string;
  /** The mode the new chat runs in, when the card states it. */
  permissionMode?: string;
  modeSource?: SessionCollabModeSource;
  /**
   * The PPM Assistant asks to create the project's manager chat: once it exists, the Assistant
   * messages it without asking, also while the user is away. The task may then be empty.
   */
  manager?: true;
  /** The new chat is a Design chat for this existing design. */
  design?: { slug: string; title: string };
  /** What the creator says the work is (one of `SESSION_WORK_KINDS`), when the chat was asked for on Codex. */
  workKind?: string;
  /** Why only Codex can do it, in the creator's words. */
  kindReason?: string;
  /** Asked for on `from`, but PPM starts it on `to`, and why. */
  routed?: { from: string; to: string; reason: string };
  /**
   * The new chat gets more rights than the chat asking for it (its project starts chats in a higher
   * mode): the card says so, is answered once, and is never approved by a remembered rule.
   */
  moreRightsThanCreator?: { creatorMode: string };
}

/** Two sessions reached their limit of automatic messages; shown in the sending session. */
export interface SessionCollabPairLimitApproval {
  kind: "pair_limit";
  targetSessionId: string;
  targetTitle: string;
  /** Messages sent automatically between the two within the count window. */
  sent: number;
  limit: number;
  /** How many more messages allowing grants. */
  grant: number;
  /** The window `sent` is counted in, in minutes; absent from an older server. */
  windowMinutes?: number;
  /** The task linking the two chats: allowing for the session then lasts until it closes. */
  task?: { id: string; ref: string; title: string };
}

/**
 * An AI asks to message a session that runs under a more permissive mode than its own; shown in
 * the sending session. Allowing for this session stops asking for this sender and target until
 * PPM restarts, or until the target switches to a more permissive mode than it had then.
 */
export interface SessionCollabEscalationApproval {
  kind: "escalation";
  targetSessionId: string;
  targetTitle: string;
  senderMode: string;
  targetMode: string;
  /** The whole message the sender wants to deliver, line breaks kept: the user approves all of it. */
  message: string;
}

/**
 * The PPM Assistant asks to message one of the user's chats; shown in the Assistant's session. The
 * chat then works on the message in its own permission mode, which the card names, so a chat that
 * runs every tool unasked is called out before the user allows it.
 */
export interface SessionCollabMessageApproval {
  kind: "message";
  targetSessionId: string;
  targetTitle: string;
  /** The chat's project. */
  projectName: string;
  providerId: string;
  /** The mode the message will run in, and where that came from. */
  permissionMode: string;
  modeSource: SessionCollabModeSource;
  /** The whole message, line breaks kept: the user approves all of it. */
  message: string;
}

/**
 * A chat's AI asks to create a script schedule, or to pause or turn on one of its project's
 * schedules; shown in the asking chat. The card is the same summary the PPM Assistant's schedule
 * cards carry, built by the server from what it checked. Answered once or not at all.
 */
export interface SessionCollabScheduleApproval {
  kind: "schedule";
  action: "create_script" | "enable" | "disable";
  summary: ApprovalSummary;
}

/**
 * A chat's AI asks to change the agent org chart: create a chat as an agent (`create_session` with
 * a `role`) or change an agent's title, icon, superior or department. Shown in the asking chat; the
 * summary is built by the server from what it checked, and states the whole change. Answered once or
 * not at all, whatever Settings say about creating chats: an agent is a lasting role, so the user
 * is always asked.
 */
export interface SessionCollabOrgApproval {
  kind: "org";
  action: "create_agent" | "update_member";
  summary: ApprovalSummary;
}

/**
 * A chat's AI asks to drive PPM's own web browser (a Chrome on the host, shown in a PPM window);
 * shown in the asking chat at its first browser call. The one Allow covers the whole chat for
 * `grantHours` hours (until PPM restarts if that comes first), however it is pressed; the user can
 * take the browser back in its window at any time and revoke the permission through the PPM Assistant.
 */
export interface SessionCollabBrowserApproval {
  kind: "browser";
  /** The address the first call opens, when it opens one. */
  url: string | null;
  /** How many hours one Allow lasts; absent on a card from an older server. */
  grantHours?: number;
}

/** How long one Allow on a browser card lasts when the card does not say (the server's own default). */
export const BROWSER_GRANT_HOURS_DEFAULT = 4;

/**
 * An AI (the PPM Assistant, or a manager chat for its own project) or the `ppm chat mode` command
 * asks to give a chat a more permissive mode. Shown in the asking chat, or for the command in the
 * chat being changed. The summary is built by the server from what it checked. Answered once or
 * not at all; never by Full mode or a remembered rule.
 */
export interface SessionCollabModeApproval {
  kind: "mode";
  targetSessionId: string;
  targetTitle: string;
  projectName: string;
  providerId: string;
  /** The mode the chat runs in now, and the one asked for. */
  fromMode: string;
  toMode: string;
  /** Who asked: the PPM Assistant, a manager chat, or the `ppm` command. */
  askedBy: "assistant" | "manager" | "cli";
  summary: ApprovalSummary;
}

/**
 * A project's manager chat asks, once, to manage the project's specs for the user: everything the
 * user can do in the Spec pane (`src/services/manager-approvals/`). Allowing it is kept for the
 * project until the user revokes it in Settings; it is never remembered as a rule.
 */
export interface SessionCollabSpecManagerApproval {
  kind: "spec_manager";
  projectName: string;
}

/**
 * An AI asks to give out a review link to one of the project's designs (`design_share_create`): anyone
 * holding the link can open the pinned snapshot until it expires. Answered once or not at all, for each
 * link; never by Full mode or a remembered rule.
 */
export interface SessionCollabDesignShareApproval {
  kind: "design_share";
  projectName: string;
  /** The design's slug. */
  design: string;
  /** 1, 7 or 30. */
  days: number;
  /** Epoch ms the link stops opening. */
  expiresAt: number;
  /** `"current"` (a snapshot taken now) or a snapshot id. */
  snapshot: string;
  label: string | null;
  /** Where the link will open: an origin. */
  opensAt: string;
  /** True when that is the review-only address, which reaches the review pages and nothing else of PPM. */
  reviewOnly: boolean;
}

/**
 * A chat (or the PPM Assistant) asks before one of the tools that replace a `ppm` command changes something: running or
 * installing an extension (`ext_run`, `ext_install`), removing or pruning worktrees, finishing or abandoning a stopped
 * rebase, or tagging (`git_worktree`). Not shown when the chat runs in Bypass (or Full mode lets the Assistant's command
 * through), as the `ppm` command it replaces ran unasked there. The server's summary says what will happen. Answered
 * once or not at all; never remembered.
 */
export interface SessionCollabToolActionApproval {
  kind: "tool_action";
  /** `ext_run`, `ext_install` or `git_worktree`. */
  tool: string;
  /** The project it acts in, when it acts in one. */
  projectName?: string | null;
  summary: ApprovalSummary;
}

export type SessionCollabApprovalInput =
  | SessionCollabToolActionApproval
  | SessionCollabModeApproval
  | SessionCollabDesignShareApproval
  | SessionCollabCreateApproval
  | SessionCollabPairLimitApproval
  | SessionCollabEscalationApproval
  | SessionCollabMessageApproval
  | SessionCollabScheduleApproval
  | SessionCollabOrgApproval
  | SessionCollabBrowserApproval
  | SessionCollabSpecManagerApproval;

/** The approval event held in the asking session's one approval slot. */
export interface SessionCollabApprovalRequest {
  type: "approval_request";
  requestId: string;
  tool: typeof SESSION_COLLAB_APPROVAL;
  input: SessionCollabApprovalInput;
}

/**
 * The user's answer. `allow_session` on a create card lets this session create without asking
 * again, and on an escalation card lets this sender message this target without asking again
 * (until a restart, or the target becoming more permissive); a pair-limit card offers
 * `allow_once` (grants `grant` more messages) and `deny`, plus `allow_session` (no limit for the
 * pair until the task linking them closes) when a task links them.
 */
export const SESSION_COLLAB_ANSWERS = ["allow_once", "allow_session", "deny"] as const;
export type SessionCollabAnswer = (typeof SESSION_COLLAB_ANSWERS)[number];

export const isSessionCollabAnswer = (value: unknown): value is SessionCollabAnswer =>
  (SESSION_COLLAB_ANSWERS as readonly unknown[]).includes(value);

/**
 * Narrows an approval event's input to a session-collaboration one, or null. A create on Codex once
 * carried its kind of work in `kind`; such a card is read as the create it is.
 */
export function sessionCollabApprovalInput(tool: string, input: unknown): SessionCollabApprovalInput | null {
  if (tool !== SESSION_COLLAB_APPROVAL || !input || typeof input !== "object") return null;
  const kind = (input as { kind?: unknown }).kind;
  if (kind === "schedule" || kind === "org" || kind === "mode" || kind === "tool_action") {
    const summary = (input as { summary?: unknown }).summary;
    return summary && typeof summary === "object" && typeof (summary as { headline?: unknown }).headline === "string"
      ? input as SessionCollabApprovalInput : null;
  }
  if (kind === "spec_manager") return typeof (input as { projectName?: unknown }).projectName === "string" ? input as SessionCollabApprovalInput : null;
  if (kind === "design_share") {
    const c = input as { design?: unknown; opensAt?: unknown; days?: unknown };
    return typeof c.design === "string" && typeof c.opensAt === "string" && typeof c.days === "number"
      ? input as SessionCollabApprovalInput : null;
  }
  if ((SESSION_WORK_KINDS as readonly unknown[]).includes(kind)) {
    return typeof (input as { title?: unknown }).title === "string"
      ? { ...input, kind: "create", workKind: kind } as SessionCollabCreateApproval : null;
  }
  return kind === "create" || kind === "pair_limit" || kind === "escalation" || kind === "message" || kind === "browser"
    ? input as SessionCollabApprovalInput : null;
}

const ONCE_OR_DENY: readonly SessionCollabAnswer[] = ["allow_once", "deny"];

/**
 * The answers a card offers. A pair-limit card and every card the PPM Assistant asks (a message,
 * a create) are answered one at a time: allowing the Assistant "for this session" would let it
 * write into chats unasked from then on. A pair-limit card whose two chats a task links may also
 * be allowed until that task closes (the card's `task`; the bare kind cannot say, so it answers
 * one at a time).
 */
export function sessionCollabAnswersFor(card: SessionCollabApprovalKind | SessionCollabApprovalInput): readonly SessionCollabAnswer[] {
  if (typeof card === "string") {
    return card === "pair_limit" || card === "message" || card === "schedule" || card === "org" || card === "mode" || card === "design_share" || card === "tool_action" ? ONCE_OR_DENY : SESSION_COLLAB_ANSWERS;
  }
  if (card.kind === "pair_limit") return card.task ? SESSION_COLLAB_ANSWERS : ONCE_OR_DENY;
  // One Allow is already the whole chat's: there is no second, wider answer to offer.
  if (card.kind === "browser" || card.kind === "message" || card.kind === "schedule" || card.kind === "org" || card.kind === "mode" || card.kind === "spec_manager" || card.kind === "design_share" || card.kind === "tool_action") return ONCE_OR_DENY;
  return card.kind === "create" && (card.askedBy === "assistant" || !!card.moreRightsThanCreator) ? ONCE_OR_DENY : SESSION_COLLAB_ANSWERS;
}

// ── Delivery rules ────────────────────────────────────────────────────────

/**
 * Why a send is refused before anything is asked or delivered. A design session never receives
 * messages from other sessions; a session never messages itself; the target must be in the
 * sender's project.
 */
export type SessionCollabRefusal =
  | "design_session" | "assistant_session" | "self" | "other_project" | "not_found" | "depth" | "running_limit";

/**
 * A reply that arrives after the sender stopped waiting — its wait timed out, or its turn was
 * stopped — is always delivered to the sender as a new message, starting a turn there (resuming
 * a stopped session) if none is running. It is never dropped.
 */
export const LATE_REPLY_DELIVERY = "new_message" as const;

// ── Status and results ────────────────────────────────────────────────────

/**
 * What a delivery actually did: `inserted` — handed to the running turn, which reads it at its next
 * step (Claude's input stream, a Codex steer); `queued` — the target is busy (waiting on the user,
 * compacting, or a Codex turn that cannot be steered) and it runs as soon as that is over;
 * `started` — it opened a new turn.
 */
export type SessionDelivery = "inserted" | "queued" | "started";

/** One session as `session_status` reports it, and as the linked-sessions bar draws it. */
export interface SessionStatus {
  sessionId: string;
  title: string;
  providerId: string;
  model: string | null;
  phase: SessionPhase;
  /** What the session is waiting on the user for, if anything. */
  waitingFor: "approval" | "question" | null;
  /** The session whose AI created this one, or null when a person did. */
  spawnedBy: string | null;
  /** 0 for a session a person started; a created session is its creator's depth + 1. */
  depth: number;
  /** The opening of the last answer, at most 300 characters, code fences broken. */
  lastAssistantText: string | null;
  /**
   * Messages this session sent to the caller that no turn of the caller has taken yet (a reply
   * returned as a wait's result never counts), since the caller last asked.
   */
  unreadReplies: number;
  /** ISO time of the session's last activity, when known. */
  updatedAt: string | null;
}

/** What a session is stuck on when it waits for the user: the card on its screen. */
export interface WaitingCard {
  kind: "approval" | "question";
  /** The card's question or what it asks to run, at most {@link WAITING_CARD_TITLE_MAX} characters. */
  title: string;
}

export const WAITING_CARD_TITLE_MAX = 160;

/**
 * How a `wait: true` call ended. A session showing the user a card cannot read the message or
 * answer until the user does, so the wait ends at once with that card (`card`) rather than
 * sitting out its timeout; the message is not lost, the session goes on with it once answered.
 */
export type SessionWaitOutcome =
  | { replied: true; text: string; turnId?: string; sentAt: string }
  | { replied: false; reason: "turn_ended_without_reply" | "timeout" | "cancelled" }
  | { replied: false; reason: "waiting_for_user"; card: WaitingCard }
  | { replied: false; reason: "interrupted"; by: WaitInterruption; note: string };

/**
 * Who ended a wait by writing to the waiting session. A waiting chat stands still inside one tool
 * call, and nothing sent to it is read until that call returns, so any message that reaches it ends
 * its waits: the user's own (typed, a card answered from Telegram, or Stop waiting), another chat's,
 * the PPM Assistant's, or PPM's (a schedule, manager news, a task notice, an extension). `queued`
 * is a message that goes in only once the waiting chat's turn is over (a schedule or a watch report
 * never joins a running turn, an Assistant message sent `later`): the chat should finish its turn.
 */
export interface WaitInterruption {
  kind: "user" | "session" | "assistant" | "ppm";
  /** The writing chat, for `session` and `assistant`. */
  sessionId?: string;
  /** Its title, one line, at most {@link WAITING_CARD_TITLE_MAX} characters. */
  title?: string;
  queued?: boolean;
  /** The user pressed Stop waiting on the tool's card: no message came, they want you to go on. */
  stopped?: boolean;
}

/**
 * What the waiting AI is told when a message ended its wait, as plain words in the tool's answer:
 * read the new message first, and where the other session's answer will be. That session was not
 * stopped, but it may never send a message back (it may only finish its turn, and a chat cannot
 * message the PPM Assistant at all), so the note promises a message only where one will come.
 * `answersInReply`: a Design chat, which answers only in its own reply. `managerNews`: the PPM
 * Assistant waiting on a manager chat, whose answer PPM brings back as manager news.
 */
export function waitInterruptedNote(by: WaitInterruption, opts: { answersInReply?: boolean; managerNews?: boolean } = {}): string {
  const tail = opts.answersInReply
    ? " The Design chat was not stopped, but it answers only in its own reply, never as a message to you: "
      + "read its answer later with session_status or read_session_turns rather than sending again."
    : opts.managerNews
      ? " The manager chat was not stopped: its answer comes back to you later as manager news, so do not "
        + "send again or wait for it again."
      : " The other session was not stopped and keeps working. If it replies with send_to_session, that "
        + "arrives as a new message; if it only finishes its turn, its answer shows in session_status. "
        + "Look there rather than sending the request again or waiting again.";
  if (by.stopped) return `The user stopped this wait so you can go on with other work.${tail}`;
  const who = by.kind === "user" ? "The user"
    : by.kind === "assistant" ? "The PPM Assistant"
    // Another AI's title: quoted as data, never spliced in as words of the note.
    : by.kind === "session" ? (by.title ? `The chat ${JSON.stringify(by.title)}` : "Another chat")
    : "PPM";
  const then = by.queued
    ? "It goes in once this turn ends: finish the step you are on and end your turn."
    : "Read it now and act on it.";
  return `${who} sent you a message, so this wait ended. ${then}${tail}`;
}

export interface CreateSessionResult {
  sessionId: string;
  title: string;
  providerId: string;
  model: string | null;
  status: SessionStatus;
  reply?: SessionWaitOutcome;
}

export interface SendToSessionResult {
  delivered: SessionDelivery;
  status: SessionStatus;
  reply?: SessionWaitOutcome;
  /**
   * Set when the message waits behind a card the receiving chat stands on (a provider's approval or
   * question, or a card of PPM's own, which a message from an AI never withdraws): which card, and why.
   */
  waitingBehindCard?: string;
}

export interface SessionStatusResult {
  sessions: SessionStatus[];
}

// ── Links ─────────────────────────────────────────────────────────────────

export type SessionLinkRelation = "parent" | "child" | "messaged";

/** Another session linked to one: its creator, a session it created, or one it exchanged messages with. */
export interface SessionLink {
  sessionId: string;
  relations: SessionLinkRelation[];
  /**
   * When the two sessions last interacted with each other (epoch ms): one created the other, one
   * messaged the other, or a wait on the other ended. Absent when PPM never recorded one.
   */
  lastInteractionAt?: number;
}

// ── Global events (`/ws/global`) ──────────────────────────────────────────

export const SESSION_CREATED_EVENT = "session:created";
export const SESSION_LINK_CHANGED_EVENT = "session:link_changed";
export const SESSION_COLLAB_APPROVAL_EVENT = "session:collab_approval";

/** A session tool created a session: session lists refresh without a reload. */
export interface SessionCreatedEvent {
  type: typeof SESSION_CREATED_EVENT;
  sessionId: string;
  providerId: string;
  projectName: string;
  title: string;
  spawnedBy: string | null;
  /**
   * The creator's title and provider, as the server knows them: a session list that never loaded
   * the creator (an older session, past its first page) can still say who created this one.
   */
  parentTitle?: string | null;
  parentProviderId?: string | null;
  depth: number;
  /** ISO time. */
  createdAt: string;
}

/** The links of these sessions changed (a spawn, a first message between two sessions). */
export interface SessionLinkChangedEvent {
  type: typeof SESSION_LINK_CHANGED_EVENT;
  projectName: string;
  sessionIds: string[];
}

/** A create or pair-limit card appeared in, or left, a session. */
export interface SessionCollabApprovalEvent {
  type: typeof SESSION_COLLAB_APPROVAL_EVENT;
  projectName: string;
  sessionId: string;
  requestId: string;
  state: "pending" | "resolved";
  input?: SessionCollabApprovalInput;
  answer?: SessionCollabAnswer;
}

/** A chat was deleted on the server (by any door: the list, a tool, the CLI): it leaves every open list at once. */
export const SESSION_DELETED_EVENT = "session:deleted";

export interface SessionDeletedEvent {
  type: typeof SESSION_DELETED_EVENT;
  sessionId: string;
  projectName: string;
}

export type SessionCollabGlobalEvent = SessionCreatedEvent | SessionLinkChangedEvent | SessionCollabApprovalEvent | SessionDeletedEvent;

/** The longest title a session tool gives a new session, a manager chat's default title included. */
export const MAX_COLLAB_TITLE_CHARS = 60;
