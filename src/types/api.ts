import type { ReplyReference } from "../shared/chat-reply.ts";
import type { TurnReference } from "../shared/chat-turn-ref.ts";
import type { TabOpenRequest, TabOpenResult } from "../shared/tab-open-protocol.ts";
import type { AssistantUiRequest, AssistantUiResult, UiSummary } from "../shared/assistant-ui-protocol.ts";
/** Standard API response envelope — backend wraps all responses in this */
export interface ApiResponse<T = unknown> {
  ok: boolean;
  data?: T;
  error?: string;
}

/** Helper to create success response */
export function ok<T>(data: T): ApiResponse<T> {
  return { ok: true, data };
}

/** Helper to create error response */
export function err(error: string): ApiResponse<never> {
  return { ok: false, error };
}

/** WebSocket message types (terminal) */
export type TerminalWsMessage =
  | { type: "input"; data: string }
  | { type: "resize"; cols: number; rows: number }
  | { type: "output"; data: string };

/** WebSocket message types (chat) */
export type ChatWsClientMessage =
  | { type: "message"; clientMessageId?: string; content: string; replyTo?: ReplyReference | null;
  /** Turns of other sessions the message points at; the server validates them and grants their read. */
  turnRefs?: TurnReference[] | null;
  /** Ids of the PPM tasks the message is about; the server reads them and writes their block. */
  taskRefs?: string[] | null; permissionMode?: string; images?: Array<{ data: string; mediaType: string }>;
  /** Uploaded paths for the same images, for providers that take a file not a payload. */
  imagePaths?: string[]; model?: string; effort?: string; thinking?: boolean;
  /** An Assistant session's message: what the sending device shows, validated by the server. */
  uiSummary?: UiSummary;
  /** Sent while a turn ran, so the browser drew no bubble: the server shows it to the sender too when it goes in. */
  queued?: boolean;
  /** With `queued`: the AI reads the queue at once (Ctrl+Enter, Claude Code's Send now). */
  sendNow?: boolean;
  /** A new Claude chat's first message: run the chat in a git worktree of its own with this name. */
  worktree?: string }
  | { type: "cancel" }
  | { type: "set_model"; model: string }
  | { type: "set_effort"; effort: string }
  | { type: "set_thinking"; enabled: boolean }
  /** The mode picker: the chat takes the mode at once, a running turn included. */
  | { type: "set_permission_mode"; mode: string }
  | { type: "approval_response"; requestId: string; approved: boolean; reason?: string; data?: unknown; remember?: boolean }
  | { type: "kill_background_shell"; shellId: string }
  /** Stop one of the CLI's background tasks (`background_tasks`) directly, with no model turn. */
  | { type: "stop_background_task"; taskId: string }
  /** ppm-rs only (ppm/152): move one running Bash call to the background; answered to the sender with
   *  `background_tool_result` (`backgrounded`, `error` on a refusal). */
  | { type: "background_tool"; toolUseId: string }
  /** Take a queued message out of the queue; answered to the sender with `queue_taken_back`. */
  | { type: "queue_take_back"; id: string; discard?: boolean }
  /** Have the AI read the queue now (Claude Code's Send now). */
  | { type: "queue_send_now" }
  /** What became of a next-message suggestion (`src/shared/next-message-suggestions.ts`). */
  | { type: "suggestion_feedback"; id: string; action: "used" | "dismissed" }
  | { type: "ready" }
  /** Replay an in-progress turn after a downstream WebSocket content gap. */
  | { type: "resync" }
  /** A device's answer to `tab_open`. */
  | TabOpenResult
  /** A device's answer to `assistant_ui`. */
  | AssistantUiResult;

/**
 * One chat turn's input as the WS `message` frame carries it, minus the frame type. Derived
 * from the frame so a field added there (`imagePaths`, `replyTo`, ...) reaches the REST and
 * extension doors without a second definition drifting from the first.
 */
export type ChatSendPayload = Omit<Extract<ChatWsClientMessage, { type: "message" }>, "type">;

/** A background command (SDK Bash run_in_background) tracked for the current session. */
export interface BackgroundShell {
  shellId: string;
  command: string;
  /** Absolute path to the SDK's .output file (resolved by the spy). */
  outputPath: string;
  /** SDK tool_use id — used to correlate live bash_output deltas. */
  toolUseId: string;
  status: "running" | "stopping" | "stopped";
  startedAt: number;
}

/** Session phase for the 5-state machine (BE-owned) */
export type SessionPhase = "initializing" | "connecting" | "thinking" | "streaming" | "idle";

/** One group of edited versions of the same user message. Part of the
 *  GET /chat/sessions/:id/messages response, keyed by user-message ordinal. */
export interface VersionGroup {
  /** Ordered version session ids: parent (v1 / original) first, then children oldest-first. */
  ids: string[];
  /** Position of the queried session within `ids`. */
  currentIndex: number;
}

export type ChatWsServerMessage =
  | { type: "text"; content: string; parentToolUseId?: string }
  | { type: "thinking"; content: string; parentToolUseId?: string; end?: boolean; narration?: boolean; ms?: number }
  | { type: "tool_use"; tool: string; input: unknown; toolUseId?: string; parentToolUseId?: string }
  | { type: "tool_result"; output: string; isError?: boolean; exitCode?: number; toolUseId?: string; parentToolUseId?: string; autoApproved?: "readonly" }
  | { type: "bash_output"; toolUseId: string; content: string; lineCount: number }
  | { type: "background_registry"; sessionId: string; shells: BackgroundShell[] }
  | { type: "subagent_status"; toolUseId: string; status: import("../shared/background-agent-status").BackgroundAgentStatus }
  | { type: "approval_request"; requestId: string; tool: string; input: unknown; summary?: import("../shared/assistant-approval").ApprovalSummary; origin?: "endpoint"; questions?: import("../shared/approval-questions").NormalizedQuestion[] }
  /** This device answered an approval nothing waits on any more; nothing ran. */
  | import("../shared/assistant-approval").ApprovalStaleMessage
  | { type: "done"; sessionId: string; contextWindowPct?: number }
  | { type: "error"; message: string }
  | { type: "account_info"; accountId: string; accountLabel: string }
  | { type: "phase_changed"; phase: SessionPhase; elapsed?: number }
  | { type: "session_state"; sessionId: string; phase: SessionPhase;
      /** The last event number the session broadcast; absent from a server older than this field. */
      streamSeq?: number;
      /** The server's clock (epoch ms) when it sent this, so a browser can stamp rows on the server's clock. */
      serverTime?: number;
      pendingApproval: { requestId: string; tool: string; input: unknown; summary?: import("../shared/assistant-approval").ApprovalSummary } | null; sessionTitle: string | null; model?: string; effort?: string; thinking?: boolean; effortStatus?: import("../shared/effort-status").EffortStatus | null; turnStop?: import("../shared/turn-stop").TurnStop | null; permissionMode?: string | null; defaultPermissionMode?: string }
  /** What the session's CLI said about its effort when the turn started. */
  | { type: "effort_status"; status: import("../shared/effort-status").EffortStatus }
  /** The turn that just ended was ended by an error. Sent just before its `done`. */
  | { type: "turn_stop"; stop: import("../shared/turn-stop").TurnStop }
  | { type: "turn_events"; events: unknown[]; streamSeq?: number; truncated?: boolean }
  | { type: "message_rejected"; clientMessageId?: string; content: string; replyTo?: ReplyReference | null; turnRefs?: TurnReference[] | null; message: string }
  /**
   * A message this socket sent was taken: `content` is the text as stored and as the provider
   * gets it (blocks encoded, markers in the typed text broken). Sent to the sender only.
   */
  | { type: "message_accepted"; clientMessageId: string; content: string; /** When the server took it (epoch ms, server clock). */ serverTime?: number }
  | { type: "user_message"; content: string; clientMessageId?: string; imageCount?: number; timestamp?: string }
  /** An AI tab tool asks this device to open a tab. */
  | TabOpenRequest
  /** A PPM Assistant UI tool asks the device chatting in the session to read or act on its screen. */
  | AssistantUiRequest
  | { type: "title_updated"; title: string }
  | { type: "compact_status"; status: "compacting" | "done" }
  | { type: "ping"; streamSeq?: number };
