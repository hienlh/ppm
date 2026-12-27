import { accountStatusMessage } from "../../shared/account-status-message";
import { useState, useCallback, useRef, useEffect, useMemo, startTransition } from "react";
import { autoListenReady, browserAutoListenDue, noteMessageSent, voiceReplySettingsNow } from "@/lib/voice-reply-client";
import { answerId, playBrowserSpeech, primeVoiceReplyAudio } from "@/lib/voice-reply-store";
import { splitVoiceMessage } from "../../shared/voice-message";
import { voiceReplyKeyForText } from "../../shared/voice-reply-events";
import type { LiveBackgroundTask } from "../../shared/background-tasks";
import { newWorktreeName, type SessionWorktree } from "../../shared/session-worktree";
import { ChatAttemptLifecycle, type ChatAttemptEvent } from "@/lib/chat-attempt-lifecycle";
import { useWebSocket } from "./use-websocket";
import { api, projectUrl } from "@/lib/api-client";
import { flattenWithExpansions, prefixPreCompactIds } from "@/lib/flatten-expansions";
import { useStreamingStore } from "@/stores/streaming-store";
import { usePanelStore } from "@/stores/panel-store";
import { tabSessionId } from "@/lib/tab-session-id";
import { answerTabOpen } from "@/lib/open-ai-tab";
import { answerTabsRequest } from "@/lib/answer-tab-tabs";
import { parseTabsRequest } from "../../shared/tab-tabs-protocol";
import { answerAssistantUi, readUiSummary } from "@/lib/assistant-ui/answer-assistant-ui";
import { playNotificationSound } from "@/lib/notification-sounds";
import { toast } from "sonner";
import type { ChatMessage, ChatEvent } from "../../types/chat";
import type { BackgroundAgentStatus } from "../../shared/background-agent-status";
import type { PromptCacheState } from "../../shared/prompt-cache-idle";
import { isSessionMissingMessage, type TurnStop } from "../../shared/turn-stop";
import { sessionPermissionFromGreeting, type SessionPermissionState } from "@/lib/session-permission";
import { isAssistantProject } from "../../shared/assistant-project";
import { approvalAfterGreeting, approvalDrawsAsCard, approvalFromWire, approvalQuestions, type ApprovalRequest } from "@/lib/approval-request";
import { answersForDisplay, type AnswersById } from "../../shared/approval-questions";
import { ASSISTANT_TAB_TITLE, openAssistant } from "@/components/assistant/open-assistant";
import type { EffortStatus } from "../../shared/effort-status";
import type { ReplyReference } from "../../shared/chat-reply";
import type { TurnReference } from "../../shared/chat-turn-ref";
import { decodeMessageBlocks, encodeMessageBlocks } from "../../shared/chat-message-blocks";
import { bindAll, useTurnBindingStore } from "@/stores/turn-binding-store";
import { randomId } from "@/lib/utils";
import { prefixTokens } from "../../shared/turn-usage";
import { dbExecuteApprovalInput } from "../../shared/db-ai-tools";
import { sessionCollabApprovalInput, type SessionCollabApprovalInput } from "../../shared/session-collab";
import type { ChatWsServerMessage, SessionPhase, BackgroundShell, VersionGroup } from "../../types/api";
import { useBackgroundOutputStore } from "../stores/background-output-store";
import { useSessionListStore } from "@/stores/session-list-store";
import { projectRefForName } from "@/stores/session-list-sync-triggers";
import { useSessionTitleChanges } from "@/lib/session-title-live";
import { applyChildToParent, slimHistoryEvents } from "@/lib/agent-step-summary";
import { getChatClientId } from "@/lib/chat-client-id";
import { CHAT_CLIENT_ID_PARAM } from "../../shared/chat-client-id";
import { commitReplayedTurn, replayReplacedIds, type ReplayedTurn } from "@/lib/replay-active-turn";
import { isStreamingAnswer, STREAMING_ANSWER_PREFIX } from "@/lib/streaming-answer";
import { idleGreetingNeedsHistory } from "@/lib/idle-greeting-refetch";
import { noteScrollJumpEvent } from "@/lib/scroll-jump-log";
import { noteServerTime, serverNowIso } from "@/lib/server-clock";
import { VAULT_CARD_APPROVAL, VAULT_NOTIFICATION_BODY } from "../../shared/vault";
import type { AutoApprovedEvent } from "../../shared/remembered-approvals";
import { marksFromGreeting } from "../components/chat/ai-approved-marks-context";
import { queueEditCancelFrame, queueEditStartFrame, queueTakeBackFrame, type QueuedMessage } from "../../shared/chat-queue";
import { isSuggestionStale, rememberTurnId, suggestionFromWire, type ChatSuggestion } from "@/lib/next-message-suggestion";
import type { SuggestionFeedbackMessage } from "../../shared/next-message-suggestions";
import { nextStepFromEvent, type NextStepBox } from "@/lib/next-step";
import { showsRunLine, type RunOutcome } from "../../shared/run-outcome";

/** The toast a session-collaboration card raises while its chat is not on screen. */
function collabApprovalToast(input: SessionCollabApprovalInput): string {
  if (input.kind === "create" && input.manager) return `Assistant wants to create the manager chat for ${input.projectName ?? "a project"}`;
  if (input.kind === "create") return `AI wants to create "${input.title}"`;
  if (input.kind === "pair_limit") return `Message limit reached with "${input.targetTitle}"`;
  if (input.kind === "message") return `Assistant wants to message "${input.targetTitle}"`;
  if (input.kind === "schedule") return input.action === "create_script" ? "AI proposes a script schedule" : "AI asks to change a schedule";
  if (input.kind === "org") return input.action === "create_agent" ? "AI asks to create an agent" : "AI asks to change an agent";
  if (input.kind === "browser") return "AI wants to use PPM's web browser for this whole chat";
  if (input.kind === "design_share") return `AI wants to share the design ${input.design}`;
  if (input.kind === "tool_action") return input.summary.headline;
  if (input.kind === "spec_manager") return "The manager chat asks to manage specs";
  return `AI wants to message "${input.targetTitle}"`;
}

/** Slim every Agent/Task card a provider stamped `transcriptAvailable` on, walking
 *  in from the REST history response before it ever reaches React state. */
function slimHistoryMessages(messages: ChatMessage[]): ChatMessage[] {
  return messages.map((m) => (m.events ? { ...m, events: slimHistoryEvents(m.events) } : m));
}

export interface TeamMessageItem {
  from: string;
  to: string;
  text: string;
  timestamp: string;
  summary?: string;
  parsedType?: string;
  color?: string;
}

interface TeamActivityState {
  hasTeams: boolean;
  teamNames: string[];
  messageCount: number;
  unreadCount: number;
}

const EMPTY_TEAM_ACTIVITY: TeamActivityState = { hasTeams: false, teamNames: [], messageCount: 0, unreadCount: 0 };

export interface BashPartialEntry {
  content: string;
  lineCount: number;
}

/** Messages per history page: what a tab loads on open, and per scroll-up fetch. */
const HISTORY_PAGE_SIZE = 50;

/** The per-session picks a message carries; a pick the user never made is left out. */
export interface TurnSettings {
  model?: string;
  effort?: string;
  thinking?: boolean;
}

export interface UseChatOptions {
  onMessageRejected?: (rejected: { content: string; replyTo: ReplyReference | null; turnRefs: TurnReference[] | null; message: string }) => void;
}

/** What `sendMessage` takes besides the text. */
export interface SendMessageOptions {
  permissionMode?: string;
  images?: Array<{ data: string; mediaType: string }>;
  imagePaths?: string[];
  mediaPaths?: string[];
  replyTo?: ReplyReference;
  /** The composer's turn chips; sent as their own field, which the server validates and grants. */
  turnRefs?: TurnReference[];
  /** Ids of the tasks the message is about; the server reads them and writes their block. */
  taskRefs?: string[];
  /** Sent mid-turn: have the AI read the queue at once (Ctrl+Enter, Claude Code's Send now). */
  sendNow?: boolean;
  /**
   * The id of the person's queued message this text is an edit of: the server puts it in that message's place, so the
   * chat never reads both. It goes through the queue even when the chat is idle.
   */
  replacesQueued?: string;
}

interface UseChatReturn {
  messages: ChatMessage[];
  /** Messages flattened with pre-compact expansions prepended before their compact cards. */
  renderedMessages: ChatMessage[];
  /** Fetch pre-compact transcript and store expansion. Returns loaded message count. */
  expandCompact: (compactMessageId: string, jsonlPath: string) => Promise<number>;
  /** Whether a given compactMessageId has been expanded. */
  isCompactExpanded: (compactMessageId: string) => boolean;
  /** Remove a single message from the local view (not persisted history). */
  dismissMessage: (id: string) => void;
  /** Remove all system/error bubbles from the local view. */
  clearErrors: () => void;
  messagesLoading: boolean;
  /** Edited-version groups keyed by user-message ordinal. A missing ordinal means
   *  the message has no alternate versions, so the switcher stays hidden. */
  versionMap: Record<number, VersionGroup>;
  /** Older messages exist on the server that this tab has not loaded yet. */
  hasOlderHistory: boolean;
  loadingOlderHistory: boolean;
  /** Prepend the next page of older history. Rejects if the request fails. */
  loadOlderHistory: () => Promise<void>;
  /** Visible user messages before the loaded window — add to a local ordinal. */
  userOrdinalOffset: number;
  /** Fork/edit anchor for the first loaded message (the unloaded one before it); null
   *  when everything is loaded or nothing precedes it. */
  historyPredecessorId: string | null;
  isStreaming: boolean;
  /** The permission mode the server holds for this chat (and the provider default when none
   *  is stored), from the last connect greeting that carried it; null until one has. */
  sessionPermission: SessionPermissionState | null;
  phase: SessionPhase;
  isReconnecting: boolean;
  connectingElapsed: number;
  pendingApproval: ApprovalRequest | null;
  contextWindowPct: number | null;
  compactStatus: "compacting" | null;
  /** Prompt-cache clock for this session; drives the idle re-cache notice. */
  promptCache: PromptCacheState | null;
  /** MCP servers this session's subprocess reported as needing a sign-in. */
  mcpNeedsAuth: string[];
  /**
   * The error that ended the last turn, if one did. Kept apart from `messages`: it is not in
   * the transcript, so every history reload would otherwise wipe it.
   */
  turnStop: TurnStop | null;
  /**
   * How the last turn went when it was rough or failed (ppm/154's scorecard); null otherwise and
   * while a turn runs. Kept apart from `messages`, like `turnStop`.
   */
  runOutcome: RunOutcome | null;
  /** The calls Smart's judge let run, by tool call id: the "AI-approved" marks, kept across reloads. */
  aiApprovedMarks: ReadonlyMap<string, AutoApprovedEvent>;
  /** Claude's guess at the next prompt, until a turn starts or a message is sent. */
  promptSuggestion: string | null;
  /** The next-step box under the last answer (ppm/155), cleared like the suggestion. */
  nextStep: NextStepBox | null;
  /** The git worktree this chat runs in, once its CLI reported one. */
  worktree: SessionWorktree | null;
  /** A new Claude chat's choice to run in a worktree of its own, sent with its first message. */
  worktreeWanted: boolean;
  setWorktreeWanted: (wanted: boolean) => void;
  /**
   * The mode an extension-bound chat really runs in ("default" or "acceptEdits" — the server
   * clamps out bypass and plan), from the server's own `session_state`. Null for every other
   * chat. The composer must show this instead of whatever permission mode is locally selected,
   * and must not offer bypass when it is set.
   */
  boundPermissionMode: string | null;
  statusMessage: string | null;
  sessionTitle: string | null;
  /**
   * Account the server last reported as serving this session, from the stream rather than
   * the polled usage endpoint — so a forced account switch shows up immediately instead of
   * up to two minutes later. Carries the id as well as the label because the panel marks the
   * serving card by id.
   */
  liveAccount: { id: string; label: string | null } | null;
  /** Per-session model override (null = provider default) */
  model: string | null;
  /** Switch the per-session model (persists + recreates query on next message) */
  setModel: (model: string) => void;
  /** Per-session effort override (null = provider default) */
  effort: string | null;
  /** Switch the per-session effort (low|medium|high|xhigh|max) */
  setEffort: (effort: string) => void;
  /**
   * What overrides the effort pick outside PPM, as the server last said: undefined until it
   * has, null when nothing can for this session's provider.
   */
  effortStatus: EffortStatus | null | undefined;
  /** Whether per-session thinking is on */
  thinking: boolean;
  /** Toggle per-session thinking on/off */
  setThinking: (enabled: boolean) => void;
  /** The picks the next message carries, exactly as `sendMessage` attaches them. */
  turnSettings: () => TurnSettings;
  /** Team activity state from WS events */
  teamActivity: TeamActivityState;
  /** All team messages (ref-backed, updated live) */
  teamMessages: TeamMessageItem[];
  /** Mark team messages as read (reset unread counter) */
  markTeamRead: () => void;
  /** Partial bash output keyed by toolUseId (ref-backed for perf) */
  bashPartialOutput: React.RefObject<Map<string, BashPartialEntry>>;
  /** Background commands (Bash run_in_background) tracked for this session */
  backgroundShells: BackgroundShell[];
  killBackgroundShell: (shellId: string) => void;
  /** The CLI's background tasks right now (shells, agents, monitors, workflows), each stoppable. */
  liveTasks: LiveBackgroundTask[];
  stopBackgroundTask: (taskId: string) => void;
  /** "Run in background" on a running Bash call (Claude): the live CLI moves it; a refusal shows a toast. */
  backgroundTool: (toolUseId: string) => void;
  findBackgroundShellByOutput: (name: string) => BackgroundShell | undefined;
  sendMessage: (content: string, opts?: SendMessageOptions) => void;
  /** Messages sent while the AI worked, not yet read by it, in the order it will read them. */
  queuedMessages: QueuedMessage[];
  takeBackQueued: (id: string, discard?: boolean) => void;
  /**
   * Edit the person's own queued message in place: it stays queued, held for the edit. The caller puts its text in the
   * composer. `reclaim`: take back an edit this composer already holds (after a reload or reconnect): a refusal is quiet.
   */
  startQueuedEdit: (id: string, reclaim?: boolean) => void;
  /** Give the edit up: the message goes back to waiting as it was. */
  cancelQueuedEdit: (id: string) => void;
  /** The last edit the server refused (its message is not the person's, or the AI is reading it); a new object each time. */
  queuedEditRefused: { id: string } | null;
  sendQueuedNow: () => void;
  /** A queued message this device took back, for the composer; cleared with `clearTakenBack`. */
  takenBack: { id: string; content: string } | null;
  clearTakenBack: () => void;
  /**
   * The id of the turn the server last said started on this socket (`turn_started`). Read it
   * when needed; it changes without a re-render.
   */
  currentTurnIdRef: { readonly current: string | null };
  /**
   * The message PPM expects the person to send next, while the chat is idle; null otherwise.
   * Cleared when a message is sent, when a turn starts, and when the server withdraws it.
   */
  suggestion: ChatSuggestion | null;
  /** Tell the server what became of a suggestion (it backs off after repeated dismissals). */
  sendSuggestionFeedback: (id: string, action: SuggestionFeedbackMessage["action"]) => void;
  /** `answersById` answers a question card by question id; the server converts it for the provider. */
  respondToApproval: (requestId: string, approved: boolean, answersById?: AnswersById, choice?: { scope?: "chat" | "project"; message?: string }, remember?: boolean) => void;
  /** Sends the mode picker's choice at once (`set_permission_mode`): the chat takes it now, a running turn included. */
  sendPermissionMode: (mode: string) => void;
  cancelStreaming: () => void;
  reconnect: () => void;
  refetchMessages: () => void;
  isConnected: boolean;
}

/** Check if the chat tab for this session is the active foreground tab (any panel) */
function isSessionTabActive(sid: string): boolean {
  if (document.hidden) return false;
  const { panels } = usePanelStore.getState();
  for (const panel of Object.values(panels)) {
    const activeTab = panel.tabs.find((t) => t.id === panel.activeTabId);
    if (tabSessionId(activeTab) === sid) return true;
  }
  return false;
}

/**
 * The text of the turn that just ended, as the chat's Listen and Copy take it: the visible text of
 * every assistant message since the last user message, the one still streaming taken from what
 * the stream collected.
 */
function turnAnswerText(messages: readonly ChatMessage[], finalContent: string, finalEvents: readonly ChatEvent[]): string {
  const textOf = (m: ChatMessage) => (m.events?.length ? m.events.filter((e) => e.type === "text").map((e) => (e as { content: string }).content).join("") : m.content);
  const parts: string[] = [];
  let i = messages.length - 1;
  const streamed = finalEvents.filter((e) => e.type === "text").map((e) => (e as { content: string }).content).join("") || finalContent;
  if (i >= 0 && messages[i]!.role === "assistant") { parts.unshift(streamed || textOf(messages[i]!)); i--; }
  else if (streamed) parts.unshift(streamed);
  for (; i >= 0 && messages[i]!.role === "assistant"; i--) {
    const t = textOf(messages[i]!);
    if (t) parts.unshift(t);
  }
  return parts.filter(Boolean).join("\n\n");
}

export function useChat(
  sessionId: string | null,
  providerId = "claude",
  projectName = "",
  /**
   * Called when the provider replaces the session id mid-turn.
   *
   * Codex and the Claude SDK both mint their own id and adopt it: PPM creates
   * the session under a uuid of its own, then the provider reports the real one.
   * The server re-keys itself, but the tab keeps whatever id it created with
   * unless it is told — and that stale id owns no transcript, so the tab reloads
   * empty even though the conversation is on disk under the new id.
   */
  onSessionMigrated?: (newSessionId: string) => void,
  onAttempt?: (event: ChatAttemptEvent) => void,
  options?: UseChatOptions,
): UseChatReturn {
  const rejectionObserverRef = useRef(options?.onMessageRejected);
  rejectionObserverRef.current = options?.onMessageRejected;
  const pendingSendsRef = useRef<Array<{ id: string; content: string; encoded: string; replyTo?: ReplyReference; turnRefs?: TurnReference[]; wasIdle: boolean; sentAt: number }>>([]);
  const sendOrdinalRef = useRef(0);
  const attemptObserverRef = useRef(onAttempt);
  attemptObserverRef.current = onAttempt;
  const attemptRef = useRef<ChatAttemptLifecycle | null>(null);
  if (!attemptRef.current) attemptRef.current = new ChatAttemptLifecycle((event) => attemptObserverRef.current?.(event));
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  /** Map of compactMessageId → pre-compact messages (already ID-prefixed). Ephemeral. */
  const [expansions, setExpansions] = useState<Map<string, ChatMessage[]>>(new Map());
  const [messagesLoading, setMessagesLoading] = useState(false);
  // Edited-version groups for this session, keyed by user-message ordinal.
  // Ships with /messages so the switcher needs no per-message request.
  const [versionMap, setVersionMap] = useState<Record<number, VersionGroup>>({});
  // History arrives a page at a time (newest first). `historyStart` is the server-side
  // index of the oldest loaded message — 0 once everything is in — and the ordinal offset
  // keeps the edit-version numbering of a partial window equal to the full list's.
  const [historyStart, setHistoryStart] = useState(0);
  const historyStartRef = useRef(0);
  const [userOrdinalOffset, setUserOrdinalOffset] = useState(0);
  // The fork/edit anchor of the first loaded message, which is itself not loaded.
  const [historyPredecessorId, setHistoryPredecessorId] = useState<string | null>(null);
  const [loadingOlderHistory, setLoadingOlderHistory] = useState(false);
  const loadingOlderRef = useRef(false);
  /** A refetch that answered while an older page was loading, to be re-run after it. */
  const refetchAfterOlderRef = useRef(false);
  /** The refetch currently on its way, and whether another was asked for meanwhile. */
  const refetchInFlightRef = useRef<AbortController | null>(null);
  const refetchAgainRef = useRef(false);
  const applyHistoryWindow = useCallback((page?: { start?: number; userOrdinalOffset?: number; predecessorId?: string | null }) => {
    const start = page?.start ?? 0;
    historyStartRef.current = start;
    setHistoryStart(start);
    setUserOrdinalOffset(page?.userOrdinalOffset ?? 0);
    setHistoryPredecessorId(start > 0 ? page?.predecessorId ?? null : null);
  }, []);
  const [phase, setPhase] = useState<SessionPhase>("idle");
  const [isReconnecting, setIsReconnecting] = useState(false);
  const [connectingElapsed, setConnectingElapsed] = useState(0);
  const [pendingApproval, setPendingApproval] = useState<ApprovalRequest | null>(null);
  const [contextWindowPct, setContextWindowPct] = useState<number | null>(null);
  const [compactStatus, setCompactStatus] = useState<"compacting" | null>(null);
  const [promptCache, setPromptCache] = useState<PromptCacheState | null>(null);
  /** MCP servers this session's subprocess reported as needing a sign-in. */
  const [mcpNeedsAuth, setMcpNeedsAuth] = useState<string[]>([]);
  const [turnStop, setTurnStop] = useState<TurnStop | null>(null);
  const [runOutcome, setRunOutcome] = useState<RunOutcome | null>(null);
  const [aiApprovedMarks, setAiApprovedMarks] = useState<ReadonlyMap<string, AutoApprovedEvent>>(() => new Map());
  /** Claude's guess at the next prompt, offered by the composer until a turn starts. */
  const [promptSuggestion, setPromptSuggestion] = useState<string | null>(null);
  const [nextStep, setNextStep] = useState<NextStepBox | null>(null);
  const [worktree, setWorktree] = useState<SessionWorktree | null>(null);
  const [worktreeWanted, setWorktreeWantedState] = useState(false);
  const worktreeWantedRef = useRef(false);
  const setWorktreeWanted = useCallback((wanted: boolean) => {
    worktreeWantedRef.current = wanted;
    setWorktreeWantedState(wanted);
  }, []);
  /** The permission mode the server holds for the chat, from its connect greeting. */
  const [sessionPermission, setSessionPermission] = useState<SessionPermissionState | null>(null);
  /** Messages sent while a turn ran, not yet read by the AI: the server's list (`queue_state`). */
  const [queuedMessages, setQueuedMessages] = useState<QueuedMessage[]>([]);
  /** The text of a queued message this device took back, for the composer to pick up. */
  const [takenBack, setTakenBack] = useState<{ id: string; content: string } | null>(null);
  const discardIdsRef = useRef(new Set<string>());
  /** Edits taken back after a reload or reconnect: the composer has their text already. */
  const reclaimIdsRef = useRef(new Set<string>());
  const [queuedEditRefused, setQueuedEditRefused] = useState<{ id: string } | null>(null);
  // A ref, not state: nothing draws it, and every `turn_started` would redraw the whole chat tab.
  const currentTurnIdRef = useRef<string | null>(null);
  const [suggestion, setSuggestion] = useState<ChatSuggestion | null>(null);
  /** Turn ids this socket saw start, newest last: a suggestion for an older one is out of date. */
  const seenTurnIdsRef = useRef<string[]>([]);
  const [boundPermissionMode, setBoundPermissionMode] = useState<string | null>(null);
  const [backgroundShells, setBackgroundShells] = useState<BackgroundShell[]>([]);
  const backgroundShellsRef = useRef<BackgroundShell[]>([]);
  const [liveTasks, setLiveTasks] = useState<LiveBackgroundTask[]>([]);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [sessionTitle, setSessionTitle] = useState<string | null>(null);
  const [isConnected, setIsConnected] = useState(false);
  // Which session the live `session_state` greeting came from. The exposed
  // isConnected is scoped to the CURRENT session: after a same-tab session swap
  // (edit→fork / version switch) the stale `true` from the previous session
  // must not leak into the same render commit — chat-tab's queued-send flush
  // would fire into a still-CONNECTING socket and silently lose the message.
  const [connectedSessionId, setConnectedSessionId] = useState<string | null>(null);
  const [model, setModelState] = useState<string | null>(null);
  const modelRef = useRef<string | null>(null);
  // Model the user explicitly picked but the server hasn't confirmed yet.
  // On a draft chat the WS doesn't exist, so set_model is lost — without this
  // guard the initial session_state (provider default) clobbers the selection.
  const pendingModelRef = useRef<string | null>(null);
  const [effort, setEffortState] = useState<string | null>(null);
  const effortRef = useRef<string | null>(null);
  const [effortStatus, setEffortStatus] = useState<EffortStatus | null | undefined>(undefined);
  // Optimistic until session_state lands; the SDK default is adaptive thinking, so ON
  // is the honest starting guess.
  const [thinking, setThinkingState] = useState<boolean>(true);
  // null = user hasn't chosen; don't send a value that would override provider config.
  const thinkingRef = useRef<boolean | null>(null);
  const prevSessionIdRef = useRef<string | null>(null);
  const streamingContentRef = useRef("");
  const streamingEventsRef = useRef<ChatEvent[]>([]);
  const bashOutputRef = useRef<Map<string, BashPartialEntry>>(new Map());
  const streamingAccountRef = useRef<{ accountId: string; accountLabel: string } | null>(null);
  /**
   * Which account last reported serving this session, as state rather than a ref so the
   * toolbar re-renders on it.
   *
   * Deliberately sticky across turns: it is cleared when the session changes, not when a
   * turn ends. The account that just served is still the account bound to the session, and
   * the only other source for that label is the usage endpoint on a two-minute poll — so
   * dropping it at turn end would leave the chip showing a stale name for minutes after the
   * server was forced onto a different account.
   */
  const [liveAccount, setLiveAccount] = useState<{ id: string; label: string | null } | null>(null);
  const phaseRef = useRef<SessionPhase>("idle");
  const pendingMessageRef = useRef<string | null>(null);
  const sendRef = useRef<(data: string) => void>(() => {});
  const refetchRef = useRef<(() => void) | null>(null);
  const historyActivityRef = useRef(0);
  const historyReconciledRef = useRef(0);
  const turnFinalizedRef = useRef(false);
  const historyRequestRef = useRef<AbortController | null>(null);
  const queuedReplayMessagesRef = useRef<MessageEvent[]>([]);
  /** Highest streamed event sequence received from the server for this session. */
  const streamSeqRef = useRef(0);
  /** A full replay is already on its way; do not flood snapshots for one gap. */
  const resyncInFlightRef = useRef(false);
  /** The bounded server replay omitted an old prefix; idle history reload repairs it. */
  const replayTruncatedRef = useRef(false);
  const handleMessageRef = useRef<((event: MessageEvent) => void) | null>(null);
  /** True while replaying turn_events — suppresses setPendingApproval, and keeps the answer being
   *  rebuilt off screen until the replay is done (see the `turn_events` case). */
  const isReplayingRef = useRef(false);
  /** The running answer as the list showed it when the replay began: kept when a truncated
   *  replay rebuilds less of the turn than it already has. */
  const replayShownRef = useRef<Omit<ReplayedTurn, "standaloneErrors"> | null>(null);
  /** Messages the replay will swap out; nothing streamed meanwhile may land in them. */
  const replayReplacedIdsRef = useRef<Set<string>>(new Set());
  /** Errors the replay raised before its answer had anything in it. */
  const replayErrorsRef = useRef<ChatMessage[]>([]);
  /** toolUseIds of AskUserQuestion tool_use events. The approval_request event
   *  already renders the question card, so the SDK's real tool_use/tool_result
   *  for AskUserQuestion are suppressed to avoid a duplicate card. */
  const askQuestionToolUseIdsRef = useRef<Set<string>>(new Set());
  /** rAF handle for the in-flight turn_events replay — cancelled if a new replay
   *  starts, so two reconnects can't run overlapping replays that double events. */
  const replayRafRef = useRef(0);
  /** userMessage of the active turn currently owned by turn_events replay. Set on
   *  replay, cleared on turn done. On reload of an unfinished turn the REST history
   *  ALSO contains this turn, so the REST merge trims it to avoid a double render. */
  const replayTurnUserMsgRef = useRef<string | null>(null);
  /** When the last full-transcript fetch completed — guards redundant idle refetches */
  const historyLoadedAtRef = useRef(0);
  const initialHistoryPendingRef = useRef(false);
  const sessionIdRef = useRef(sessionId);
  sessionIdRef.current = sessionId;
  // A rename announced app-wide (another device, the Assistant, the CLI) never reaches this
  // chat's socket, so the title it shows would stay old until the next connect.
  useSessionTitleChanges((change) => {
    if (change.sessionId === sessionIdRef.current) setSessionTitle(change.title);
  });
  // Held in a ref so the socket handler always calls the latest callback without
  // the socket effect having to re-run (and reconnect) when it changes identity.
  const onSessionMigratedRef = useRef(onSessionMigrated);
  onSessionMigratedRef.current = onSessionMigrated;
  // Mirror of `messages` for synchronous reads (e.g. snapshotting the previous
  // session's messages when sessionId changes, without adding `messages` to
  // effect deps).
  const messagesRef = useRef<ChatMessage[]>([]);
  /** Stop was pressed in this tab during the turn: Auto-listen does not read a stopped answer. */
  const userStoppedRef = useRef(false);
  messagesRef.current = messages;
  const projectNameRef = useRef(projectName);
  projectNameRef.current = projectName;
  /** Toast ID for the current pending approval notification */
  const approvalToastRef = useRef<string | number | null>(null);
  /**
   * Cards this device marked answered before the server confirmed it: the answer is drawn at
   * once, and taken back if the server says the request was no longer waiting (`approval_stale`).
   * The server's own `approval_resolved` confirms a mark, whichever device's answer it carries.
   */
  const unconfirmedAnswersRef = useRef<Set<string>>(new Set());
  /** RAF handle for throttled syncMessages */
  const syncRafRef = useRef<number>(0);

  // Team activity tracking
  const teamActivityRef = useRef<{
    teamNames: Set<string>;
    messages: TeamMessageItem[];
  }>({ teamNames: new Set(), messages: [] });
  const teamUnreadRef = useRef(0);
  const [teamActivity, setTeamActivity] = useState<TeamActivityState>(EMPTY_TEAM_ACTIVITY);
  const [teamMessages, setTeamMessages] = useState<TeamMessageItem[]>([]);

  const updateTeamActivity = useCallback(() => {
    const ref = teamActivityRef.current;
    setTeamActivity({
      hasTeams: ref.teamNames.size > 0,
      teamNames: Array.from(ref.teamNames),
      messageCount: ref.messages.length,
      unreadCount: teamUnreadRef.current,
    });
    // Snapshot messages array so React detects changes
    setTeamMessages([...ref.messages]);
  }, []);

  const markTeamRead = useCallback(() => {
    teamUnreadRef.current = 0;
    updateTeamActivity();
  }, [updateTeamActivity]);

  /** Merge a team's on-disk message history into the activity buffer. */
  const loadTeamDetail = useCallback(async (teamName: string) => {
    try {
      const res = await api.get<any>(`/api/teams/${encodeURIComponent(teamName)}`);
      if (!res?.messages) return;
      const existing = teamActivityRef.current.messages;
      const newMsgs = (res.messages as any[]).filter(
        (m: any) => !existing.some((e) => e.timestamp === m.timestamp && e.from === m.from)
      );
      existing.push(...newMsgs);
      existing.sort((a, b) => new Date(a.timestamp).getTime() - new Date(b.timestamp).getTime());
      if (existing.length > 500) existing.splice(0, existing.length - 500);
      updateTeamActivity();
    } catch { /* team deleted or unreadable */ }
  }, [updateTeamActivity]);

  // Derived state
  const isStreaming = phase !== "idle";

  // Sync streaming state to global store (for favicon + tab icon indicators)
  useEffect(() => {
    if (!sessionId) return;
    // projectName tags the entry so a project-scoped sync can reconcile it.
    useStreamingStore.getState().setStreaming(sessionId, phase !== "idle", projectName);
    return () => { useStreamingStore.getState().setStreaming(sessionId, false); };
  }, [sessionId, phase, projectName]);

  /**
   * Route a child event to its parent Agent/Task tool_use's children array.
   * Creates a new parent object to ensure React detects the change on re-render.
   * Returns true if routed (caller should skip flat append), false if no parent found.
   */
  const routeToParent = useCallback((childEvent: ChatEvent, parentToolUseId: string): boolean => {
    const append = (events: ChatEvent[]): [ChatEvent[], boolean] => {
      for (let i = 0; i < events.length; i++) {
        const event = events[i]!;
        if (event.type !== "tool_use") continue;
        if ((event.tool === "Agent" || event.tool === "Task") && (event as any).toolUseId === parentToolUseId) {
          const updated = applyChildToParent(event, childEvent);
          return [[...events.slice(0, i), updated, ...events.slice(i + 1)], true];
        }
        if (event.children?.length) {
          const [children, found] = append(event.children);
          if (found) return [[...events.slice(0, i), { ...event, children }, ...events.slice(i + 1)], true];
        }
      }
      return [events, false];
    };
    const [events, found] = append(streamingEventsRef.current);
    if (found) streamingEventsRef.current = events;
    return found;
  }, []);

  /**
   * Fallback for child events arriving after their parent Agent/Task card was
   * finalized: a backgrounded subagent keeps streaming past the turn's `done`
   * (the SDK ends the turn at the boundary while the agent runs on), so the
   * parent tool_use now lives in a finalized message, not the streaming buffer.
   * Nest the child there instead of letting it render flat in the transcript.
   */
  const routeToFinalizedParent = useCallback((childEvent: ChatEvent, parentToolUseId: string): boolean => {
    const isParent = (e: ChatEvent) =>
      e.type === "tool_use" && (e.tool === "Agent" || e.tool === "Task") && (e as any).toolUseId === parentToolUseId;
    // While a replay is rebuilt, the answer it replaces is still on screen; a child nested there
    // would be thrown away at the swap. The rebuilt answer is reached through `routeToParent`.
    const replaced = replayReplacedIdsRef.current;
    const holds = (m: ChatMessage) => !replaced.has(m.id) && !!m.events?.some(isParent);
    const msgs = messagesRef.current;
    let msgIdx = -1;
    for (let i = msgs.length - 1; i >= 0; i--) {
      if (holds(msgs[i]!)) { msgIdx = i; break; }
    }
    if (msgIdx === -1) return false;

    setMessages((prev) => {
      // Re-locate in prev — state may have shifted since the ref snapshot
      let idx = -1;
      for (let i = prev.length - 1; i >= 0; i--) {
        if (holds(prev[i]!)) { idx = i; break; }
      }
      if (idx === -1) return prev;
      const msg = prev[idx]!;
      const events = msg.events!.map((e) => (isParent(e) ? applyChildToParent(e, childEvent) : e));
      return [...prev.slice(0, idx), { ...msg, events }, ...prev.slice(idx + 1)];
    });
    return true;
  }, []);

  /** Flush refs into React state (called from throttled timer or directly) */
  const flushMessages = useCallback(() => {
    syncRafRef.current = 0;
    // A replay being rebuilt is drawn once, whole, when it ends (see the `turn_events` case).
    if (isReplayingRef.current) return;
    const content = streamingContentRef.current;
    const events = [...streamingEventsRef.current];
    const account = streamingAccountRef.current;
    // startTransition marks streaming updates as low-priority so React
    // yields to user interactions (text selection, copy, scroll) first.
    startTransition(() => {
      setMessages((prev) => {
        const last = prev[prev.length - 1];
        // Only the answer this stream is writing takes its text; an earlier turn's answer stays as it is.
        if (last && isStreamingAnswer(last)) {
          return [...prev.slice(0, -1), { ...last, content, events, ...account }];
        }
        // Nothing of this turn to draw yet (a background shell's output only): no empty answer.
        if (!content && events.length === 0) return prev;
        return [...prev, {
          id: `${STREAMING_ANSWER_PREFIX}${Date.now()}`,
          role: "assistant" as const,
          content,
          events,
          timestamp: serverNowIso(),
          ...account,
        }];
      });
    });
  }, []);

  /**
   * Ends the reply streaming now as a message of its own, so what streams next starts a new one:
   * a message joined the turn in the middle.
   */
  const finalizeStreamingAssistant = useCallback(() => {
    if (syncRafRef.current) { clearTimeout(syncRafRef.current); syncRafRef.current = 0; }
    const finalContent = streamingContentRef.current;
    const finalEvents = [...streamingEventsRef.current];
    const account = streamingAccountRef.current;
    const finalizedId = `final-${Date.now()}-${randomId()}`;
    setMessages((prev) => {
      const last = prev[prev.length - 1];
      if (last && isStreamingAnswer(last)) {
        return [...prev.slice(0, -1), { ...last, id: finalizedId, content: finalContent || last.content, events: finalEvents.length > 0 ? finalEvents : last.events, splitMidTurn: true }];
      }
      // What streamed was not drawn yet: an answer of its own, never folded into an earlier turn's.
      if (!finalContent && finalEvents.length === 0) return prev;
      return [...prev, { id: finalizedId, role: "assistant" as const, content: finalContent, events: finalEvents, timestamp: serverNowIso(), ...account, splitMidTurn: true }];
    });
    streamingContentRef.current = "";
    streamingEventsRef.current = [];
  }, []);

  /** Throttled sync — batches rapid WS events into one render per ~100ms.
   *  Previously used rAF (~16ms / 60fps) which blocked the main thread with
   *  frequent ReactMarkdown re-parses, causing lag during text selection/copy.
   *  100ms (10fps) keeps streaming smooth while leaving idle time for interactions. */
  const syncMessages = useCallback(() => {
    if (isReplayingRef.current) return;
    if (!syncRafRef.current) {
      syncRafRef.current = window.setTimeout(flushMessages, 100) as unknown as number;
    }
  }, [flushMessages]);

  /**
   * Stamp a backgrounded Agent/Task card with its terminal state.
   *
   * The card may live in either half of the transcript: the streaming buffer when the agent
   * finishes inside the turn that spawned it, or a finalized message when it outlives that
   * turn — which is the common case, and the one that used to leave a green check on a
   * still-running agent.
   */
  const markSubagentStatus = useCallback((toolUseId: string, status: BackgroundAgentStatus) => {
    const isTarget = (e: ChatEvent) =>
      e.type === "tool_use" && (e.tool === "Agent" || e.tool === "Task") && (e as any).toolUseId === toolUseId;

    const idx = streamingEventsRef.current.findIndex(isTarget);
    if (idx !== -1) {
      streamingEventsRef.current[idx] = { ...streamingEventsRef.current[idx]!, bgStatus: status } as ChatEvent;
      syncMessages();
      return;
    }

    // Not in an answer a replay is about to swap out: the rebuilt one was checked above.
    const replaced = replayReplacedIdsRef.current;
    setMessages((prev) => {
      let mi = -1;
      for (let i = prev.length - 1; i >= 0; i--) {
        if (!replaced.has(prev[i]!.id) && prev[i]!.events?.some(isTarget)) { mi = i; break; }
      }
      if (mi === -1) return prev;
      const msg = prev[mi]!;
      const events = msg.events!.map((e) => (isTarget(e) ? { ...e, bgStatus: status } as ChatEvent : e));
      return [...prev.slice(0, mi), { ...msg, events }, ...prev.slice(mi + 1)];
    });
  }, [syncMessages]);

  /**
   * Record the answer on a question's card (the only approval request kept in the transcript),
   * the way the server records it on the request it buffers for replay — so a declined question
   * reads as declined here, after a reconnect, and in history alike.
   */
  const markApprovalAnswered = useCallback((requestId: string, approved: boolean, answers?: unknown) => {
    const idx = streamingEventsRef.current.findIndex(
      (e) => e.type === "approval_request" && (e as any).requestId === requestId,
    );
    if (idx === -1) return;
    const req = streamingEventsRef.current[idx] as any;
    const input = approved && answers && req.input && typeof req.input === "object"
      ? { ...req.input, answers }
      : req.input;
    streamingEventsRef.current[idx] = { ...req, approved, input } as ChatEvent;
    syncMessages();
  }, [syncMessages]);

  /**
   * Takes back this device's own unconfirmed answer on a card the server says nothing waited on
   * any more. Nothing ran, so the card must not keep reading as allowed or answered: it reads as
   * not done, without the answers that were never delivered.
   */
  const markApprovalStale = useCallback((requestId: string) => {
    if (!unconfirmedAnswersRef.current.delete(requestId)) return;
    const idx = streamingEventsRef.current.findIndex(
      (e) => e.type === "approval_request" && (e as any).requestId === requestId,
    );
    if (idx === -1) return;
    const req = streamingEventsRef.current[idx] as any;
    let input = req.input;
    if (input && typeof input === "object" && "answers" in input) {
      const { answers: _dropped, ...rest } = input as Record<string, unknown>;
      input = rest;
    }
    streamingEventsRef.current[idx] = { ...req, approved: false, input } as ChatEvent;
    syncMessages();
  }, [syncMessages]);

  /** Process a single stream event — reused by live events and turn_events replay */
  const processStreamEvent = useCallback((data: unknown) => {
    const ev = data as any;
    const evType = ev?.type;
    if (!evType) return;
    const accountMessage = accountStatusMessage(ev);
    if (accountMessage !== undefined) setStatusMessage(accountMessage);

    // Idempotent upsert for id-bearing events. When the same session is open in
    // two tabs, a reconnecting/second tab receives a turn_events replay whose
    // buffered events overlap the live-streamed ones — without this an event
    // (e.g. an AskUserQuestion approval_request) renders twice in one turn.
    const upsertStreamingEvent = (matches: (e: ChatEvent) => boolean): void => {
      const arr = streamingEventsRef.current;
      const idx = arr.findIndex(matches);
      if (idx !== -1) arr[idx] = ev as ChatEvent;
      else arr.push(ev as ChatEvent);
    };

    switch (evType) {
      case "account_info": {
        streamingAccountRef.current = { accountId: ev.accountId, accountLabel: ev.accountLabel };
        setLiveAccount({ id: ev.accountId, label: ev.accountLabel ?? null });
        setStatusMessage(null);
        break;
      }

      case "account_retry": {
        // Update streaming account to the new one being tried
        if (ev.accountId && ev.accountLabel) {
          streamingAccountRef.current = { accountId: ev.accountId, accountLabel: ev.accountLabel };
          // A retry means the server was forced off the account the toolbar is naming —
          // rate limit, usage cap or auth. Say so now rather than at the next usage poll.
          setLiveAccount({ id: ev.accountId, label: ev.accountLabel });
        }
        // Append, never reset. A retry can land mid-turn — after tool calls and text that
        // are already in the transcript — and the provider resumes that same turn, so
        // clearing here hid everything before the retry until `done` reloaded history.
        // The failed attempt itself adds nothing to clear: the provider swallows the
        // error message instead of streaming it as text.
        streamingEventsRef.current.push(ev as ChatEvent);
        syncMessages();
        break;
      }

      case "auto_approved":
      case "session_recovered": {
        const approved = ev as AutoApprovedEvent;
        if (ev.type === "auto_approved" && approved.source === "judge" && approved.toolUseId) {
          setAiApprovedMarks((prev) => new Map(prev).set(approved.toolUseId!, approved));
        }
        // One line at the head of the answer: the turn goes on in a new Claude session.
        streamingEventsRef.current.push(ev as ChatEvent);
        syncMessages();
        break;
      }

      case "status_update": {
        // Handled above together with CLI progress and explicit completion.
        break;
      }

      case "text": {
        const pid = ev.parentToolUseId as string | undefined;
        if (pid && routeToParent(ev as ChatEvent, pid)) {
          syncMessages();
          break;
        }
        if (pid) {
          // Parent card not found (e.g. replay raced the history fetch) — drop
          // rather than rendering subagent output flat in the main transcript;
          // the history merge restores it from the agent's disk transcript.
          if (routeToFinalizedParent(ev as ChatEvent, pid)) { /* nested */ }
          break;
        }
        streamingContentRef.current += ev.content;
        streamingEventsRef.current.push(ev as ChatEvent);
        syncMessages();
        break;
      }

      case "thinking": {
        const pid = ev.parentToolUseId as string | undefined;
        if (pid && routeToParent(ev as ChatEvent, pid)) {
          syncMessages();
          break;
        }
        if (pid) {
          // No parent found → drop (see text case) instead of flat-rendering.
          if (routeToFinalizedParent(ev as ChatEvent, pid)) { /* nested */ }
          break;
        }
        streamingEventsRef.current.push(ev as ChatEvent);
        syncMessages();
        break;
      }

      case "tool_use": {
        // AskUserQuestion is already represented by its approval_request card.
        // Track its toolUseId and drop this (and its tool_result) to avoid a duplicate.
        if (ev.tool === "AskUserQuestion") {
          if (ev.toolUseId) askQuestionToolUseIdsRef.current.add(ev.toolUseId as string);
          break;
        }
        const pid = ev.parentToolUseId as string | undefined;
        if (pid && routeToParent(ev as ChatEvent, pid)) {
          syncMessages();
          break;
        }
        if (pid) {
          // No parent found → drop (see text case) instead of flat-rendering.
          if (routeToFinalizedParent(ev as ChatEvent, pid)) { /* nested */ }
          break;
        }
        const tuId = ev.toolUseId as string | undefined;
        upsertStreamingEvent((e) => !!tuId && e.type === "tool_use" && (e as any).toolUseId === tuId);
        syncMessages();
        break;
      }

      case "tool_result": {
        // Clear bash partial output for this tool
        const trId = ev.toolUseId as string;
        if (trId) bashOutputRef.current.delete(trId);

        // Drop the tool_result for a suppressed AskUserQuestion tool_use, else the
        // unmatched-result fallback would attach it to an unrelated tool card.
        if (trId && askQuestionToolUseIdsRef.current.has(trId)) break;

        const pid = ev.parentToolUseId as string | undefined;
        if (pid && routeToParent(ev as ChatEvent, pid)) {
          syncMessages();
          break;
        }
        if (pid) {
          // No parent found → drop (see text case) instead of flat-rendering.
          if (routeToFinalizedParent(ev as ChatEvent, pid)) { /* nested */ }
          break;
        }
        // Background Codex agents can finish after the root answer. Update the
        // finalized card without flushing empty streaming refs over history.
        if (phaseRef.current === "idle" && trId?.startsWith("subagent-")) {
          setMessages(prev => prev.map(message => {
            if (!message.events?.some(e => e.type === "tool_use" && e.toolUseId === trId)) return message;
            return { ...message, events: message.events.map(e =>
              e.type === "tool_use" && e.toolUseId === trId
                ? { ...e, result: { output: ev.output, isError: ev.isError, exitCode: ev.exitCode } }
                : e) };
          }));
          break;
        }
        upsertStreamingEvent((e) => !!trId && e.type === "tool_result" && (e as any).toolUseId === trId);
        syncMessages();
        break;
      }

      case "approval_resolved": {
        // Another device (or this one) answered — converge every client:
        // clear the live prompt for this requestId and merge answers into the card.
        const reqId = ev.requestId as string;
        unconfirmedAnswersRef.current.delete(reqId);
        markApprovalAnswered(reqId, ev.approved === true, ev.answers);
        setPendingApproval((cur) => (cur && cur.requestId === reqId ? null : cur));
        if (approvalToastRef.current != null) { toast.dismiss(approvalToastRef.current); approvalToastRef.current = null; }
        break;
      }

      case "approval_request": {
        const dbApproval = dbExecuteApprovalInput(ev.tool, ev.input);
        const collabApproval = sessionCollabApprovalInput(ev.tool, ev.input);
        // Only a question is kept in the transcript: every other request belongs to a tool call
        // whose own card is already there (a database change its db_execute card, a session-tool
        // card its own), and history never holds the request — keeping it drew the same call
        // twice, the second card green even after a denial.
        if (approvalDrawsAsCard(ev)) {
          upsertStreamingEvent((e) => e.type === "approval_request" && (e as any).requestId === ev.requestId);
        }
        // During turn_events replay, session_state already set the correct
        // pendingApproval — skip re-setting it for historical (already-answered) events
        if (isReplayingRef.current) break;
        setPendingApproval(approvalFromWire(ev));
        if (sessionIdRef.current && !isSessionTabActive(sessionIdRef.current)) {
          const nType = ev.tool === "AskUserQuestion" ? "question" : "approval_request";
          // Unread state added via server-side session:unread_changed broadcast — only play sound + toast here
          playNotificationSound(nType);
          // Persistent toast with action to navigate to the waiting session
          const sid = sessionIdRef.current;
          const isQuestion = ev.tool === "AskUserQuestion";
          const assistant = isAssistantProject(projectNameRef.current);
          approvalToastRef.current = toast[isQuestion ? "info" : "warning"](
            isQuestion ? "AI has a question"
              : dbApproval ? `AI wants to change ${dbApproval.connectionName}`
              : collabApproval ? collabApprovalToast(collabApproval)
              : ev.tool === VAULT_CARD_APPROVAL ? VAULT_NOTIFICATION_BODY
              : `${ev.tool} needs permission`,
            {
              description: assistant ? ASSISTANT_TAB_TITLE : projectNameRef.current || `Session ${sid.slice(0, 8)}`,
              duration: Infinity,
              action: {
                label: "Go to session",
                onClick: () => {
                  // The Assistant may sit in a window or in a grid that is not on screen;
                  // opening it brings it forward wherever it is.
                  if (assistant) { openAssistant({ sessionId: sid }); return; }
                  const { panels } = usePanelStore.getState();
                  for (const [panelId, panel] of Object.entries(panels)) {
                    const tab = panel.tabs.find((t) => t.metadata?.sessionId === sid);
                    if (tab) {
                      usePanelStore.getState().setActiveTab(tab.id, panelId);
                      break;
                    }
                  }
                },
              },
            },
          );
        }
        break;
      }

      case "error": {
        if (ev.parentToolUseId) {
          if (routeToParent(ev as ChatEvent, ev.parentToolUseId)) syncMessages();
          else routeToFinalizedParent(ev as ChatEvent, ev.parentToolUseId);
          break;
        }
        if (!isReplayingRef.current) attemptRef.current?.fail();
        // Claude Code lost this chat: the turn-stop note at the end of the conversation says so
        // and offers the way out, so no error line repeats it (designs/resume-recovery-notices).
        if (isSessionMissingMessage(ev.message)) break;
        if (isReplayingRef.current) {
          // The answer on screen is about to be swapped out: the error goes into the one being
          // rebuilt, or — when that has nothing yet — is drawn on its own at the swap, as live.
          const evs = streamingEventsRef.current;
          const lastErr = evs[evs.length - 1];
          if (lastErr?.type === "error" && (lastErr as { message?: string }).message === ev.message) break;
          if (streamingContentRef.current || evs.length > 0) { streamingEventsRef.current = [...evs, ev as ChatEvent]; break; }
          const errors = replayErrorsRef.current;
          if (errors[errors.length - 1]?.content !== ev.message) {
            errors.push({ id: `error-${Date.now()}-${errors.length}`, role: "system", content: ev.message, events: [ev as ChatEvent], timestamp: serverNowIso() });
          }
          break;
        }
        {
          // The running turn has an answer (drawn or still to be drawn): the error joins it. Dedupe identical
          // consecutive errors (e.g. repeated 5xx) so a turn never accumulates duplicate blocks. An earlier turn's
          // answer never takes it: a usage cap that stops a turn the CLI opened by itself comes while the chat is idle.
          const evs = streamingEventsRef.current;
          if (streamingContentRef.current || evs.length > 0) {
            const lastErr = evs[evs.length - 1];
            const isDupErr = lastErr?.type === "error" && (lastErr as { message?: string }).message === ev.message;
            if (!isDupErr) streamingEventsRef.current = [...evs, ev as ChatEvent];
            syncMessages();
            break;
          }
        }
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          // No assistant message in progress — render as a standalone system message.
          // Do NOT keep it in streamingEventsRef, or the `done` handler re-materializes
          // the same error as a duplicate assistant message.
          if (last?.role === "system" && last.content === ev.message) return prev;
          return [...prev, {
            id: `error-${Date.now()}`,
            role: "system" as const,
            content: ev.message,
            events: [ev as ChatEvent],
            timestamp: serverNowIso(),
          }];
        });
        // Phase reset comes from BE via phase_changed
        break;
      }

      case "team_detected": {
        const teamName = ev.teamName as string;
        if (teamName) {
          teamActivityRef.current.teamNames.add(teamName);
          updateTeamActivity();
          void loadTeamDetail(teamName);
        }
        break;
      }

      case "team_inbox": {
        const msgs = (ev as any).messages as any[];
        if (Array.isArray(msgs)) {
          const existing = teamActivityRef.current.messages;
          existing.push(...msgs);
          if (existing.length > 500) existing.splice(0, existing.length - 500);
          teamUnreadRef.current += msgs.length;
          updateTeamActivity();
        }
        break;
      }

      case "team_updated": {
        updateTeamActivity();
        break;
      }

      case "bash_output": {
        const tuId = ev.toolUseId as string;
        if (tuId) {
          const existing = bashOutputRef.current.get(tuId);
          if (existing) {
            existing.content += ev.content;
            // Cap at ~500KB to prevent browser OOM on long-running commands
            if (existing.content.length > 500_000) {
              existing.content = existing.content.slice(-500_000);
            }
            existing.lineCount = ev.lineCount as number;
          } else {
            bashOutputRef.current.set(tuId, {
              content: ev.content as string,
              lineCount: ev.lineCount as number,
            });
          }
          syncMessages();
        }
        break;
      }

      case "subagent_status": {
        // A backgrounded Agent finished. Its card has shown a spinner since the launch ack
        // (see isAsyncAgentLaunchAck) — stamp the terminal state so it can settle.
        const tuId = ev.toolUseId as string | undefined;
        const status = ev.status as BackgroundAgentStatus | undefined;
        if (tuId && status) markSubagentStatus(tuId, status);
        break;
      }

      case "background_registry": {
        const shells = (ev.shells as BackgroundShell[]) ?? [];
        backgroundShellsRef.current = shells;
        setBackgroundShells(shells);
        break;
      }

      case "session_worktree": {
        const wt = ev.worktree as SessionWorktree | undefined;
        if (wt && typeof wt.path === "string") {
          setWorktree(wt);
          // Made: later messages of this chat carry no request.
          worktreeWantedRef.current = false;
          setWorktreeWantedState(false);
        }
        break;
      }

      case "background_tasks": {
        setLiveTasks(Array.isArray(ev.tasks) ? ev.tasks as LiveBackgroundTask[] : []);
        break;
      }

      case "background_tool_result": {
        // Only the tab that asked hears this; a move that worked shows as the call's own result.
        if (ev.backgrounded === false) {
          toast.error("Couldn't run the command in the background", { description: typeof ev.error === "string" ? ev.error : undefined });
        }
        break;
      }

      case "done": {
        // A nested completion must never finalize or reset the root stream.
        if (ev.parentToolUseId) break;
        if (!isReplayingRef.current) attemptRef.current?.finish(!!streamingContentRef.current.trim());
        // Idempotent: may receive duplicate done (provider + stream loop finally)
        if (phaseRef.current === "idle") break;
        if (ev.contextWindowPct != null) {
          setContextWindowPct(ev.contextWindowPct);
        }
        if (sessionIdRef.current && !isSessionTabActive(sessionIdRef.current)) {
          // Unread state added via server-side session:unread_changed broadcast — only play sound here
          playNotificationSound("done");
        }
        // Cancel any pending throttled sync — done handler writes final state directly
        if (syncRafRef.current) { clearTimeout(syncRafRef.current); syncRafRef.current = 0; }
        // Finalize the streaming message — preserve SDK UUID for fork/rewind
        const finalContent = streamingContentRef.current;
        const finalEvents = [...streamingEventsRef.current];
        const finalAccount = streamingAccountRef.current;
        turnFinalizedRef.current = !!finalContent || finalEvents.length > 0;
        const doneUuid = ev.lastMessageUuid as string | undefined;
        const doneUsage = ev.usage;
        // Auto-listen with the browser's voice: this tab's own turn, ended as it should. The answer is
        // the whole turn's text, as Listen and Copy take it, so its button shows Stop and Pause.
        const doneSession = sessionIdRef.current;
        const resultOk = !ev.resultSubtype || ev.resultSubtype === "success";
        if (doneSession && !isReplayingRef.current && resultOk && !userStoppedRef.current && browserAutoListenDue(doneSession)) {
          const answer = turnAnswerText(messagesRef.current, finalContent, finalEvents);
          if (answer.trim()) {
            void playBrowserSpeech(answerId(doneSession, voiceReplyKeyForText(answer)), answer, voiceReplySettingsNow()?.speed ?? 1)
              .catch(() => { /* nothing readable, or no voice: the answer is on screen */ });
          }
        }
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last && isStreamingAnswer(last)) {
            return [...prev.slice(0, -1), {
              ...last,
              id: `final-${Date.now()}`,
              content: finalContent || last.content,
              events: finalEvents.length > 0 ? finalEvents : last.events,
              ...(doneUuid && { sdkUuid: doneUuid }),
              ...(doneUsage && { usage: doneUsage }),
            }];
          }
          // No assistant message flushed yet (rAF was still pending when cancelled).
          // Create one from accumulated refs so the response isn't silently lost.
          if (finalContent || finalEvents.length > 0) {
            return [...prev, {
              id: `final-${Date.now()}`,
              role: "assistant" as const,
              content: finalContent,
              events: finalEvents,
              timestamp: serverNowIso(),
              ...(doneUuid && { sdkUuid: doneUuid }),
              ...(doneUsage && { usage: doneUsage }),
              ...finalAccount,
            }];
          }
          return prev;
        });
        // This turn just rewrote the cache, so the idle clock restarts here. Done locally
        // rather than waiting for the next `session_state`: a tab left open for hours may
        // never reconnect, and that is exactly the case the notice exists for.
        if (doneUsage) {
          setPromptCache((prev) => prev && {
            ...prev,
            lastTurnEndedAt: Date.now(),
            billedPrefixTokens: prefixTokens(doneUsage),
            // Left at its previous value when this turn measured none, rather than cleared:
            // a context does not shrink, so the older figure is still the better answer.
            ...(doneUsage.contextTokens != null && { contextTokens: doneUsage.contextTokens }),
            // Same reason: a turn that only read the cache reports no window, and the one
            // already in hand is still the window this session's cache lives in.
            ...(doneUsage.cacheTtlMs != null && { ttlMs: doneUsage.cacheTtlMs }),
            // Unconditional, unlike the two above: `undefined` here is the turn reporting
            // that it re-cached after a compaction, which has to clear the flag.
            compactedAt: doneUsage.compactedAt,
          });
        }
        streamingContentRef.current = "";
        streamingEventsRef.current = [];
        streamingAccountRef.current = null;
        replayTurnUserMsgRef.current = null;
        bashOutputRef.current.clear();
        setStatusMessage(null);
        // Phase transition to idle comes from BE via phase_changed
        break;
      }
    }
  }, [routeToParent, routeToFinalizedParent, syncMessages, markSubagentStatus, markApprovalAnswered, updateTeamActivity, loadTeamDetail]);

  const handleMessage = useCallback((event: MessageEvent) => {
    let data: ChatWsServerMessage;
    try {
      data = JSON.parse(event.data as string) as ChatWsServerMessage;
    } catch {
      return;
    }
    // Temporary diagnostic (see `scroll-jump-log.ts`): which socket messages came just before a jump.
    noteScrollJumpEvent(sessionIdRef.current, (data as { type?: unknown }).type);

    // The AI asked, through a tab tool, for a tab on this device. The server is waiting for
    // the answer, so it is never queued behind a replay.
    if (data.type === "tab_open") {
      void answerTabOpen(data, { sessionId: sessionIdRef.current ?? "", projectName: projectNameRef.current || undefined },
        (message) => sendRef.current(message));
      return;
    }
    // `list_tabs` / `close_tabs`: every device showing the chat answers for its own tabs.
    if ((data as { type?: unknown }).type === "tabs_request") {
      const req = parseTabsRequest(data);
      if (req) {
        void answerTabsRequest(req, { sessionId: sessionIdRef.current ?? "", projectName: projectNameRef.current || undefined },
          (message) => sendRef.current(message));
      }
      return;
    }
    // The same for a PPM Assistant UI tool; refused unless this chat is an Assistant session.
    if (data.type === "assistant_ui") {
      void answerAssistantUi(data, { projectName: projectNameRef.current || undefined, sessionId: sessionIdRef.current ?? undefined },
        (message) => sendRef.current(message));
      return;
    }

    // This device answered a card nothing waits on any more (answered elsewhere, timed out,
    // withdrawn, or from before a restart). Nothing ran; say so instead of looking done.
    if ((data as any).type === "approval_stale") {
      const reqId = (data as any).requestId as string;
      setPendingApproval((cur) => (cur && cur.requestId === reqId ? null : cur));
      markApprovalStale(reqId);
      toast.warning(typeof (data as any).message === "string" ? (data as any).message : "This approval request is no longer valid. Nothing was run.");
      return;
    }

    if (isReplayingRef.current) {
      queuedReplayMessagesRef.current.push(event);
      return;
    }

    // A ping carries the latest stream sequence. If it is ahead of what the tab
    // has seen, request the server's in-flight buffer immediately. This catches
    // a tunnel that keeps heartbeats alive while dropping content frames.
    if ((data as any).type === "ping") {
      const serverSeq = (data as any).streamSeq;
      if (typeof serverSeq === "number" && serverSeq > streamSeqRef.current
        && !resyncInFlightRef.current && !replayTruncatedRef.current) {
        resyncInFlightRef.current = true;
        sendRef.current(JSON.stringify({ type: "resync" }));
      }
      return;
    }

    // Live stream frames must be contiguous. A higher number is evidence that
    // a tunnel/proxy skipped a content frame; request one full snapshot and let
    // the replay establish the authoritative cursor below.
    // A greeting's `streamSeq` is not a frame of the stream but the session's last number, and is
    // taken up where the greeting is handled; counted here it read as a gap and asked for a resync.
    const streamSeq = (data as any).type === "session_state" ? undefined : (data as any).streamSeq;
    if (typeof streamSeq === "number") {
      if (replayTruncatedRef.current) {
        // The prefix is unavailable from the bounded buffer. Continue showing
        // fresh frames and let the normal idle transcript reload fill the gap.
        streamSeqRef.current = Math.max(streamSeqRef.current, streamSeq);
      } else if (streamSeq === streamSeqRef.current + 1) {
        streamSeqRef.current = streamSeq;
      } else if (streamSeq > streamSeqRef.current && !resyncInFlightRef.current) {
        resyncInFlightRef.current = true;
        sendRef.current(JSON.stringify({ type: "resync" }));
      }
    }

    // file:changed, session:unread_changed and jira:* are app-wide and now arrive
    // on the global bus (`use-global-events.ts`) instead of here — a chat socket is
    // not guaranteed to exist since chat tabs mount lazily.

    if (data.type === "message_rejected") {
      const rejected = data;
      const index = typeof rejected.clientMessageId === "string"
        ? pendingSendsRef.current.findIndex((pending) => pending.id === rejected.clientMessageId)
        : pendingSendsRef.current.findLastIndex((pending) => pending.content === rejected.content
          && JSON.stringify(pending.replyTo ?? null) === JSON.stringify(rejected.replyTo ?? null));
      if (index !== -1) {
        const [pending] = pendingSendsRef.current.splice(index, 1);
        // A queued message drew nothing, so there is nothing to remove for it.
        setMessages((prev) => prev.filter((m) => m.id !== pending!.id));
        if (pending!.wasIdle && index === pendingSendsRef.current.length) {
          attemptRef.current?.fail();
          setPhase("idle");
          phaseRef.current = "idle";
        }
        const decoded = decodeMessageBlocks(pending!.encoded);
        rejectionObserverRef.current?.({ content: decoded.content, replyTo: decoded.replyTo, turnRefs: decoded.turnRefs, message: rejected.message });
      }
      if (!rejectionObserverRef.current) toast.error(rejected.message || "Message could not be sent");
      return;
    }

    // The server took a message this socket sent: adopt its text for the bubble drawn at send.
    // Every later dedupe (a replay's user message, a history reload) compares by content.
    if (data.type === "message_accepted") {
      const { clientMessageId, content, serverTime } = data;
      pendingSendsRef.current = pendingSendsRef.current.filter((pending) => pending.id !== clientMessageId);
      noteServerTime(serverTime);
      // Dated when the server took it, on the server's clock: the time cards and history are dated by.
      const acceptedAt = typeof serverTime === "number" && Number.isFinite(serverTime) ? new Date(serverTime).toISOString() : null;
      if (typeof content === "string" || acceptedAt) {
        setMessages((prev) => prev.some((m) => m.id === clientMessageId && ((typeof content === "string" && m.content !== content) || (acceptedAt && m.timestamp !== acceptedAt)))
          ? prev.map((m) => (m.id === clientMessageId
            ? { ...m, ...(typeof content === "string" ? { content } : {}), ...(acceptedAt ? { timestamp: acceptedAt } : {}) }
            : m))
          : prev);
      }
      return;
    }

    // The chat's mode was changed from outside this tab (PPM Assistant, a manager chat, `ppm chat
    // mode`): the tab takes it over, so its next message repeats it instead of undoing the change.
    if ((data as any).type === "permission_mode_changed") {
      const mode = (data as unknown as { mode?: unknown }).mode;
      if (typeof mode === "string") {
        setSessionPermission((prev) => ({
          ...sessionPermissionFromGreeting({ permissionMode: mode, defaultPermissionMode: prev?.fallback }, sessionIdRef.current),
          changedElsewhere: true,
        }));
      }
      return;
    }

    // A message this browser sent (or another device of this session) opened or joined a turn.
    if ((data as any).type === "turn_started") {
      const { turnId, clientMessageId } = data as unknown as { turnId?: unknown; clientMessageId?: unknown };
      if (typeof turnId === "string") {
        currentTurnIdRef.current = turnId;
        seenTurnIdsRef.current = rememberTurnId(seenTurnIdsRef.current, turnId);
        if (typeof clientMessageId === "string") useTurnBindingStore.getState().bind(clientMessageId, turnId);
      }
      // A new turn: whatever was suggested after the last one no longer applies.
      setSuggestion(null);
      setNextStep(null);
      return;
    }

    // The message PPM expects next, after a turn ended. Sent unbuffered; a reconnect gets the
    // current one in `session_state`. One that follows a turn this tab saw superseded is dropped.
    if ((data as any).type === "next_message_suggestion") {
      const next = suggestionFromWire(data);
      if (next && !isSuggestionStale(next.turnId, seenTurnIdsRef.current)) setSuggestion(next);
      return;
    }
    if ((data as any).type === "next_message_suggestion_cleared") {
      const clearedId = (data as unknown as { id?: unknown }).id;
      setSuggestion((cur) => (cur && cur.id === clearedId ? null : cur));
      return;
    }
    // The next-step box, under the same rules.
    if ((data as any).type === "next_step") {
      const box = nextStepFromEvent(data, seenTurnIdsRef.current);
      if (box) setNextStep(box);
      return;
    }
    if ((data as any).type === "next_step_cleared") {
      const clearedId = (data as unknown as { id?: unknown }).id;
      setNextStep((cur) => (cur && cur.id === clearedId ? null : cur));
      return;
    }

    // A user message this device did not draw: one sent from another device/tab, or a queued
    // message (this device's too) that the AI has just started reading.
    if ((data as any).type === "user_message") {
      historyActivityRef.current++;
      const content = (data as any).content as string;
      const clientId = (data as any).clientMessageId;
      // Mid-turn the message splits the turn: what streamed so far is its own reply, and the
      // stream after it starts a new one, as a follow-up the sender typed always did.
      if (phaseRef.current !== "idle" && !messagesRef.current.some((m) => typeof clientId === "string" && m.clientId === clientId)) {
        finalizeStreamingAssistant();
      }
      setMessages((prev) => {
        const last = prev[prev.length - 1];
        // Dedupe: a concurrent turn_events replay or REST refetch may already have appended this
        // message, and the sender's own bubble carries the same id when one was drawn.
        if (typeof clientId === "string" && prev.some((m) => m.clientId === clientId)) return prev;
        if (typeof clientId !== "string" && last?.role === "user" && last.content === content) return prev;
        return [...prev, {
          id: `user-remote-${Date.now()}`,
          role: "user" as const,
          content,
          timestamp: (data as any).timestamp ?? serverNowIso(),
          ...(typeof clientId === "string" ? { clientId } : {}),
        }];
      });
      return;
    }

    if ((data as any).type === "queue_state") {
      const queue = (data as any).queue;
      if (Array.isArray(queue)) setQueuedMessages(queue);
      return;
    }
    if ((data as any).type === "queue_edit_started") {
      const { id, content, error } = data as unknown as { id: string; content?: string; error?: string };
      // No text from here: the composer put it in when Edit was pressed (`chat-tab`), so an answer arriving after the
      // person typed or sent cannot join or follow the edit.
      const reclaim = reclaimIdsRef.current.delete(id);
      if (typeof content !== "string" && error) { if (!reclaim) toast.info(error); setQueuedEditRefused({ id }); }
      return;
    }
    if ((data as any).type === "queue_taken_back") {
      const { id, content, error } = data as unknown as { id: string; content?: string; error?: string };
      const discard = discardIdsRef.current.delete(id);
      if (typeof content === "string") { if (!discard) setTakenBack({ id, content }); }
      else if (error) toast.info(error);
      return;
    }

    // Handle title updates from SDK summary
    if ((data as any).type === "title_updated") {
      setSessionTitle((data as any).title ?? null);
      return;
    }

    // The provider adopted its own session id for this conversation. Tell the
    // owner so the tab follows: the server has already re-keyed itself, and the
    // transcript from here on is written under the new id, so a tab still
    // holding the old one would reload into an empty conversation.
    if ((data as any).type === "session_migrated") {
      const migratedTo = (data as any).newSessionId as string | undefined;
      if (migratedTo && migratedTo !== sessionIdRef.current) {
        attemptRef.current?.migrate(migratedTo);
        onSessionMigratedRef.current?.(migratedTo);
      }
      return;
    }

    if ((data as any).type === "mcp_status") {
      const list = (data as any).needsAuth;
      setMcpNeedsAuth(Array.isArray(list) ? list : []);
      return;
    }

    if ((data as any).type === "turn_stop") {
      setTurnStop((data as any).stop ?? null);
      return;
    }

    if ((data as any).type === "run_outcome") {
      // Graded after the turn's `done`, so a new turn may already run: it is about the turn before.
      if (phaseRef.current === "idle") {
        const o = (data as any).outcome as RunOutcome | undefined;
        setRunOutcome(showsRunLine(o) ? o : null);
      }
      return;
    }

    if ((data as any).type === "prompt_suggestion") {
      const suggestion = (data as any).suggestion;
      if (typeof suggestion === "string" && phaseRef.current === "idle") setPromptSuggestion(suggestion);
      return;
    }

    if ((data as any).type === "effort_status") {
      setEffortStatus(((data as any).status as EffortStatus | undefined) ?? null);
      return;
    }

    // Handle compact status events
    if ((data as any).type === "compact_status") {
      const status = (data as any).status;
      if (status === "compacting") {
        setCompactStatus("compacting");
      } else if (status === "done") {
        setCompactStatus(null);
        // Do NOT refetch here — compact_done arrives mid-stream while the SDK
        // continues processing.  Calling refetchMessages() would: (1) replace
        // all messages with REST history (killing the in-progress streaming
        // assistant message), (2) reset streamingContentRef/streamingEventsRef,
        // and (3) let the next flushMessages overwrite the last REST message
        // with empty streaming content — making the UI appear frozen.
        // The turn-end idle transition already calls refetchRef (phase→idle
        // handler) which safely loads compacted history after streaming stops.
      }
      return;
    }

    // Handle phase transitions from BE
    if ((data as any).type === "phase_changed") {
      const p = (data as any).phase as SessionPhase;
      const wasActive = phaseRef.current !== "idle";
      if (!wasActive && p !== "idle") turnFinalizedRef.current = false;
      if (p !== "idle") historyActivityRef.current++;
      // A new turn is running, so the last one's stop (and its suggestions) no longer describe the session.
      if (p !== "idle") { setTurnStop(null); setSuggestion(null); setPromptSuggestion(null); setRunOutcome(null); setNextStep(null); }
      setPhase(p);
      phaseRef.current = p;
      setConnectingElapsed(p === "connecting" ? ((data as any).elapsed ?? 0) : 0);
      // Safety: idle phase means no turn running — ensure compact indicator does not linger.
      // BE should broadcast compact_status=done too, but this is a belt-and-braces clear.
      if (p === "idle") {
        const replayWasTruncated = replayTruncatedRef.current;
        resyncInFlightRef.current = false;
        replayTruncatedRef.current = false;
        setCompactStatus(null);
        setStatusMessage(null);
        // Completion can arrive after lost content/done frames. Reconcile once
        // the turn is idle so the answer appears without a manual reload.
        if (replayWasTruncated || (wasActive && !turnFinalizedRef.current)) refetchRef.current?.();
      }
      return;
    }

    // Handle session state (replaces connected + status)
    if ((data as any).type === "session_state") {
      noteServerTime((data as any).serverTime);
      setIsConnected(true);
      // A live session may have no buffered events yet, so no turn_events frame
      // will follow. This acknowledgement already confirms the connection.
      setIsReconnecting(false);
      setConnectedSessionId((data as any).sessionId ?? sessionIdRef.current);
      const state = data as any;
      const p = state.phase as SessionPhase;
      if (p !== "idle") historyActivityRef.current++;
      const wasIdle = phaseRef.current === "idle";
      if (wasIdle && p !== "idle") turnFinalizedRef.current = false;
      setPhase(p);
      phaseRef.current = p;
      // Turns opened before this socket joined: what a Copy turn link on those messages needs.
      bindAll(state.turnBindings);
      // Builders that do not carry the queue leave it as it was.
      if (Array.isArray(state.queue)) setQueuedMessages(state.queue);
      if (
        state.sessionTitle &&
        state.sessionTitle !== "Resumed Chat" &&
        state.sessionTitle !== "Chat" &&
        !(providerId === "antigravity" && state.sessionTitle === "New Chat")
      ) {
        setSessionTitle(state.sessionTitle);
      }
      if (state.model) {
        if (pendingModelRef.current && state.model !== pendingModelRef.current) {
          // Server reported a model that predates the user's unconfirmed pick
          // (e.g. default sent on first connect of a draft chat). Keep the local
          // choice — the first message carries it and the server will persist it.
        } else {
          if (state.model === pendingModelRef.current) pendingModelRef.current = null;
          setModelState(state.model);
          modelRef.current = state.model;
        }
      }
      if (typeof state.effort === "string") {
        setEffortState(state.effort);
        effortRef.current = state.effort;
      }
      // Only the greetings that carry the effort carry this; the others leave it as it was.
      if ("effortStatus" in state) setEffortStatus((state.effortStatus as EffortStatus | null) ?? null);
      // Display only. Writing this back into the ref would promote a server-derived
      // default into an explicit user choice that rides along on every message and
      // pins the session — the path that silently disabled thinking.
      if (typeof state.thinking === "boolean") {
        setThinkingState(state.thinking);
      }
      // The server's word on which card waits: none means none, even one shown before a
      // reconnect — after a restart nothing is waiting on it any more.
      setPendingApproval((cur) => {
        const next = approvalAfterGreeting(cur, state);
        if (!next && cur && approvalToastRef.current != null) { toast.dismiss(approvalToastRef.current); approvalToastRef.current = null; }
        return next;
      });
      // Sync compact indicator from authoritative server state (covers reconnect).
      // state.compactStatus is "compacting" | null — treat undefined as null for back-compat.
      setCompactStatus(state.compactStatus === "compacting" ? "compacting" : null);
      // The server reads it from the trace on every connect, so a reload or a reconnect still
      // says how the last turn ended. A greeting without the field (a model switch) keeps it.
      if (p !== "idle") setTurnStop(null);
      else if ("turnStop" in state) setTurnStop((state.turnStop as TurnStop | null) ?? null);
      if (p !== "idle") setRunOutcome(null);
      else if ("runOutcome" in state) {
        const o = state.runOutcome as RunOutcome | null;
        setRunOutcome(showsRunLine(o) ? o : null);
      }
      // The server sends the current suggestion only while idle; a greeting without the field
      // (a model switch) leaves the one shown alone.
      if (p !== "idle") setSuggestion(null);
      else if ("suggestion" in state) {
        const greeted = suggestionFromWire(state.suggestion);
        setSuggestion(greeted && !isSuggestionStale(greeted.turnId, seenTurnIdsRef.current) ? greeted : null);
      }
      if (p !== "idle") setNextStep(null);
      else if ("nextStep" in state) setNextStep(nextStepFromEvent(state.nextStep, seenTurnIdsRef.current));
      // Read back from the session trace on every connect: the transcript has no record of them.
      if ("aiApproved" in state) setAiApprovedMarks(marksFromGreeting(state.aiApproved));
      // The server is the only holder of when the cache was last written and how big the
      // replayed prefix was — neither is in the transcript, so a reload has to be told.
      setPromptCache((state.promptCache as PromptCacheState | undefined) ?? null);
      // Only the connect greetings carry it; the others (a model switch) leave it alone.
      if ("permissionMode" in state) {
        setSessionPermission(sessionPermissionFromGreeting(state, (data as any).sessionId ?? sessionIdRef.current));
      }
      setMcpNeedsAuth(Array.isArray(state.mcpNeedsAuth) ? state.mcpNeedsAuth : []);
      // Likewise: a chat an extension bound with a policy runs in a clamped mode, said on connect.
      if ("boundPermissionMode" in state) {
        setBoundPermissionMode(typeof state.boundPermissionMode === "string" ? state.boundPermissionMode : null);
      }
      // If idle, refetch history (completed turns) and hide overlay.
      // Skip when nothing could have changed: the phase was already idle locally
      // and the full transcript finished loading moments ago — on boot the WS
      // connects right after the mount fetch and this refetch would re-download
      // the entire history (and remount every transcript image) for no reason.
      // A greeting that names the session's last event number reloads only when this tab missed
      // one (see `idleGreetingNeedsHistory`), and brings the tab's own number in line with it, so
      // the next ping does not read a fresh tab's 0 as a gap and ask for a resync every 5 s.
      if (p === "idle") {
        const replayWasTruncated = replayTruncatedRef.current;
        resyncInFlightRef.current = false;
        replayTruncatedRef.current = false;
        const serverSeq = typeof state.streamSeq === "number" ? state.streamSeq as number : undefined;
        const needsHistory = idleGreetingNeedsHistory({
          replayWasTruncated,
          wasIdle,
          historyFresh: Date.now() - historyLoadedAtRef.current < 5000 || initialHistoryPendingRef.current,
          serverSeq,
          clientSeq: streamSeqRef.current,
        });
        if (serverSeq !== undefined) streamSeqRef.current = serverSeq;
        if (needsHistory) refetchRef.current?.();
        setIsReconnecting(false);
      }
      // If streaming, turn_events message will follow
      return;
    }

    // Handle turn_events (reconnect sync with rAF chunking)
    if ((data as any).type === "turn_events") {
      historyActivityRef.current++;
      const events = (data as any).events as unknown[];
      const userMessage = (data as any).userMessage as string | null;
      if (!events?.length && !userMessage) { setIsReconnecting(false); return; }

      // Cancel any replay still chunking from a prior turn_events — otherwise its
      // remaining rAF chunks keep appending onto the array this one resets below.
      if (replayRafRef.current) { cancelAnimationFrame(replayRafRef.current); replayRafRef.current = 0; }

      // Replay owns the active turn — record it so the REST merge can trim its
      // duplicate copy (see session-change effect).
      replayTurnUserMsgRef.current = userMessage;

      // Rebuild the active turn from scratch (see `replayActiveTurn`), off screen: the answer the
      // list shows stays there until the rebuilt one replaces it in one update. Taking it off first
      // left the list ending on the reader's own message for as long as the rebuild took.
      const clientMessageId = typeof (data as any).clientMessageId === "string" ? (data as any).clientMessageId as string : undefined;
      // A flush still waiting would draw the half-rebuilt answer.
      if (syncRafRef.current) { clearTimeout(syncRafRef.current); syncRafRef.current = 0; }
      // What the list shows, kept from the first of overlapping replays rather than a half rebuild.
      if (!isReplayingRef.current) {
        replayShownRef.current = { content: streamingContentRef.current, events: streamingEventsRef.current, account: streamingAccountRef.current };
      }
      replayReplacedIdsRef.current = replayReplacedIds(messagesRef.current, userMessage, clientMessageId);
      replayErrorsRef.current = [];

      // Reset streaming refs
      streamingContentRef.current = "";
      streamingEventsRef.current = [];
      streamingAccountRef.current = null;

      // Process events in chunks via requestAnimationFrame to avoid blocking main thread
      isReplayingRef.current = true;
      const CHUNK_SIZE = 100;
      let offset = 0;
      const processChunk = () => {
        const end = Math.min(offset + CHUNK_SIZE, events.length);
        for (let i = offset; i < end; i++) {
          processStreamEvent(events[i]);
        }
        offset = end;
        if (offset < events.length) {
          replayRafRef.current = requestAnimationFrame(processChunk);
        } else {
          replayRafRef.current = 0;
          isReplayingRef.current = false;
          const snapshotSeq = (data as any).streamSeq;
          const truncated = (data as any).truncated === true;
          const shown = replayShownRef.current;
          replayShownRef.current = null;
          replayReplacedIdsRef.current = new Set();
          if (truncated && shown && shown.events.length >= streamingEventsRef.current.length) {
            // A truncated replay holds only the turn's first events (the server buffers at most
            // 10,000), so it rebuilds less than this tab already shows: keep what is shown and let
            // the live frames carry on from it. The idle history reload fills what was missed.
            streamingContentRef.current = shown.content;
            streamingEventsRef.current = shown.events;
            streamingAccountRef.current = shown.account as { accountId: string; accountLabel: string } | null;
          } else {
            const rebuilt: ReplayedTurn = {
              content: streamingContentRef.current,
              events: [...streamingEventsRef.current],
              account: streamingAccountRef.current,
              standaloneErrors: replayErrorsRef.current,
            };
            // Urgent, not a transition like a streaming flush: the swap must not wait behind the
            // live flushes that follow it.
            setMessages((prev) => commitReplayedTurn(prev, userMessage, clientMessageId, rebuilt));
          }
          replayErrorsRef.current = [];
          replayTruncatedRef.current = truncated;
          if (!truncated && typeof snapshotSeq === "number") {
            streamSeqRef.current = snapshotSeq;
          }
          resyncInFlightRef.current = false;
          setIsReconnecting(false);
          // Preserve websocket order: live text/done must follow the snapshot,
          // even when rebuilding a large snapshot takes several frames.
          const queued = queuedReplayMessagesRef.current.splice(0);
          for (const message of queued) handleMessageRef.current?.(message);
        }
      };
      replayRafRef.current = requestAnimationFrame(processChunk);
      return;
    }

    // Route content events through processStreamEvent
    processStreamEvent(data);
  }, [processStreamEvent, syncMessages, markApprovalStale]);
  handleMessageRef.current = handleMessage;

  // The provider rides along because the server has no other way to learn it for a
  // session whose `session_metadata` row was written by something other than
  // `createSession` (the account claim's upsert leaves `provider_id` NULL). Without
  // it the WS falls back to the *global* default provider, and a claude session on a
  // codex-default install is then resumed as codex — which answers "transcript not
  // found" and drops every message with the composer already emptied. It is only a
  // hint: the server adopts it when nothing is stored, never over a stored value.
  // The client id tells the server a reconnected socket is still this tab (see chat-client-id.ts).
  const wsUrl = sessionId && projectName
    ? `/ws/project/${encodeURIComponent(projectName)}/chat/${sessionId}?providerId=${encodeURIComponent(providerId)}`
      + `&${CHAT_CLIENT_ID_PARAM}=${encodeURIComponent(getChatClientId())}`
    : "";

  const { send, connect: wsReconnect } = useWebSocket({
    url: wsUrl,
    onMessage: handleMessage,
    autoConnect: !!sessionId && !!projectName,
    idleTimeoutMs: 45_000, // Server sends a heartbeat every 5 seconds.
    onConnectionChange: (connected) => {
      if (!connected) {
        attemptRef.current?.fail();
        setIsConnected(false);
        setIsReconnecting(true);
      }
      // session_state, rather than TCP open, confirms chat synchronization.
    },
  });

  // Keep sendRef in sync so handleMessage can flush queued messages
  sendRef.current = send;

  // Load history and reset state when session changes
  useEffect(() => {
    let cancelled = false;
    attemptRef.current?.select(sessionId);
    const historyReconciled = historyReconciledRef.current;
    turnFinalizedRef.current = false;
    historyActivityRef.current++;
    streamSeqRef.current = 0;
    resyncInFlightRef.current = false;
    replayTruncatedRef.current = false;

    // Keep the user's unconfirmed model/thinking picks across the draft→real transition
    // (null → id), but drop them when switching between two existing sessions so one
    // session's choice can't leak into the next.
    if (prevSessionIdRef.current && prevSessionIdRef.current !== sessionId) {
      pendingModelRef.current = null;
      thinkingRef.current = null;
      // One session's account must not label another's. Only on a real session-to-session
      // switch: the draft→real transition (null → id) keeps serving the same conversation.
      setLiveAccount(null);
      setSessionTitle(null);
    } else if (!sessionId) {
      setSessionTitle(null);
    }
    prevSessionIdRef.current = sessionId ?? null;
    pendingSendsRef.current = [];

    setPhase("idle");
    phaseRef.current = "idle";
    setPendingApproval(null);
    if (approvalToastRef.current != null) { toast.dismiss(approvalToastRef.current); approvalToastRef.current = null; }
    setCompactStatus(null);
    // Another session's subprocess saw another MCP state; its session_state brings its own.
    setMcpNeedsAuth([]);
    setTurnStop(null);
    setPromptSuggestion(null);
    setRunOutcome(null);
    setWorktree(null);
    currentTurnIdRef.current = null;
    seenTurnIdsRef.current = [];
    setSuggestion(null);
    setNextStep(null);
    setEffortStatus(undefined);
    // Clear ephemeral pre-compact expansions on session change
    setExpansions(new Map());
    // Drop the previous session's version groups. Keeping them would let the
    // switcher navigate to a session in a different branch tree if the new
    // session's /messages fetch fails or the tab swaps to a draft.
    setVersionMap({});
    applyHistoryWindow();
    refetchAgainRef.current = false;
    loadingOlderRef.current = false;
    setLoadingOlderHistory(false);
    streamingContentRef.current = "";
    streamingEventsRef.current = [];
    replayTurnUserMsgRef.current = null;
    historyLoadedAtRef.current = 0;
    bashOutputRef.current.clear();
    if (syncRafRef.current) { clearTimeout(syncRafRef.current); syncRafRef.current = 0; }
    setIsConnected(false);
    setConnectedSessionId(null);
    setIsReconnecting(false);
    // Reset team state
    teamActivityRef.current = { teamNames: new Set(), messages: [] };
    teamUnreadRef.current = 0;
    setTeamActivity(EMPTY_TEAM_ACTIVITY);
    setTeamMessages([]);

    // Rehydrate the team from disk. team_detected only arrives live and its replay
    // buffer is cleared at every turn boundary, so without this a reload — or any
    // later turn — drops the team UI even while the team is still running.
    if (sessionId) {
      api.get<any[]>("/api/teams").then((teams) => {
        if (cancelled || !Array.isArray(teams)) return;
        // Only the team named after this session. The global list carries other
        // sessions' teams and nothing on disk attributes those to a session, so
        // matching by name is what keeps one session's team out of another's UI.
        const mine = teams.filter((t: any) => (t?.name ?? t?.team_name) === sessionId);
        if (mine.length === 0) return;
        teamActivityRef.current.teamNames.add(sessionId);
        updateTeamActivity();
        void loadTeamDetail(sessionId);
      }).catch(() => {});
    }

    // Snapshot the previous session's message ids. On a same-tab session swap
    // (edit→fork / version switch) a queued send may append optimistic + live
    // streaming messages BEFORE this history fetch resolves. We drop exactly the
    // old session's messages and keep anything added after the swap, so the
    // forked history shows immediately without a reload — and without clobbering
    // the in-flight turn or blanking the screen on a plain version switch.
    const staleIds = new Set(messagesRef.current.map((m) => m.id));

    if (sessionId && projectName) {
      initialHistoryPendingRef.current = true;
      setMessagesLoading(true);
      // Via api.get, not raw fetch: the loading screen is gated on this settling,
      // and a stalled request would otherwise hold the transcript hostage until
      // a page reload.
      api
        .get<any>(
          `${projectUrl(projectName)}/chat/sessions/${sessionId}/messages?providerId=${providerId}&limit=${HISTORY_PAGE_SIZE}`,
        )
        .then((data: any) => {
          if (cancelled || historyReconciledRef.current !== historyReconciled) return;
          // Tolerate the pre-versionMap shape (a bare array): a browser running a
          // cached bundle from before the upgrade would otherwise render an empty
          // history with no error.
          const payload = Array.isArray(data) ? { messages: data, versionMap: {} } : data;
          let history: ChatMessage[] = slimHistoryMessages(Array.isArray(payload?.messages) ? payload.messages : []);
          if (payload?.versionMap) setVersionMap(payload.versionMap);
          applyHistoryWindow(payload);
          // The server served this transcript from a different id than the one
          // asked for: the provider had renamed the session and this tab kept the
          // original. Adopt the real id, so the next turn continues the
          // conversation instead of starting a fresh one beside it.
          if (payload?.canonicalSessionId && payload.canonicalSessionId !== sessionIdRef.current) {
            onSessionMigratedRef.current?.(payload.canonicalSessionId);
          }
          // If a live turn_events replay already owns the active (unfinished) turn,
          // the REST history still contains that same turn — trim it (from its last
          // user message onward) so it isn't rendered twice.
          const activeUserMsg = replayTurnUserMsgRef.current;
          if (activeUserMsg != null) {
            for (let i = history.length - 1; i >= 0; i--) {
              if (history[i]!.role === "user" && history[i]!.content === activeUserMsg) {
                history = history.slice(0, i);
                break;
              }
            }
          }
          setMessages((prev) => {
            const pending = prev.filter((m) => !staleIds.has(m.id));
            return [...history, ...pending];
          });
          historyLoadedAtRef.current = Date.now();
        })
        .catch((err) => {
          if (!cancelled && historyReconciledRef.current === historyReconciled) {
            setMessages((prev) => prev.filter((m) => !staleIds.has(m.id)));
            // Another device deleted this session between opening the tab and
            // this fetch resolving — drop the now-stale row from every shared
            // history list instead of leaving it clickable to a 404. Only a real
            // 404 counts: a message that merely says "not found" ("Provider …
            // not found") is some other failure, and must not drop a live row.
            // (Read by shape, not `instanceof ApiError`: the status is all that matters.)
            if ((err as { status?: unknown } | null)?.status === 404 && projectName) {
              useSessionListStore.getState().removeSession(projectRefForName(projectName), sessionId);
            }
          }
        })
        .finally(() => {
          if (!cancelled) {
            initialHistoryPendingRef.current = false;
            setMessagesLoading(false);
          }
        });
    } else {
      setMessages([]);
    }

    return () => {
      cancelled = true;
      initialHistoryPendingRef.current = false;
      historyRequestRef.current?.abort();
      historyRequestRef.current = null;
      if (syncRafRef.current) clearTimeout(syncRafRef.current);
      syncRafRef.current = 0;
      if (replayRafRef.current) cancelAnimationFrame(replayRafRef.current);
      replayRafRef.current = 0;
      isReplayingRef.current = false;
      queuedReplayMessagesRef.current = [];
      replayShownRef.current = null;
      replayReplacedIdsRef.current = new Set();
      replayErrorsRef.current = [];
    };
  }, [sessionId, providerId, projectName, updateTeamActivity, loadTeamDetail]);

  const turnSettings = useCallback((): TurnSettings => ({
    ...(modelRef.current && { model: modelRef.current }),
    ...(effortRef.current && { effort: effortRef.current }),
    ...(thinkingRef.current !== null && { thinking: thinkingRef.current }),
  }), []);

  const sendMessage = useCallback(
    (typed: string, opts?: SendMessageOptions) => {
      // An attachment-only message is legitimate now that images travel with it: the
      // caller may have nothing to say beyond the picture.
      if (!typed.trim() && !opts?.images?.length) return;
      // `typed` is the text alone. A reply and turn references travel only as their own fields,
      // which the server validates: every edit, restore and re-send path decodes a stored message
      // and passes its blocks that way. A block that is merely part of the text — pasted from
      // elsewhere — stays text, here and on the server, which breaks its markers.
      const content = typed;
      const turnRefs = opts?.turnRefs?.length ? opts.turnRefs : undefined;
      // Ids only: the task block is the server's to write, and `message_accepted` brings it here.
      const taskRefs = opts?.taskRefs?.length ? opts.taskRefs : undefined;
      // The bubble drawn now; the server's `message_accepted` replaces it with the stored text.
      const encodedContent = encodeMessageBlocks(content, { replyTo: opts?.replyTo, turnRefs });
      historyActivityRef.current++;
      // Whatever ended the last turn, this message moves the session past it — and past its suggestion.
      setTurnStop(null);
      setPromptSuggestion(null);
      setSuggestion(null);
      setRunOutcome(null);
      setNextStep(null);

      // Random as well as ordered: `turn_started` hands this id back, and a binding keyed by it
      // must never match a message another tab sent in the same millisecond.
      const optimisticId = `user-${Date.now()}-${++sendOrdinalRef.current}-${randomId()}`;
      pendingSendsRef.current = pendingSendsRef.current.filter((pending) => Date.now() - pending.sentAt < 60_000);
      // An edit is kept too: the server refuses one whose message is no longer held for it, and its text comes back.
      if (opts?.replyTo || turnRefs || taskRefs || opts?.replacesQueued) pendingSendsRef.current.push({
        id: optimisticId, content, encoded: encodedContent, replyTo: opts?.replyTo, turnRefs, sentAt: Date.now(),
        wasIdle: phaseRef.current === "idle",
      });
      // Keep only recent unacknowledged sends; rejection is an immediate response.
      if (pendingSendsRef.current.length > 20) pendingSendsRef.current.shift();

      if (phaseRef.current !== "idle" || opts?.replacesQueued) {
        // Sent while the AI works: it waits in the queue under the conversation (`queue_state`) and
        // joins the conversation as `user_message` when the AI starts reading it. Nothing is drawn
        // here, and the reply streaming now goes on untouched. A rejection still finds it above,
        // and gives its text back.
        send(JSON.stringify({
          type: "message",
          clientMessageId: optimisticId,
          content,
          queued: true,
          ...(opts?.sendNow ? { sendNow: true } : {}),
          ...(opts?.replacesQueued ? { replacesQueued: opts.replacesQueued } : {}),
          permissionMode: opts?.permissionMode,
          images: opts?.images,
          imagePaths: opts?.imagePaths,
          mediaPaths: opts?.mediaPaths,
          replyTo: opts?.replyTo,
          ...(turnRefs ? { turnRefs } : {}),
          // The task chips go with a queued message as with any other: the composer clears them on send.
          ...(taskRefs ? { taskRefs } : {}),
          ...turnSettings(),
          // What this device shows, read now: the Assistant reads it with the message whenever it joins.
          ...(isAssistantProject(projectNameRef.current) ? { uiSummary: readUiSummary() } : {}),
        }));
        return;
      }
      if (sessionIdRef.current) attemptRef.current?.start(sessionIdRef.current, true, isConnected && connectedSessionId === sessionIdRef.current);
      turnFinalizedRef.current = false;

      // Add user message
      setMessages((prev) => [
        ...prev,
        {
          id: optimisticId,
          clientId: optimisticId,
          role: "user" as const,
          content: encodedContent,
          timestamp: serverNowIso(),
        },
      ]);

      // Reset streaming state for new turn
      streamingContentRef.current = "";
      streamingEventsRef.current = [];
      pendingMessageRef.current = null;
      setPhase("initializing");
      phaseRef.current = "initializing";
      setPendingApproval(null);
      if (approvalToastRef.current != null) { toast.dismiss(approvalToastRef.current); approvalToastRef.current = null; }

      // With Auto-listen, the reply to a message sent from this tab plays here by itself. The send is
      // a tap; the reply comes 5-20 s later, so the audio is unlocked now, while the tap still counts.
      userStoppedRef.current = false;
      if (sessionIdRef.current) noteMessageSent(sessionIdRef.current, { voice: !!splitVoiceMessage(content).voice });
      if (autoListenReady()) primeVoiceReplyAudio();
      send(JSON.stringify({
        type: "message",
        clientMessageId: optimisticId,
        content,
        permissionMode: opts?.permissionMode,
        images: opts?.images,
        imagePaths: opts?.imagePaths,
          mediaPaths: opts?.mediaPaths,
        replyTo: opts?.replyTo,
        ...(turnRefs ? { turnRefs } : {}),
        ...(taskRefs ? { taskRefs } : {}),
        ...turnSettings(),
        // Asked for once, by the chat's first message; the server ignores it on any later one.
        ...(worktreeWantedRef.current ? { worktree: newWorktreeName() } : {}),
        // An Assistant session tells the agent what this device shows, with every message.
        ...(isAssistantProject(projectNameRef.current) ? { uiSummary: readUiSummary() } : {}),
      }));
    },
    [send, isConnected, connectedSessionId, turnSettings],
  );

  const sendSuggestionFeedback = useCallback(
    (id: string, action: SuggestionFeedbackMessage["action"]) => {
      const message: SuggestionFeedbackMessage = { type: "suggestion_feedback", id, action };
      send(JSON.stringify(message));
    },
    [send],
  );

  const setModel = useCallback(
    (nextModel: string) => {
      setModelState(nextModel); // optimistic
      modelRef.current = nextModel;
      pendingModelRef.current = nextModel; // guard against session_state clobber until server confirms
      send(JSON.stringify({ type: "set_model", model: nextModel }));
    },
    [send],
  );

  const setEffort = useCallback(
    (nextEffort: string) => {
      setEffortState(nextEffort); // optimistic
      effortRef.current = nextEffort;
      send(JSON.stringify({ type: "set_effort", effort: nextEffort }));
    },
    [send],
  );

  const setThinking = useCallback(
    (enabled: boolean) => {
      setThinkingState(enabled); // optimistic
      thinkingRef.current = enabled;
      send(JSON.stringify({ type: "set_thinking", enabled }));
    },
    [send],
  );

  const respondToApproval = useCallback(
    (requestId: string, approved: boolean, answersById?: AnswersById, choice?: { scope?: "chat" | "project"; message?: string }, remember?: boolean) => {
      send(
        JSON.stringify({
          type: "approval_response",
          requestId,
          approved,
          ...(answersById ? { answersById } : {}),
          // "Allow & remember": the server works out what is remembered from the card itself.
          ...(remember && approved ? { remember: true } : {}),
          // A tool card's "for this chat / project" or a denial's instructions.
          ...(choice ? { data: choice } : {}),
        }),
      );

      // The card shows its answers by question text until the server's own resolution arrives.
      const card = streamingEventsRef.current.find((e) => e.type === "approval_request" && (e as any).requestId === requestId);
      const shown = answersById && card ? answersForDisplay(approvalQuestions(card as unknown as ApprovalRequest), answersById) : undefined;
      unconfirmedAnswersRef.current.add(requestId);
      markApprovalAnswered(requestId, approved, shown);
      setPendingApproval(null);
      if (approvalToastRef.current != null) { toast.dismiss(approvalToastRef.current); approvalToastRef.current = null; }
    },
    [send, markApprovalAnswered],
  );

  /**
   * Take a queued message back; the server answers with `queue_taken_back` (see `takenBack`).
   * `discard`: remove it instead, so nothing comes back to the composer.
   */
  const takeBackQueued = useCallback((id: string, discard = false) => {
    if (discard) discardIdsRef.current.add(id);
    send(queueTakeBackFrame(id, discard));
  }, [send]);
  const startQueuedEdit = useCallback((id: string, reclaim = false) => {
    if (reclaim) reclaimIdsRef.current.add(id);
    send(queueEditStartFrame(id));
  }, [send]);
  const cancelQueuedEdit = useCallback((id: string) => {
    send(queueEditCancelFrame(id));
  }, [send]);
  /** Claude Code's Send now: the AI reads the queue now instead of at its next step. */
  const sendQueuedNow = useCallback(() => {
    send(JSON.stringify({ type: "queue_send_now" }));
  }, [send]);
  const clearTakenBack = useCallback(() => setTakenBack(null), []);
  /**
   * The mode picker's choice, sent at once: the chat takes it now, a running turn included, rather
   * than with the next message. A socket that is down drops it, and the next message carries the
   * mode as before.
   */
  const sendPermissionMode = useCallback((mode: string) => {
    send(JSON.stringify({ type: "set_permission_mode", mode }));
  }, [send]);

  const cancelStreaming = useCallback(() => {
    userStoppedRef.current = true;
    attemptRef.current?.fail();
    if (phaseRef.current === "idle") return;
    send(JSON.stringify({ type: "cancel" }));
    // The Stop draws the turn's answer now: a flush still scheduled would only add an empty one after it.
    if (syncRafRef.current) { clearTimeout(syncRafRef.current); syncRafRef.current = 0; }
    const finalContent = streamingContentRef.current;
    const finalEvents = [...streamingEventsRef.current];
    const account = streamingAccountRef.current;
    setMessages((prev) => {
      const last = prev[prev.length - 1];
      // What streamed was not drawn yet: an answer of its own, with the account that served it.
      if (!last || !isStreamingAnswer(last)) {
        if (!finalContent && finalEvents.length === 0) return prev;
        return [...prev, { id: `final-${Date.now()}`, role: "assistant" as const, content: finalContent, events: finalEvents, timestamp: serverNowIso(), ...account }];
      }
      return [
        ...prev.slice(0, -1),
        {
          ...last,
          id: `final-${Date.now()}`,
          content: finalContent || last.content,
          events: finalEvents.length > 0 ? finalEvents : last.events,
        },
      ];
    });
    streamingContentRef.current = "";
    streamingEventsRef.current = [];
    bashOutputRef.current.clear();
    pendingMessageRef.current = null;
    setPhase("idle");
    phaseRef.current = "idle";
    setPendingApproval(null);
    if (approvalToastRef.current != null) { toast.dismiss(approvalToastRef.current); approvalToastRef.current = null; }
  }, [send]);

  const killBackgroundShell = useCallback((shellId: string) => {
    if (!shellId) return;
    send(JSON.stringify({ type: "kill_background_shell", shellId }));
  }, [send]);

  const stopBackgroundTask = useCallback((taskId: string) => {
    if (!taskId) return;
    send(JSON.stringify({ type: "stop_background_task", taskId }));
  }, [send]);

  const backgroundTool = useCallback((toolUseId: string) => {
    if (!toolUseId) return;
    send(JSON.stringify({ type: "background_tool", toolUseId }));
  }, [send]);

  /** Resolve a `.output` basename (e.g. "b7z9yvujn.output" or "b7z9yvujn") to a tracked shell. */
  const findBackgroundShellByOutput = useCallback((name: string): BackgroundShell | undefined => {
    if (!name) return undefined;
    const stem = name.replace(/\.output$/, "");
    return backgroundShellsRef.current.find(
      (s) => s.shellId === stem || s.outputPath.endsWith(name) || s.outputPath.endsWith(`${stem}.output`),
    );
  }, []);

  // Mirror background shells into the global store so the .output pill resolver
  // (markdown-renderer) and the output panel can reach them without prop threading.
  useEffect(() => {
    if (!sessionId) return;
    useBackgroundOutputStore.getState().setSessionShells(sessionId, backgroundShells);
  }, [sessionId, backgroundShells]);

  useEffect(() => {
    if (!sessionId) return;
    useBackgroundOutputStore.getState().retainSession(sessionId);
    return () => {
      useBackgroundOutputStore.getState().releaseSession(sessionId);
    };
  }, [sessionId]);

  const reconnect = useCallback(() => {
    setIsConnected(false);
    setIsReconnecting(true);
    wsReconnect();
  }, [wsReconnect]);

  const refetchMessages = useCallback(() => {
    if (!sessionId || !projectName || phaseRef.current !== "idle") return;
    // A refetch already on its way is let finish, and run once more after it, rather than
    // aborted for a fresh one. Every `session_state` asks for one, and on a long transcript
    // the answer takes longer than the gap between them (30 s against a few seconds,
    // measured): abort-and-restart then never completed, re-asked forever, and the server —
    // which cannot see an abort — kept every parse running at once until it ran out of memory.
    const inFlight = historyRequestRef.current;
    if (inFlight && !inFlight.signal.aborted && refetchInFlightRef.current === inFlight) {
      refetchAgainRef.current = true;
      return;
    }
    historyRequestRef.current?.abort();
    const request = new AbortController();
    refetchInFlightRef.current = request;
    historyRequestRef.current = request;
    const activity = historyActivityRef.current;
    // No setMessagesLoading(true) here — keep current messages visible while
    // fetching in the background (stale-while-revalidate). The initial load
    // in the session-change useEffect already handles the first-time loading screen.
    // `from` keeps every page already scrolled in: asking for the newest page only
    // would silently drop them the moment a turn ends.
    const from = historyStartRef.current;
    api.get<any>(`${projectUrl(projectName)}/chat/sessions/${sessionId}/messages?providerId=${providerId}&from=${from}&limit=${HISTORY_PAGE_SIZE}`, { signal: request.signal })
      .then((data: any) => {
        // A turn may have started while this fetch was in flight (e.g. edit→fork
        // swaps the session, session_state arrives idle and triggers this refetch,
        // then the queued edited message sends and moves phase off idle). The
        // fetched history predates that send, so replacing now would drop the
        // just-sent user message — leaving it missing until a manual reload.
        if (request.signal.aborted || historyRequestRef.current !== request
          || historyActivityRef.current !== activity || phaseRef.current !== "idle"
          || sessionIdRef.current !== sessionId || projectNameRef.current !== projectName
          || isReplayingRef.current) return;
        // Same back-compat unwrap as the initial load above.
        const payload = Array.isArray(data) ? { messages: data, versionMap: undefined } : data;
        // versionMap is refreshed independently of the length guard below: an
        // edit changes the branch tree without necessarily changing history
        // length, and the `n/m` counts must not go stale.
        if (payload?.versionMap) setVersionMap(payload.versionMap);
        // An older page landed while this was in flight: the window now starts before
        // `from`, so replacing with this slice would throw away what was just scrolled in.
        // Ask again from where the window starts now.
        // One still loading re-runs this when it lands (see loadOlderHistory).
        if (loadingOlderRef.current) {
          refetchAfterOlderRef.current = true;
          return;
        }
        if (historyStartRef.current !== from) {
          queueMicrotask(() => refetchRef.current?.());
          return;
        }
        if (Array.isArray(payload?.messages) && payload.messages.length > 0) {
          historyReconciledRef.current++;
          if (syncRafRef.current) { clearTimeout(syncRafRef.current); syncRafRef.current = 0; }
          applyHistoryWindow(payload);
          setMessages(slimHistoryMessages(payload.messages));
          streamingContentRef.current = "";
          streamingEventsRef.current = [];
        }
        historyLoadedAtRef.current = Date.now();
      })
      .catch(() => {})
      .finally(() => {
        if (refetchInFlightRef.current !== request) return;
        refetchInFlightRef.current = null;
        // Asked for again while this ran: once, now, with whatever changed meanwhile.
        if (refetchAgainRef.current && !request.signal.aborted) {
          refetchAgainRef.current = false;
          refetchRef.current?.();
        }
      });
  }, [sessionId, providerId, projectName, applyHistoryWindow]);

  /** Fetch the page of history just older than what is loaded and prepend it. */
  const loadOlderHistory = useCallback(async (): Promise<void> => {
    const before = historyStartRef.current;
    if (!sessionId || !projectName || before <= 0 || loadingOlderRef.current) return;
    loadingOlderRef.current = true;
    setLoadingOlderHistory(true);
    try {
      const data = await api.get<any>(
        `${projectUrl(projectName)}/chat/sessions/${sessionId}/messages?providerId=${providerId}&limit=${HISTORY_PAGE_SIZE}&before=${before}`,
      );
      // The tab moved to another session, or a refetch re-based the window, while
      // this was in flight — prepending now would splice two different lists.
      if (sessionIdRef.current !== sessionId || historyStartRef.current !== before) return;
      const older = slimHistoryMessages(Array.isArray(data?.messages) ? data.messages : []);
      // A transition, so rendering the page (Markdown, diffs: 50-200 ms on a big chat) yields to
      // the reader's scrolling instead of holding the main thread in one task.
      startTransition(() => {
        setMessages((prev) => {
          const have = new Set(prev.map((m) => m.id));
          return [...older.filter((m) => !have.has(m.id)), ...prev];
        });
        applyHistoryWindow(data);
      });
    } finally {
      loadingOlderRef.current = false;
      setLoadingOlderHistory(false);
      if (refetchAfterOlderRef.current) {
        refetchAfterOlderRef.current = false;
        refetchRef.current?.();
      }
    }
  }, [sessionId, providerId, projectName, applyHistoryWindow]);

  // Keep refetchRef in sync
  refetchRef.current = refetchMessages;

  /** Fetch pre-compact transcript. Idempotent: re-expanding same id replaces entry. */
  const expandCompact = useCallback(async (compactMessageId: string, jsonlPath: string): Promise<number> => {
    if (!projectName) throw new Error("No project context available");
    // Claude's compact summary references the CURRENT session file (pre+summary+post).
    // Strip the `pc-{hash}-` prefix added by prefixPreCompactIds for nested expansions
    // so BE receives the raw session uuid and truncates at the correct boundary.
    const rawUuid = compactMessageId.replace(/^pc-[^-]+-/, "");
    const url =
      `${projectUrl(projectName)}/chat/pre-compact-messages` +
      `?jsonlPath=${encodeURIComponent(jsonlPath)}` +
      `&before=${encodeURIComponent(rawUuid)}`;
    const loaded = await api.get<ChatMessage[]>(url);
    const prefixed = prefixPreCompactIds(loaded, jsonlPath);
    // A transition, like an older page: an expansion can be hundreds of messages at once.
    startTransition(() => {
      setExpansions((prev) => {
        const next = new Map(prev);
        next.set(compactMessageId, prefixed);
        return next;
      });
    });
    return prefixed.length;
  }, [projectName]);

  const isCompactExpanded = useCallback((id: string) => expansions.has(id), [expansions]);

  /** Remove a single message from the local view (e.g. dismiss an error bubble). */
  const dismissMessage = useCallback((id: string) => {
    setMessages((prev) => prev.filter((m) => m.id !== id));
  }, []);

  /** Remove all system/error bubbles from the local view. */
  const clearErrors = useCallback(() => {
    setMessages((prev) => prev.filter((m) => m.role !== "system"));
  }, []);

  /** Flattened view: expansions prepended before their compact cards. */
  const renderedMessages = useMemo(
    () => flattenWithExpansions(messages, expansions),
    [messages, expansions],
  );

  return {
    messages,
    renderedMessages,
    expandCompact,
    isCompactExpanded,
    dismissMessage,
    clearErrors,
    messagesLoading,
    versionMap,
    hasOlderHistory: historyStart > 0,
    loadingOlderHistory,
    loadOlderHistory,
    userOrdinalOffset,
    historyPredecessorId,
    isStreaming,
    phase,
    isReconnecting,
    connectingElapsed,
    pendingApproval,
    contextWindowPct,
    compactStatus,
    promptCache,
    mcpNeedsAuth,
    turnStop,
    runOutcome,
    aiApprovedMarks,
    promptSuggestion,
    nextStep,
    worktree,
    worktreeWanted,
    setWorktreeWanted,
    sessionPermission,
    boundPermissionMode,
    statusMessage,
    sessionTitle,
    /** Account the server last reported for this session — beats the polled usage label. */
    liveAccount,
    model,
    setModel,
    effort,
    setEffort,
    effortStatus,
    thinking,
    setThinking,
    turnSettings,
    teamActivity,
    teamMessages,
    markTeamRead,
    bashPartialOutput: bashOutputRef,
    backgroundShells,
    killBackgroundShell,
    liveTasks,
    stopBackgroundTask,
    backgroundTool,
    findBackgroundShellByOutput,
    sendMessage,
    queuedMessages,
    takeBackQueued,
    startQueuedEdit,
    cancelQueuedEdit,
    queuedEditRefused,
    sendQueuedNow,
    takenBack,
    clearTakenBack,
    currentTurnIdRef,
    suggestion,
    sendSuggestionFeedback,
    respondToApproval,
    sendPermissionMode,
    cancelStreaming,
    reconnect,
    refetchMessages,
    // Session-scoped: true only once THIS session's session_state greeting
    // arrived. Prevents the previous session's stale `true` from firing the
    // queued-send flush into a still-connecting socket after a session swap.
    isConnected: isConnected && connectedSessionId === sessionId,
  };
}
