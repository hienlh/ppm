export interface SendMessageOpts {
  /** PPM's bounded, project-scoped shared instructions; kept separate from user text. */
  sharedContext?: string;
  permissionMode?: import("./config").PermissionMode | string;
  priority?: 'now' | 'next' | 'later';
  images?: Array<{ data: string; mediaType: string }>;
  /**
   * Uploaded paths for the same attachments, for providers that take a file rather than a
   * payload. Codex's turn input accepts `localImage` by path and has no base64 form, so an
   * image reaches it this way or not at all.
   */
  imagePaths?: string[];
  /** Per-session model override; falls back to provider config model when absent */
  model?: string;
  /**
   * Claude only, honoured on a new session's first turn: run the chat in a git worktree of its
   * own with this name (`--worktree`; `src/shared/session-worktree.ts`).
   */
  worktree?: string;
  /** Override the provider's 1M-context setting for this call (false = never add the
   *  [1m] suffix). Used by lightweight calls (e.g. the group-chat router) whose small
   *  model may not support a 1M window. Falls back to provider config when absent. */
  oneMContext?: boolean;
  /** Per-query turn cap; falls back to provider config max_turns when absent */
  maxTurns?: number;
  /** Per-session effort override (low|medium|high|xhigh|max); falls back to provider config */
  effort?: string;
  /** Per-session thinking tri-state (see THINKING_ADAPTIVE); falls back to provider config */
  thinkingBudget?: number;
  /**
   * Design session instruction block. Resolved by `chatService.prepareSendOptions` from the
   * session's stored design slug and stripped from whatever the caller passed, so it is
   * always server-built. Claude appends it to the system prompt, Codex sends it as
   * `developerInstructions`.
   */
  designInstructions?: string;
  /** Set alongside `designInstructions`; selects the design permission policy. */
  designSession?: boolean;
  /**
   * The design MCP endpoint (`design_check`) for this session: a URL on the port this server
   * actually listens on and the session's capability token. Server-built like
   * `designInstructions`; absent when the process serves no HTTP (the CLI).
   */
  designMcp?: { url: string; token: string };
  /**
   * The tab-tools MCP endpoint (`open_file`, `open_preview`) for this session, present while
   * the user has either on in Settings → Tools and never for a design session. Server-built
   * like `designMcp`.
   */
  tabToolsMcp?: { url: string; token: string };
  /**
   * The database tools' MCP endpoint (`db_query`, `open_query`, `db_execute`) for this session,
   * present while a saved connection is available to the AI chat and one of the three is on in
   * Settings → Tools, and never for a design session. Server-built like `designMcp`.
   */
  dbToolsMcp?: { url: string; token: string };
  /**
   * Instructions an extension bound to this session, appended to the system prompt.
   * Server-built by `chatService.prepareSendOptions` from the session's binding; a caller's
   * copy is discarded.
   */
  extensionInstructions?: string;
  /**
   * The bound extension's tool policy: when present it decides every tool the chat may use,
   * the session runs outside bypass mode, and it gets no tab, database or inherited MCP tools.
   * Server-built like `extensionInstructions`.
   */
  extensionToolPolicy?: import("../shared/extension-session-binding.ts").ExtensionToolPolicy;
  /**
   * The extension toolsets' MCP endpoint (`ppm-ext`) for a session whose binding names toolsets:
   * a URL on the port this server listens on and the session's capability token. Server-built
   * like `extensionInstructions`; absent when the process serves no HTTP (the CLI).
   */
  extensionMcp?: { url: string; token: string };
  /**
   * The session tools' MCP endpoint (`create_session`, `send_to_session`, `session_status`) for
   * this session, present while one of them is on in Settings → Tools, and never for a design
   * session. Server-built like `designMcp`.
   */
  sessionCollabMcp?: { url: string; token: string };
  /** Spec mode's tools (`/api/specs-mcp`); server-built per turn like the others. */
  specMcp?: { url: string; token: string };
  /**
   * The browser's id for the message being sent (its optimistic bubble), opaque to the provider.
   * Handed back on `turn_started` so the browser learns which turn that message opened.
   */
  clientMessageId?: string;
  /**
   * PPM Assistant instruction block, server-built by `chatService.prepareSendOptions` for an
   * Assistant session and stripped from whatever the caller passed, like `designInstructions`.
   * Delivered the same way: Claude appends it, Codex sends it as `developerInstructions`.
   */
  assistantInstructions?: string;
  /**
   * Set alongside `assistantInstructions`; selects the Assistant permission policy, which a
   * provider applies whatever `permissionMode` says.
   */
  assistantSession?: boolean;
  /**
   * The PPM Assistant's own MCP endpoint (`/api/assistant-mcp`) and the session's capability
   * token for it. Server-built for an Assistant session only, never taken from a caller.
   */
  assistantMcp?: { url: string; token: string };
  /**
   * The MCP servers the user connected for the Assistant in Settings → PPM Assistant, the enabled
   * ones, secrets included. Server-built for an Assistant session only, never taken from a caller;
   * an Assistant session loads these and its own server, and none of the user's other servers.
   */
  assistantMcpServers?: import("../shared/assistant-settings.ts").AssistantMcpServer[];
  /**
   * What the device that sent an Assistant session's message shows, as that device reported it.
   * Consumed by `chatService.prepareSendOptions`, which validates and cleans it into an entry of
   * the shared-context block, and never handed to a provider; ignored for any other session.
   */
  uiSummary?: import("../shared/assistant-ui-protocol.ts").UiSummary;
  /**
   * The channel the user typed this message on, when it is not a PPM screen. Consumed by
   * `chatService.prepareSendOptions`, which tells an Assistant session that no screen is attached
   * to the turn, and never handed to a provider.
   */
  channel?: "telegram";
  /**
   * What a chat the Assistant was asked to watch did, when PPM itself wakes an Assistant session
   * to report it. Consumed by `chatService.prepareSendOptions`, which renders it into the
   * shared-context block — never into the stored message, which is a fixed opener — and never
   * handed to a provider; ignored for any other session.
   */
  watchEvents?: WatchEventNotice[];
  /** News from manager chats in a turn PPM started; rendered beside `watchEvents`, the same way. */
  wakeNews?: import("../shared/assistant-wake-news.ts").WakeNewsNotice[];
  /**
   * One line naming the `ppm <name>` commands enabled extensions contribute
   * (`extension-cli-hint.ts`). Server-built by `chatService.prepareSendOptions`, which drops any
   * caller value, so no client text reaches the instructions. Claude appends it to the system
   * prompt after the design block, Codex joins it to `developerInstructions`.
   */
  extensionCliHint?: string;
  /**
   * The id a message sent while a turn runs is queued under (`src/shared/chat-queue.ts`). A
   * provider with {@link AIProvider.cancelQueuedMessage} tags the push with it and reports its
   * progress as `queue_lifecycle` events.
   */
  queueId?: string;
}

/** How a watched chat's run ended, as the Assistant is told it. */
export type WatchEventKind = "done" | "stopped" | "interrupted" | "expired";

/**
 * One watched chat's news. Everything here except `kind` and the ids comes from that chat or its
 * user, so it is data: `watch-event-text.ts` cleans and labels it before a model sees it.
 */
export interface WatchEventNotice {
  watchId: string;
  kind: WatchEventKind;
  project: string;
  sessionId: string;
  providerId: string;
  title: string;
  /** The opening of the chat's final answer, for `done`. */
  finalText?: string;
  /** What stopped the chat, for `stopped`. */
  stopReason?: string;
  /** When it happened, epoch milliseconds. */
  at: number;
}

/**
 * How a chat's new permission mode reached its live subprocess (`AIProvider.setLivePermissionMode`).
 * `next_tool_call`: the running CLI took it and decides the turn's next call in it (Claude).
 * `safe_point`: the provider stops the running turn between two tool calls, never while one runs,
 * and then emits `mode_continue` so the chat goes on in the new mode (Codex, whose policy is fixed
 * per turn). `next_turn`: nothing was running; the next turn starts in it.
 */
export type LiveModeSwitch =
  | {
    ok: true; takesEffect: "next_tool_call" | "safe_point" | "next_turn";
    /**
     * `safe_point` only: a spawned agent is running, so no safe point comes until it finishes, and
     * the turn keeps its old policy until then (an interrupt could cut the agent's own command).
     */
    waitingFor?: "agent";
  }
  | { ok: false; reason: string };

export interface AIProvider {
  id: string;
  name: string;
  /** Handles opts.sharedContext without using it as the user's saved message/title. */
  supportsSharedContext?: boolean;
  /** Delivers opts.designInstructions to the model on every turn. Only such providers may
   *  host a design session; anywhere else the instructions would be silently dropped. */
  supportsDesignInstructions?: boolean;
  /** Delivers opts.assistantInstructions on every turn and enforces the Assistant permission
   *  policy when opts.assistantSession is set. Only such providers may run an Assistant
   *  session; anywhere else it would be an ordinary chat in the user's chosen mode. */
  supportsAssistantSessions?: boolean;
  /** Delivers opts.extensionInstructions and enforces opts.extensionToolPolicy. Only such
   *  providers may host a session an extension binds. */
  supportsExtensionBinding?: boolean;
  /** Additional instruction/memory sources; never return credentials or transcripts. */
  getSharedContextSources?(projectPath: string): Array<{ path: string; directory?: boolean; indexOnly?: boolean }>;

  // Session lifecycle (required)
  createSession(config: SessionConfig): Promise<Session>;
  resumeSession(sessionId: string): Promise<Session>;
  listSessions(): Promise<SessionInfo[]>;
  deleteSession(sessionId: string): Promise<void>;

  // Streaming (required)
  sendMessage(
    sessionId: string,
    message: string,
    opts?: SendMessageOpts,
  ): AsyncIterable<ChatEvent>;

  // Optional capabilities — providers implement what they support
  /** Start the process a chat about to be created will run on, ahead of its first message. */
  prewarm?(input: PrewarmInput): Promise<void>;
  /** One prompt, one answer, with no chat session behind it and nothing in the chat list. */
  completeOnce?(input: OneShotInput): Promise<OneShotResult>;
  resolveApproval?(requestId: string, approved: boolean, data?: unknown): void;
  onToolApproval?: (callback: ToolApprovalHandler) => void;
  abortQuery?(sessionId: string, source?: string): void;
  getMessages?(sessionId: string): Promise<ChatMessage[]>;
  /** Every message in the transcript, including the segments before each compaction.
   *  `getMessages` answers with the resumable *conversation*; this answers with the
   *  whole history. Only the search index asks for it — see `indexSession`. */
  getFullMessages?(sessionId: string): Promise<ChatMessage[]>;
  listSessionsByDir?(dir: string, opts?: { limit?: number; offset?: number }): Promise<SessionInfo[]>;
  ensureProjectPath?(sessionId: string, path: string): void;
  setForkSource?(sessionId: string, sourceSessionId: string): void;
  forkAtMessage?(sessionId: string, messageId: string, opts?: { title?: string; dir?: string }): Promise<{ sessionId: string }>;
  markAsResumed?(sessionId: string): void;
  isAvailable?(): Promise<boolean>;
  listModels?(): Promise<ModelOption[]>;
  /**
   * Skills the provider's own runtime would resolve for this session, for
   * providers that own a skill system PPM cannot read off disk. Implemented by
   * codex; absent for Claude, whose skills come from the shared disk discovery.
   * `cwd` stands in for a session's project when there is no session yet.
   */
  listSkills?(sessionId?: string, cwd?: string): Promise<import("../providers/codex-app-server/codex-protocol").CodexSkill[]>;
  /** Drop runtime skill discovery results after a user requests a refresh. */
  invalidateSkillsCache?(): void;
  /** Provider-specific usage/quota (rate limits). Used by GET /chat/usage. */
  getUsage?(sessionId?: string, pickedAccountId?: string): Promise<UsageInfo>;
  /** True when a live streaming subprocess exists for this session */
  hasStreamingSession?(sessionId: string): boolean;
  /**
   * Put a new permission mode in force in the session's live subprocess without restarting it.
   * `ok: false` when it cannot (no subprocess, a policy session, a CLI that refuses), and the chat
   * then restarts the subprocess at its next idle moment. Absent for a provider that cannot do it.
   */
  setLivePermissionMode?(sessionId: string, mode: string): Promise<LiveModeSwitch>;
  /**
   * Whether the session's subprocess is running a turn, including one it opened by itself (a
   * background task's notification) that the chat's phase shows only once its first content
   * arrives. Nothing may release the subprocess as idle while this holds.
   */
  isTurnInFlight?(sessionId: string): boolean;
  /**
   * Whether a message pushed under `clientMessageId` still waits to open its turn. False once it
   * opened one, and once it is gone without opening any (the subprocess was stopped with it in
   * its queue). Absent for a provider that cannot say.
   */
  isMessageQueued?(sessionId: string, clientMessageId: string): boolean;
  /**
   * The provider queues a message pushed mid-turn itself and reads it at its next step (Claude).
   * Takes a queued message back by its `queueId`; false when it was already being read.
   */
  cancelQueuedMessage?(sessionId: string, queueId: string): Promise<boolean>;
  /** Have the AI read what is queued now rather than at its next step (Claude's Send now). */
  sendQueuedNow?(sessionId: string): Promise<void>;
  /**
   * The effort the session's live subprocess sends and what overrides the pick there; null
   * when none is running or it cannot say. Only providers whose effort can be overridden
   * outside PPM implement it.
   */
  readEffortStatus?(sessionId: string): Promise<import("../shared/effort-status").EffortStatus | null>;
  /** The same overrides, worked out from settings files for a session nothing has started yet. */
  estimateEffortStatus?(projectPath: string | undefined, model?: string): import("../shared/effort-status").EffortStatus;
  /** Prompt-cache lifetime for this session, in ms — how long holding its subprocess pays. */
  promptCacheTtlMs?(sessionId: string): number;
}

export interface ModelOption {
  value: string;
  label: string;
  /** The model the provider itself picks when the user has not chosen one ("Auto"). */
  isDefault?: boolean;
  /** Effort levels this model supports when known per model (e.g. Antigravity's effort-suffixed models). */
  supportedEfforts?: ("low" | "medium" | "high" | "xhigh" | "max")[];
}

export interface Session {
  id: string;
  providerId: string;
  title: string;
  projectName?: string;
  projectPath?: string;
  createdAt: string;
  /** Per-session model override (e.g. claude-opus-4-8); falls back to provider config default */
  model?: string;
}

export interface SessionConfig {
  providerId?: string;
  projectName?: string;
  projectPath?: string;
  title?: string;
  /**
   * Take the CLI `prewarm` started in this project, if one is waiting. Only the new-chat
   * route asks: a scheduled run or a bot taking it would leave the tab it was started for
   * to boot one of its own.
   */
  adoptWarmSpare?: boolean;
}

/** What `completeOnce` is asked. Only the first four fields are required. */
export interface OneShotInput {
  prompt: string;
  /** Replaces the provider's own system prompt; the provider's default when absent. */
  systemPrompt?: string;
  model: string;
  /** Reasoning effort, where the provider takes one. */
  effort?: "low" | "medium" | "high";
  /**
   * No extended thinking, where the provider would otherwise think first. A mechanical task (tidying
   * a transcript) gains nothing from it: Claude Haiku spent ~32 s and ~3.5k thinking tokens on a
   * one-sentence clean-up before answering.
   */
  noThinking?: boolean;
  /** Wall-clock limit for the whole call. */
  timeoutMs?: number;
  /** Ask for an answer shaped by this JSON Schema, natively where the provider can. */
  jsonSchema?: Record<string, unknown>;
  /** Let the model search and read the web. */
  webSearch?: boolean;
  /** Run on this account instead of the provider's own pick (which may move its rotation). */
  accountId?: string;
  /** Aborting stops the provider call itself, not just the wait for it. */
  signal?: AbortSignal;
}

export interface OneShotResult {
  text: string;
  /** The provider's native structured answer, when it gave one. */
  structured?: unknown;
  inputTokens: number;
  outputTokens: number;
  /** What the call cost, where the provider reports it. */
  costUsd?: number;
  /** Web searches the call ran, billed apart from tokens; absent when there were none. */
  webSearches?: number;
  /** The account that answered; absent when the provider's own sign-in did. */
  accountId?: string;
}

/** What `prewarm` needs to start the CLI a new chat's first message will run on. */
export interface PrewarmInput {
  projectPath: string;
  /** The account the new-chat tab claimed, which its session will be bound to. */
  accountId?: string;
  /** The per-session picks the first message will carry. */
  opts?: Pick<SendMessageOpts, "permissionMode" | "model" | "effort" | "thinkingBudget">;
}

export interface ProjectTag {
  id: number;
  projectPath: string;
  name: string;
  color: string;
  sortOrder: number;
}

export interface SessionInfo {
  id: string;
  providerId: string;
  title: string;
  projectName?: string;
  createdAt: string;
  updatedAt?: string;
  pinned?: boolean;
  /** The project's manager chat: the one PPM Assistant talks to about the project. */
  manager?: true;
  tag?: { id: number; name: string; color: string } | null;
  /** Design this session belongs to; null/absent for an ordinary chat. */
  designSlug?: string | null;
  /** The session whose AI created this one; null/absent when a person started it. */
  spawnedBy?: string | null;
  /** That session's title, when PPM has one for it. */
  parentTitle?: string | null;
  /** Archived by hand, or `kept` once un-archived (`src/shared/session-archive.ts`). */
  archive?: import("../shared/session-archive").SessionArchiveState | null;
  /** The git worktree the chat runs in, when it has one of its own (`src/shared/session-worktree.ts`). */
  worktree?: import("../shared/session-worktree").SessionWorktree | null;
}

/**
 * Keeps every history surface in the same order: the project's manager chat first, then pinned
 * conversations, then the conversation most recently written to. Older providers may not
 * expose an update timestamp, so their creation time remains the fallback.
 */
export function compareSessionsByActivity(a: SessionInfo, b: SessionInfo): number {
  if (a.manager && !b.manager) return -1;
  if (!a.manager && b.manager) return 1;
  if (a.pinned && !b.pinned) return -1;
  if (!a.pinned && b.pinned) return 1;
  return sessionActivityTime(b) - sessionActivityTime(a);
}

function sessionActivityTime(session: SessionInfo): number {
  const updated = session.updatedAt ? Date.parse(session.updatedAt) : NaN;
  if (Number.isFinite(updated)) return updated;
  const created = Date.parse(session.createdAt);
  return Number.isFinite(created) ? created : 0;
}

export interface SessionListResponse {
  sessions: SessionInfo[];
  hasMore: boolean;
}

export interface ChatSearchResult {
  sessionId: string;
  providerId?: string;
  title: string | null;
  /** Highlighted excerpt (may contain <mark>…</mark>); equals title for title-only matches. */
  snippet: string;
  /** Stable ChatMessage id to scroll to; empty for title-only matches. */
  messageId: string;
  matchedIn: "title" | "content";
  ts: string;
  pinned?: boolean;
  tag?: { id: number; name: string; color: string } | null;
  /** Set for a design session, so a result opens in its design tab rather than as a chat. */
  designSlug?: string | null;
}

export interface ChatSearchResponse {
  results: ChatSearchResult[];
  indexing: { total: number; indexed: number; running: boolean };
}

export interface LimitBucket {
  utilization: number;
  resetsAt: string;
  resetsInMinutes: number | null;
  resetsInHours: number | null;
  windowHours: number;
}

export interface UsageInfo {
  /** Cumulative cost across the session */
  totalCostUsd?: number;
  /** Cost of the last query only (resets each query) */
  queryCostUsd?: number;
  /** 0–1 utilization for five_hour limit */
  fiveHour?: number;
  /** 0–1 utilization for seven_day limit */
  sevenDay?: number;
  /** ISO timestamp when five_hour limit resets */
  fiveHourResetsAt?: string;
  /** ISO timestamp when seven_day limit resets */
  sevenDayResetsAt?: string;
  /** Detailed limit buckets from ccburn */
  session?: LimitBucket;
  weekly?: LimitBucket;
  weeklyOpus?: LimitBucket;
  weeklySonnet?: LimitBucket;
  /** Claude's per-model weekly limits ("Fable", …), labelled by model. */
  weeklyScoped?: ScopedLimitBucket[];
  /** Codex's free rate-limit resets still available to this account. */
  resetCredits?: ResetCredits;
  /** Claude's free limit resets ("Reset for free" on claude.ai) held by this account. */
  limitResets?: ClaudeLimitResets;
  activeAccountId?: string;
  activeAccountLabel?: string;
  /** ISO time these limits were read from the provider. */
  lastFetchedAt?: string;
}

/** A weekly limit that applies to one model only, named as the provider names it. */
export interface ScopedLimitBucket extends LimitBucket {
  label: string;
  /** Antigravity: the quota group the bucket belongs to ("Claude and GPT models"). */
  group?: string;
}

/** Free "reset my rate limits" credits Codex grants an account. */
export interface ResetCredits {
  /** How many can still be used. */
  available: number;
  /** ISO time the soonest-expiring one lapses, if any is available. */
  nextExpiresAt?: string;
  /** What the soonest one resets, as Codex words it ("Full reset (Weekly + 5 hr)"). */
  title?: string;
  /** Codex's opaque id of that soonest-expiring credit — the one "Use reset" spends. */
  nextCreditId?: string;
  /** Every credit still available, soonest to lapse first. */
  credits?: Array<{ id: string; title?: string; expiresAt?: string }>;
}

/**
 * One grant of Claude's free limit resets (Anthropic's `cedar_ember` program), as the usage
 * read reports it. Limit names (`clears`, `blocking`, `percentUsed` keys) are Anthropic's:
 * `five_hour`, `seven_day`, `seven_day_overage_included` (what Fable used of the week), …
 */
export interface ClaudeLimitResetGrant {
  id: string;
  /** Anthropic's own description ("One full limit reset (November 2026)"). */
  label: string;
  /** What kind of reset this is, as Claude Code groups them. */
  kind: "session" | "weekly" | "full" | "fable";
  resetsLeft: number;
  resetsTotal: number;
  /** ISO time it lapses, when it does. */
  endsAt?: string;
  clears: string[];
  /** Also gives back what Fable used of the weekly limit. */
  givesBackWeekly: boolean;
  paused: boolean;
  /** Anthropic would accept it right now. */
  usableNow: boolean;
  /** Usable only once a limit it refills is reached. */
  useRequiresLimit: boolean;
  /** Limits that, while reached, keep this one from being used. */
  blocking: string[];
  /** 0–100 per limit it clears. */
  percentUsed: Record<string, number>;
  unavailableReason?: string;
}

export interface ClaudeLimitResets {
  grants: ClaudeLimitResetGrant[];
  /** The account is at a limit right now. */
  atLimit: boolean;
  /** The limits it is at. */
  exhausted: string[];
  /** A reset was used moments ago; none until this ISO time. */
  cooldownUntil?: string;
  /** When the weekly limit resets — a Claude reset does not move it. */
  weeklyResetsAt?: string;
}

/** Result subtype from SDK ResultMessage */
/** One earlier turn a recovered chat sent to its new Claude session, as "What was sent" lists it. */
export interface ResumeHandoffEntry {
  /** The turn's place in the conversation, 1 for the first. */
  n: number;
  user: string;
  answer: string;
  /** "Edit ×3, Bash", when tools ran. */
  tools?: string;
}

export type ResultSubtype =
  | "success"
  | "error_max_turns"
  | "error_max_budget_usd"
  | "error_during_execution"
  | "error_auth"
  /** Claude Code no longer had the conversation and PPM did not carry it over (`claude-session-missing.ts`). */
  | "error_session_missing";

export type ChatEvent =
  | { type: "queue_lifecycle"; id: string; state: import("../shared/chat-queue").QueueLifecycleState }
  | { type: "text"; content: string; parentToolUseId?: string; arrivalSeq?: number }
  /** Claude's own guess at the person's next message (opt-in `promptSuggestions`), after the turn's `done`. */
  | { type: "prompt_suggestion"; text: string }
  | { type: "thinking"; content: string; parentToolUseId?: string; arrivalSeq?: number }
  | {
      type: "tool_use"; tool: string; input: unknown; toolUseId?: string; parentToolUseId?: string; children?: ChatEvent[];
      /** Terminal state of a backgrounded Agent/Task, once its `<task-notification>` arrives.
       *  Absent on a launched-but-unfinished agent — the card renders that as still running. */
      bgStatus?: import("../shared/background-agent-status").BackgroundAgentStatus;
      /** Agent/Task only: distinct child tool_use ids counted as "steps" so far — a Set-like
       *  array kept stable under a WS replay redelivering the same id. */
      stepIds?: string[];
      /** stepIds.length, cached alongside it so the one-line card need not measure the array. */
      stepCount?: number;
      /** Plain-text description of the most recent step, for the one-line card. */
      lastStep?: string;
      /** Set by a provider when an on-disk transcript was found for this card — its `children`
       *  are safe to reduce to the slimmed set because a session window can stream the rest
       *  from disk instead. Never set by the live stream itself. */
      transcriptAvailable?: boolean;
      /** Bounded ring buffer (last 200, or ~256KB serialized) of child events slimming would
       *  otherwise drop — the fallback shown in a window when no on-disk transcript exists at
       *  all, merged back with `children` in original arrival order via each entry's
       *  `arrivalSeq`. */
      recentChildren?: ChatEvent[];
      /** Monotonic counter this Agent/Task card's own `applyChildToParent` routing bumps once
       *  per incoming child — the source of `arrivalSeq` stamped onto each routed child. */
      childSeq?: number;
      /** Position among this child's siblings in the order they actually arrived — set when a
       *  child is routed by `applyChildToParent`/`pushRecentChild` with a parent's `childSeq`,
       *  so `children` and `recentChildren` (split apart by kept-vs-ring-buffer routing) can be
       *  merged back into arrival order instead of concatenated. */
      arrivalSeq?: number;
    }
  | {
      type: "tool_result"; output: string; isError?: boolean; exitCode?: number; toolUseId?: string; parentToolUseId?: string; arrivalSeq?: number;
      /** A PPM Assistant command that ran without a card because PPM showed it only reads. */
      autoApproved?: "readonly";
    }
  | { type: "approval_request"; requestId: string; tool: string; input: unknown; questions?: import("../shared/approval-questions").NormalizedQuestion[]; /** Claude tool cards: what "Allow for this chat / project" would allow. */ rule?: { label: string; project: boolean } }
  | { type: "error"; message: string }
  /** Claude's guess at the person's next prompt, after a turn; the composer offers it. */
  | { type: "prompt_suggestion"; suggestion: string }
  | { type: "done"; sessionId: string; resultSubtype?: ResultSubtype; numTurns?: number; contextWindowPct?: number; costUsd?: number; lastMessageUuid?: string; usage?: import("../shared/turn-usage").TurnUsage }
  | { type: "account_info"; accountId: string; accountLabel: string }
  | { type: "account_retry"; reason: string; accountId?: string; accountLabel?: string }
  | { type: "status_update"; phase: "routing" | "refreshing" | "switching" | "retrying"; message: string; accountLabel?: string }
  | { type: "system"; subtype: string }
  /** A provider asks for a turn it starts itself, with this as the user's message (Antigravity, after a background task). */
  | { type: "provider_continue"; content: string }
  /**
   * The provider stopped the running turn at a safe point to put a new permission mode in force
   * (`LiveModeSwitch` `safe_point`); the chat goes on in `mode` with a continue message of its own,
   * unless a message the user queued already does. Sent after the stopped turn's `done`.
   */
  | { type: "mode_continue"; mode: string }
  /**
   * The provider answered one of its own approval requests itself — declined, because the turn was
   * stopped for a new permission mode before the call ran — so the chat takes the card away.
   */
  | { type: "approval_withdrawn"; requestId: string }
  /**
   * A `safe_point` mode is now in force: the turn that kept the old policy is over (stopped for the
   * mode, or ended by itself first). Until this the chat's live mode stays the old one.
   */
  | { type: "mode_applied"; mode: string }
  | { type: "team_detected"; teamName: string }
  | { type: "team_updated"; teamName: string; team: unknown }
  | { type: "team_inbox"; teamName: string; agent: string; messages: unknown[] }
  | { type: "session_migrated"; oldSessionId: string; newSessionId: string }
  /**
   * Claude Code no longer had this conversation, so PPM started a new Claude session under the
   * same id and sent along the history it kept (`resume-handoff.ts`): `turns` earlier turns, each
   * as `entries` shows it behind "What was sent" (oldest first, as clipped in what was sent).
   */
  | { type: "session_recovered"; turns: number; omittedTurns: number; entries: ResumeHandoffEntry[] }
  /** A rule the user made approved a request in place of a card (`remembered-approvals/`). */
  | { type: "auto_approved"; requestId: string; tool: string; ruleId: string; label: string }
  /**
   * A message the browser sent has opened a turn (or, for a steered Codex message, joined the
   * running one). `turnId` is the id the turn index gives that turn; `clientMessageId` is the
   * sender's own id for the message, absent for a turn no browser sent.
   */
  | { type: "turn_started"; turnId: string; clientMessageId?: string };

export type ToolApprovalHandler = (
  tool: string,
  input: unknown,
) => Promise<{ approved: boolean; reason?: string }>;

export interface ChatMessage {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  events?: ChatEvent[];
  timestamp: string;
  /** Account used to generate this assistant message */
  accountId?: string;
  accountLabel?: string;
  /** SDK message UUID — used for fork/rewind (maps to JSONL message IDs) */
  sdkUuid?: string;
  /** Token split for the turn that produced this message; drives the cost warning. */
  usage?: import("../shared/turn-usage").TurnUsage;
  /**
   * Set only on the compact-summary message that opens a post-compaction segment,
   * so the divider above it can say what the compaction cost and saved.
   */
  compaction?: CompactionInfo;
  /**
   * The turn this message belongs to: the id of the prompt that opened it (Claude: that record's
   * `promptId`, or `u:<uuid>` when it has none; Codex: the native `turn_id`). Stamped by the
   * history paths from the session's turn index (`session-turns/`).
   */
  turnId?: string;
  /** That turn's number, counted from the start of the session — compacted segments included. */
  turnN?: number;
  /**
   * Browser only: the id the sending browser gave a live user message (`clientMessageId`), which
   * `turn_started` hands back with the turn it opened. Never in history.
   */
  clientId?: string;
  /**
   * A copy of earlier history a Codex compaction wrote back into the thread, not something
   * anyone said at that point. Never a turn, never numbered.
   */
  synthetic?: boolean;
  /**
   * A user record the CLI wrote rather than the person: a meta record, a compaction summary, a
   * transcript-only copy, a task notification. Read from the record's own flags, which the text
   * alone does not show, so it is never mistaken for a prompt (`shared/user-prompt-kind.ts`).
   */
  notPrompt?: boolean;
}

/**
 * What one compaction did, read back from the `compact_boundary` record Claude Code
 * writes into the transcript.
 *
 * Taken from the file rather than from the live `compact_boundary` event because the
 * figure has to survive a reload: the turn that compacts ends by refetching history,
 * so a notice that existed only in WebSocket state would vanish seconds after it
 * appeared. The event carries the same numbers and is deliberately not plumbed.
 */
export interface CompactionInfo {
  /** `auto` when the context window forced it, `manual` when the user ran /compact. */
  trigger: "manual" | "auto";
  /** Transcript size going in. */
  preTokens: number;
  /** Size of the summary that replaced it. */
  postTokens: number;
  /** `preTokens - postTokens` — this compaction alone, not the session's running total. */
  savedTokens: number;
  /** How long the compaction took, when the record says. */
  durationMs?: number;
}
