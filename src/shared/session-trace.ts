/**
 * Shapes shared by the session trace's writers: the server (agent runs) and the browser
 * (`POST /api/trace`). See `docs/architecture/plugins-and-tracing.md`.
 */

/** Who wrote a row: a provider's stream, PPM itself (inputs, outcomes), or a browser tab. */
export type TraceSource = "agent" | "server" | "browser";

/** Which door a run came through. The browser path is `ws`; `browser` is only for client rows. */
export type TraceOrigin =
  | "ws"
  | "scheduler"
  /** PPMBot's runs. PPMBot is gone and writes none; kept because older traces carry it. */
  | "ppmbot"
  | "group-chat"
  | "jira"
  | "cli"
  | "proxy"
  /** Another session's AI, through PPM's session tools (`src/server/ws/chat-inject.ts`). */
  | "session"
  /** The provider asked for a turn of its own (`provider_continue`). */
  | "provider"
  /**
   * PPM continuing a chat whose turn it stopped at a safe point to put a new permission mode in
   * force (`mode_continue`, a provider that cannot switch mid-turn: Codex).
   */
  | "mode_change"
  /** A turn an extension started over RPC or the headless REST route. */
  | "extension"
  /** Spec mode: an approval the user gave in the Spec pane, or a task Run all handed to a chat. */
  | "spec"
  | "browser"
  /** A message the PPM Assistant sent into a chat, with the user's approval. */
  | "assistant"
  /** The user answering a manager chat's approval or question on one of PPM Assistant's cards. */
  | "assistant_card"
  /** The user, typing or pressing a button on Telegram. */
  | "telegram"
  /** The server reporting on a chat the PPM Assistant was asked to watch. */
  | "watch"
  /**
   * A session schedule sending its prompt into an existing chat. Not `scheduler`, which is a
   * prompt or script schedule posting into a chat of its own through the chat socket.
   */
  | "schedule"
  /** PPM sending what the user chose on its own screens (PPM Tasks) into a chat. */
  | "ppm_ui"
  /** A chat's running turn stopped so that the chat could be deleted. */
  | "delete"
  | "unknown";

/** Most entries one `POST /api/trace` may carry; a larger batch is refused whole. */
export const TRACE_INGEST_MAX_BATCH = 50;

/** Largest serialised payload one browser entry may carry; a larger entry is dropped. */
export const TRACE_INGEST_MAX_PAYLOAD_BYTES = 16 * 1024;

/** A device id as `device-id.ts` mints it (a UUID) — anything else is refused. */
export const TRACE_DEVICE_ID_RE = /^[A-Za-z0-9-]{8,64}$/;

/** Row types a browser may write. Anything else in a batch is dropped. */
export const BROWSER_TRACE_TYPES = [
  "console_log",
  "console_info",
  "console_debug",
  "console_warn",
  "console_error",
  "browser_error",
  "unhandled_rejection",
  "render_error",
  "chunk_error",
  "entry_never_ran",
  "console_dropped",
] as const;

export type BrowserTraceType = (typeof BROWSER_TRACE_TYPES)[number];

export interface BrowserTraceEntry {
  /** The browser's clock when it happened; the server corrects it by `sentAt`. */
  ts: number;
  type: BrowserTraceType;
  /** The chat session the tab was showing, so the row joins that session's trace. */
  refId: string | null;
  payload: Record<string, unknown>;
}

export interface BrowserTraceBatch {
  deviceId: string;
  /** The browser's clock at send time, so a skewed clock can be corrected. */
  sentAt: number;
  entries: BrowserTraceEntry[];
}
