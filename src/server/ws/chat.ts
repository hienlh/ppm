import { randomUUID } from "node:crypto";
import { validateReply } from "../../shared/chat-reply.ts";
import { encodeMessageBlocks } from "../../shared/chat-message-blocks.ts";
import { scheduleRunPlacement, validateScheduleRun, type ScheduleRunReference } from "../../shared/chat-schedule-run.ts";
import { validateTurnRefs } from "../../shared/chat-turn-ref.ts";
import { validateTaskIds, type TaskReference } from "../../shared/chat-task-ref.ts";
import { recordTurnGrants } from "../../services/session-turns/turn-grant-ledger.ts";
import { nextMessageSuggestions, startNextMessageSuggestions } from "../../services/next-message-suggestions/next-message-suggestions-runtime.ts";
import { chatService } from "../../services/chat.service.ts";
import { providerRegistry } from "../../providers/registry.ts";
import { resolveChatProjectPath } from "../helpers/resolve-chat-project.ts";
import { listSessions as sdkListSessions } from "@anthropic-ai/claude-agent-sdk";
import { getSessionTitle, incrementSessionUnread, clearSessionUnread, getSessionUnreadCount, getSessionModel, setSessionModel, getSessionProvider, setSessionProvider, getSessionEffort, setSessionEffort, getSessionThinking, setSessionThinking, setSessionMigratedTo, resolveMigratedSession, getSessionDesignSlug, setSessionPermissionMode, getSessionPermissionMode, getStoredPermissionModeAnyAlias, getLastTurnCacheState } from "../../services/db.service.ts";
import { describeApprovalInput } from "../../services/notification-format.ts";
import { VALID_PERMISSION_MODES } from "../../types/config.ts";
import { CHAT_MODE_LABELS, isChatPermissionMode } from "../../shared/chat-permission-mode.ts";
import { VALID_EFFORT_VALUES, THINKING_ADAPTIVE, isThinkingEnabled } from "../../providers/claude-agent-sdk-query-options.ts";
import type { ChatWsClientMessage, SessionPhase } from "../../types/api.ts";
import type { TraceOrigin } from "../../shared/session-trace.ts";
import { sessionBindingFor } from "../../services/extension-session-binding.service.ts";
import { clampBoundPermissionMode } from "../../providers/extension-tool-policy.ts";
// File watching and app-wide broadcasts are owned by the global WS (`./global.ts`)
// — a chat socket is not guaranteed to exist now that chat tabs mount lazily.
import { broadcastGlobalEvent } from "./global.ts";
import { bashOutputSpy } from "../../services/bash-output-spy.ts";
import { nestedSubagentSpy } from "../../services/nested-subagent-spy.ts";
import { resolveSessionDir } from "../../services/subagent-transcript-merger.ts";
import { backgroundShellRegistry } from "../../services/background-shell-registry.ts";
import { basename } from "node:path";
import { configService } from "../../services/config.service.ts";
import { prefixTokens } from "../../shared/turn-usage.ts";
import type { PromptCacheState } from "../../shared/prompt-cache-idle.ts";
import { isAsyncAgentLaunchAck, isTerminalAgentStatus } from "../../shared/background-agent-status.ts";
import {
  backgroundEventRecent,
  clearBackgroundTasks,
  hasRunningTasks,
  noteBackgroundEvent,
  noteTaskEvent,
  type BackgroundTaskState,
} from "./chat-background-tasks.ts";
import { cacheReleaseDelayMs, selectWarmIdleEvictions } from "../../services/subprocess-retention.ts";
import { connectedServerNames, needsAuthServerNames } from "../../services/mcp-oauth/mcp-oauth-redirect.ts";
import { confirmMcpSignInRefusal, mcpBlockedServers } from "./chat-mcp-blocked-calls.ts";
import { mcpStatusEvent, registerMcpSignInSync } from "./chat-mcp-sign-in-sync.ts";
import { refreshEffortStatus, sessionEffortStatus } from "./chat-effort-status.ts";
import type { EffortStatus } from "../../shared/effort-status.ts";
import { claudeTranscriptExists } from "../../services/claude-transcript-exists.ts";
import { extractAntigravitySessionTitle, findAntigravityTranscriptPath } from "../../providers/antigravity/antigravity-history.ts";
import { registerMemoryGauge } from "../../services/memory-diagnostics.ts";
import { spawnTracker } from "../../services/memory-diagnostics-spawns.ts";
import { selectIdleReleases, type MemoryPressure, type QuietSession, type ReleasePick } from "../../services/memory-guard/idle-subprocess-release.ts";
import type { MemoryWaits } from "../../services/memory-guard/memory-waits.ts";
import { setTabOpenDelivery, tabOpenBroker } from "../../services/tab-tools-mcp/tab-open-broker.ts";
import { assistantUiBroker, setAssistantUiDelivery } from "../../services/assistant-mcp/assistant-ui-tools.ts";
import { parseAssistantUiResult, type UiSummary } from "../../shared/assistant-ui-protocol.ts";
import { setDbApprovalChat, type DbApprovalEvent } from "../../services/db-ai-tools/db-approval-broker.ts";
import { DB_EXECUTE_APPROVAL, dbExecuteApprovalInput } from "../../shared/db-ai-tools.ts";
import type { PpmCardEnd } from "../../shared/ppm-card-end.ts";
import { ppmApprovals } from "./chat-ppm-approvals.ts";
import { claimTurnOrigin, noteQueuedTurnOrigin, turnOriginAfterTurn, turnRunning, type ArrivingMessage } from "./chat-turn-origin.ts";
import { collabApprovalBroker, setCollabApprovalChat, setCollabAutoApprove } from "../../services/session-collab/collab-approval-broker.ts";
import { setVaultCardChat, vaultUnlockBroker, type VaultCardEvent } from "../../services/vault/vault-unlock-broker.ts";
import { VAULT_CARD_APPROVAL } from "../../shared/vault.ts";
import { setVaultSessionResolver } from "../../services/vault/vault-grants.ts";
import { setScrubberSessionResolver } from "../../services/vault/turn-secret-scrubber.ts";
import { setRedactorSessionHooks, transcriptRedactor } from "../../services/vault/transcript-redactor.ts";
import { collabWaits, setCollabIdleProbe } from "../../services/session-collab/collab-waits.ts";
import { collabSessionRenamed, collabTargetWaitingForUser, collabTurnEnded } from "../../services/session-collab/collab-turn-events.ts";
import { cardRaisedFor, waitingCardOf } from "../../services/session-collab/collab-waiting-card.ts";
import { isSpawned } from "../../services/session-collab/session-links.service.ts";
import type { LiveSessionState } from "../../services/session-collab/collab-context.ts";
import { collabApprovalTitle } from "../../services/notification-format.ts";
import {
  SESSION_COLLAB_APPROVAL, SESSION_COLLAB_APPROVAL_EVENT, sessionCollabApprovalInput,
  type SessionCollabAnswer, type SessionCollabApprovalEvent, type SessionCollabApprovalRequest,
} from "../../shared/session-collab.ts";
import { parseTabOpenResult, type TabOpenRequest } from "../../shared/tab-open-protocol.ts";
import { readLastTurnStop } from "../../services/session-trace/turn-stop-reader.ts";
import { describeTurnStop, type TurnStop } from "../../shared/turn-stop.ts";
import { createLogger } from "../../services/logger.ts";
import {
  APPROVAL_END, createPendingApprovals, isEndpointApproval, isPpmApproval, type PendingApprovalEvent, type PendingApprovals,
} from "./chat-pending-approval.ts";
import { announceApprovalRequest } from "./chat-approval-notification.ts";
import { assistantApprovalBroker, setAssistantApprovalDelivery } from "../../services/assistant-mcp/assistant-approval-broker.ts";
import { APPROVAL_NO_LONGER_VALID_MESSAGE, type ApprovalStaleMessage } from "../../shared/assistant-approval.ts";
import {
  effectivePermissionMode, targetChatMode, chatDefaultMode, type ChatDeliveryState,
} from "./chat-deliver-user-message.ts";
import { isAssistantSession } from "../../services/assistant/assistant-session.ts";
import { ASSISTANT_PROJECT_NAME, isAssistantProject } from "../../shared/assistant-project.ts";
import { splitVoiceMessage } from "../../shared/voice-message.ts";
import { collabCardForListeners, settleCollabApprovalFromServer } from "./chat-collab-approval-relay.ts";
import { createApprovalOverdueTimers } from "./chat-approval-overdue.ts";
import { rememberedApprovals, type RememberRequest } from "../../services/remembered-approvals/remembered-approvals.service.ts";
import type { AiApprovedMark, AutoApprovedEvent, SmartApprovalSource } from "../../shared/remembered-approvals.ts";
import { smartDecisionFor } from "./chat-smart-approval.ts";
import { claudeSmartCall } from "../../services/smart-approval/smart-call.ts";
import { traceServerEvent } from "../../services/session-trace/trace-recorder.ts";
import { readAiApprovedMarks } from "../../services/session-trace/ai-approved-reader.ts";
import type { HardLimitHit } from "../../shared/hard-limit-category.ts";
import type { ApprovalRuleRow } from "../../services/remembered-approvals/remembered-approvals-db.ts";
import { APPROVAL_OVERDUE_MS, APPROVAL_OVERDUE_REPEATS_MS } from "../../shared/assistant-limits.ts";
import { assistantProviderDefaults, onAssistantSettingsSaved, startupPermissionsChanged } from "../../services/assistant/assistant-settings.service.ts";
import type { TurnReference } from "../../shared/chat-turn-ref.ts";
import type { ReplyReference } from "../../shared/chat-reply.ts";
import { userDevices } from "../../services/open-for-user/user-device-registry.ts";
import { CHAT_CLIENT_ID_PARAM, CHAT_NON_VIEWER_PARAM, chatClientIdFrom } from "../../shared/chat-client-id.ts";
import {
  CHAT_BUSY, UNATTENDED_TURN_REFUSAL, isUnattendedTurn, setChatControl, type ApprovalAnswer, type ChatMessageOrigin, type DeliverResult,
  type LiveApprovalCard, type LiveChatState, type MessageServerOrigin,
} from "../../services/chat-control/chat-control.ts";
import {
  answersForDisplay, coerceAnswersById, legacyAnswersToById, normalizeClaudeQuestions, questionsFromWire, toProviderAnswers,
  withSecretAnswersHidden,
} from "../../shared/approval-questions.ts";
import { chatLifecycle } from "../../services/chat-control/chat-lifecycle.ts";
import { isNotificationSuppressed } from "../../services/chat-control/notification-suppressor.ts";
import { neutralizePpmTags, parseWatchEventNotices } from "../../services/assistant-watch/watch-event-text.ts";
import type { LiveModeSwitch, WatchEventNotice } from "../../types/chat.ts";
import { parseWakeNews, type WakeNewsNotice } from "../../shared/assistant-wake-news.ts";
import { dropStaleIdle, registerTokenRotation, type TokenRotationDeps } from "./chat-token-rotation.ts";
import { registerLeftoverSweeper } from "../../services/chat-session-processes/session-processes.service.ts";
import { setTurnRunningProbe } from "../../services/session-turns/session-turn-index.service.ts";
import type { SubprocessCredential } from "../../providers/claude-agent-sdk.ts";
import type { SessionDelivery } from "../../shared/session-collab.ts";
import { pairCounter } from "../../services/session-collab/pair-counter.ts";
import { decidingInput } from "../../services/chat-control/approval-deciding-input.ts";
import type { ApprovalSummary } from "../../shared/assistant-approval.ts";

const log = createLogger("chat");
const bgShellLog = createLogger("bg-shell");

/**
 * How the session's last turn ended, when an error ended it. Told on every connect because
 * nothing in the transcript says so, and a reload otherwise shows a turn that just stops.
 * Never throws into the socket: without the trace the chat simply shows no stop bar.
 */
function lastTurnStop(sessionId: string): TurnStop | null {
  try {
    return readLastTurnStop(sessionId);
  } catch (e) {
    log.warn(`session=${sessionId} could not read how the last turn ended: ${(e as Error).message}`);
    return null;
  }
}

/** Resolve the SESSION's provider config — not the global default provider's.
 * Otherwise a non-default provider's chat (e.g. codex) would inherit claude's values. */
function sessionProviderId(sessionId: string): string {
  return activeSessions.get(sessionId)?.providerId
    ?? resolveStoredProvider(sessionId)
    ?? configService.get("ai").default_provider ?? "claude";
}

function sessionProviderConfig(sessionId: string) {
  return configService.get("ai").providers[sessionProviderId(sessionId)];
}

/**
 * The model and effort an Assistant session starts with, from Settings → PPM Assistant, which
 * stand in for the chat defaults; `{}` for any other session.
 */
function assistantSessionDefaults(sessionId: string): { model?: string; effort?: string } {
  return isAssistantSession(sessionId) ? assistantProviderDefaults(sessionProviderId(sessionId)) : {};
}

/**
 * Which provider owns this session, stored answer first.
 *
 * `chatService.getSession` finds a session by scanning every provider's in-memory
 * map and returning the first hit, which is a guess: a provider that merely *tried*
 * to resume the id keeps an entry for it, and that entry then outranks the recorded
 * owner for as long as the process lives. That is how a claude session, once resumed
 * as codex by a NULL `provider_id`, stayed codex across reconnects and browser
 * reloads even after the row was corrected — only a restart cleared it.
 *
 * `session_metadata.provider_id` is written deliberately at creation, resume and
 * fork, so it is the authority; the scan stays as the fallback for a session created
 * in-process before the row exists.
 *
 * Between the two, a claude transcript on disk settles an empty row — the unread upsert
 * creates rows with no provider, and the scan can name codex for a claude id it merely
 * tried to resume. The answer is persisted so routes and restarts agree with it.
 */
function resolveStoredProvider(sessionId: string): string | undefined {
  const stored = getSessionProvider(sessionId);
  if (stored) return stored;
  if (claudeTranscriptExists(sessionId)) {
    try { setSessionProvider(sessionId, "claude"); } catch { /* non-fatal */ }
    return "claude";
  }
  if (findAntigravityTranscriptPath(sessionId)) {
    try { setSessionProvider(sessionId, "antigravity"); } catch { /* non-fatal */ }
    return "antigravity";
  }
  return chatService.getSession(sessionId)?.providerId;
}

/**
 * Adopt the tab's provider when nothing is stored. `session_metadata` rows are written
 * by whichever upsert runs first, and the account claim's leaves `provider_id` NULL —
 * after which the global default decides, so a claude session on a codex-default install
 * resumes as codex and every message dies with "transcript was not found". Persisting the
 * hint fixes the session for good, including the paths (routes, restarts) that never see
 * this socket. Only a provider this server has registered is accepted.
 */
function adoptProviderHint(sessionId: string, hint: string | undefined): void {
  if (!hint || !providerRegistry.get(hint) || getSessionProvider(sessionId)) return;
  try { setSessionProvider(sessionId, hint); } catch { /* non-fatal */ }
}

/** Resolve the model shown in session_state: per-session override, else provider default. */
function resolveSessionModel(sessionId: string): string | undefined {
  return getSessionModel(sessionId) ?? assistantSessionDefaults(sessionId).model ?? sessionProviderConfig(sessionId)?.model;
}

/** Resolve the effort shown in session_state: per-session override, else provider default. */
function resolveSessionEffort(sessionId: string): string | undefined {
  return getSessionEffort(sessionId) ?? assistantSessionDefaults(sessionId).effort ?? sessionProviderConfig(sessionId)?.effort;
}

/** What overrides the effort shown in session_state, if anything does. */
function resolveEffortStatus(sessionId: string, entry: SessionEntry): EffortStatus | null {
  return sessionEffortStatus(providerRegistry.get(entry.providerId), entry, resolveSessionModel(sessionId));
}

/** Whether thinking is effectively ON: per-session override wins, else provider config, else SDK default. */
function resolveSessionThinkingEnabled(sessionId: string): boolean {
  return isThinkingEnabled(
    getSessionThinking(sessionId),
    sessionProviderConfig(sessionId)?.thinking_budget_tokens,
  );
}

const GENERIC_SESSION_TITLES = new Set(["Chat", "Resumed Chat"]);

function isGenericSessionTitle(title: string | undefined | null, providerId?: string): boolean {
  if (!title) return true;
  if (GENERIC_SESSION_TITLES.has(title)) return true;
  if (providerId === "antigravity" && title === "New Chat") return true;
  return false;
}

/** Resolve a real display title without leaking placeholder titles like "Resumed Chat". */
function resolveDisplaySessionTitle(sessionId: string, providerId?: string, inMemoryTitle?: string): string | null {
  const dbTitle = getSessionTitle(sessionId);
  if (dbTitle && !isGenericSessionTitle(dbTitle, providerId)) return dbTitle;
  if (inMemoryTitle && !isGenericSessionTitle(inMemoryTitle, providerId)) return inMemoryTitle;
  if (providerId === "antigravity") {
    const agyTitle = extractAntigravitySessionTitle(sessionId);
    if (agyTitle) return agyTitle;
  }
  return null;
}

const PING_INTERVAL_MS = 5_000; // Detect an active stream gap promptly through a tunnel.
/**
 * When an abandoned session's entry is dropped.
 *
 * Deliberately *not* derived from the cache window. This timer also drops `activeSessions`
 * — which carries up to MAX_TURN_EVENTS buffered events per session, tool results included —
 * plus team watchers and the background-shell registry. Stretching it to the cache window
 * held all of that for an hour to protect a subprocess it knows nothing about.
 *
 * It still must not preempt `scheduleSubprocessRelease`, so when that release is pending the
 * timer reschedules itself instead of running. The two stay independent, and the long wait
 * happens only for sessions that actually have a warm subprocess to protect.
 */
const CLEANUP_TIMEOUT_MS = 5 * 60_000;
/**
 * How many clientless sessions may hold a live SDK subprocess at once.
 *
 * This, not the retention window, is what bounds the memory: a longer window keeps these
 * slots filled for longer but never adds a slot. At ~350MB per subprocess, 10 costs ~3.5GB.
 */
const MAX_WARM_IDLE_SESSIONS = 10;
const MAX_TURN_EVENTS = 10_000; // memory safety cap
/** How much of the final answer is kept for the notification that quotes it. */
const FINAL_TEXT_KEEP = 1_000;
/**
 * How much of the final answer is kept whole, as the reply a Design chat gives a waiting session:
 * one character past what a reply carries, so a longer answer is known to have been cut.
 */
const ANSWER_TEXT_KEEP = 24_001;
/**
 * Share of the turn buffer nested-agent children may take. They are restored
 * from disk on reload anyway; this only keeps a chatty grandchild from evicting
 * the turn's own later events out of a reconnecting client's replay.
 */
const MAX_NESTED_TURN_EVENTS = 2_000;
/**
 * How long an approval raised by an extension-started turn waits for a person when a
 * browser is attached. Nobody asked for the turn from a screen, so an unanswered card must
 * not hold the subprocess for good; with no browser attached it is denied at once.
 */
export const EXTENSION_APPROVAL_DEADLINE_MS = 120_000;
let extensionApprovalDeadlineMs = EXTENSION_APPROVAL_DEADLINE_MS;
/** Shorten the deadline for a test; `null` restores the real one. */
export function setExtensionApprovalDeadlineMs(ms: number | null): void {
  extensionApprovalDeadlineMs = ms ?? EXTENSION_APPROVAL_DEADLINE_MS;
}
const BUFFERABLE_TYPES = new Set([
  "text", "thinking", "tool_use", "tool_result",
  // The line saying a remembered rule approved a request in place of a card.
  "auto_approved",
  // A denial is buffered right after the request an unattended extension turn raised, so a
  // device replaying the turn later sees an answered card rather than a live question.
  "approval_request", "approval_resolved", "error", "done", "account_info", "account_retry",
  "team_detected",
  // The one line saying the chat now runs in a new Claude session: a reconnecting tab must see it too.
  "session_recovered",
]);

export type ChatWsSocket = {
  /**
   * `clientId`: the browser tab, kept across its reconnects (see `shared/chat-client-id.ts`).
   * `origin` is set only by an in-process caller (a script schedule); a browser socket leaves it
   * unset, i.e. `ws`.
   */
  data: { type: string; sessionId: string; projectName?: string; providerHint?: string; clientId?: string; origin?: TraceOrigin; nonViewer?: boolean };
  send: (data: string) => void;
  ping?: (data?: string | ArrayBuffer) => void;
};

/**
 * What a chat socket carries, read from its upgrade URL (`/ws/project/<p>/chat/<id>?...`). The one
 * place that query is read, so every server that upgrades chat sockets (`src/server/index.ts` and
 * the e2e fixtures) agrees on it: a copy that forgot `clientId` left every socket without one, and
 * the chatting tab was lost on every Codex rename however the browser reconnected.
 */
export function chatSocketData(sessionId: string, projectName: string, query: URLSearchParams) {
  return {
    type: "chat" as const,
    sessionId,
    projectName,
    // A hint only: the handler adopts it when the session has no stored provider, so a tab that
    // knows it is a claude chat cannot be resumed as whatever the install's default provider is.
    providerHint: query.get("providerId") ?? undefined,
    // Which tab this is, so a reconnect is recognised; a routing hint, never a credential.
    clientId: chatClientIdFrom(query.get(CHAT_CLIENT_ID_PARAM)),
    // A program connected only to act on the chat (the `ppm` CLI's stop), not a screen showing it:
    // it is never handed a request meant for the device the user is looking at.
    ...(query.get(CHAT_NON_VIEWER_PARAM) === "0" ? { nonViewer: true } : {}),
  };
}

export interface SessionEntry extends BackgroundTaskState {
  providerId: string;
  clients: Set<ChatWsSocket>;
  projectPath?: string;
  projectName?: string;
  pingIntervals: Map<ChatWsSocket, ReturnType<typeof setInterval>>;
  phase: SessionPhase;
  cleanupTimer?: ReturnType<typeof setTimeout>;
  /** The approval card the session shows; only `chat-pending-approval.ts` changes it. */
  pendingApprovalEvent?: PendingApprovalEvent;
  /** Approval cards waiting behind the shown one, oldest first. */
  approvalQueue?: PendingApprovalEvent[];
  turnEvents: unknown[];
  /** The opening of the turn's last top-level text block — the answer a "Chat completed" notification quotes. */
  finalText?: string;
  /** The last finished turn's `finalText`, kept for `session_status` after the notification took it. */
  lastAnswer?: string;
  /** The turn's last top-level text block, up to {@link ANSWER_TEXT_KEEP} characters. */
  answerText?: string;
  /** Client ids of the messages the running turn took (`turn_started` bindings since the last `done`). */
  turnClientIds?: string[];
  /**
   * The last finished turn's whole answer, when that turn ended (epoch ms), and the messages it
   * took: a waiting session is handed the answer only of the turn that took its own message.
   */
  lastFullAnswer?: { text: string; at: number; clientMessageIds: string[] };
  /** The user message that initiated the current turn (for reconnect replay) */
  currentUserMessage?: string;
  /** The sending browser's own id for that message, so a reconnect replay keeps it bound to its turn. */
  currentClientMessageId?: string;
  streamPromise?: Promise<void>;
  permissionMode?: string;
  /** The mode the running subprocess was started in; set while `isStreamingActive`. */
  liveMode?: string;
  /**
   * A mode the live subprocess took for a safe point (`LiveModeSwitch` `safe_point`) and has not put
   * in force yet: the turn that keeps `liveMode` is still running. A later change is compared with
   * this, not with `liveMode`, or changing back before the stop would be skipped. Cleared by
   * `mode_applied` and when the subprocess ends.
   */
  pendingLiveMode?: string;
  /**
   * Approval requests the provider withdrew this turn (`approval_withdrawn`). Smart approvals decide
   * some calls asynchronously, and a card for a request withdrawn meanwhile must not be shown.
   */
  withdrawnApprovals?: Set<string>;
  /** Per-session model override; falls back to provider default when undefined */
  model?: string;
  /** Whether the persistent event consumer loop is running */
  isStreamingActive: boolean;
  /** Active team watchers keyed by team name */
  teamWatchers: Map<string, { cleanup: () => void }>;
  /** Set of detected team names for this session */
  teamNames: Set<string>;
  /** toolUseId of a pending TeamCreate call */
  pendingTeamCreate?: string;
  /** Throttle marker for the filesystem probe that finds implicitly-created teams */
  lastImplicitTeamProbe?: number;
  /** Compact indicator state — sticky until turn ends or boundary received, synced on reconnect */
  compactStatus?: "compacting" | null;
  /** MCP servers the subprocess reported as `needs-auth` at init — drives the chat's sign-in bar */
  mcpNeedsAuth?: string[];
  /** MCP servers connected at the last init: whose call coming back unauthorized names the server. */
  mcpConnected?: string[];
  /** MCP calls waiting for their result, and the servers already told about (`chat-mcp-blocked-calls.ts`). */
  mcpCallsInFlight?: Map<string, string>;
  mcpSignInNoticed?: Set<string>;
  mcpSignInChecked?: Set<string>;
  /** What the subprocess said at the last turn's start about the effort it sends — see chat-effort-status.ts */
  effortStatus?: EffortStatus;
  /** toolUseIds of Bash/Agent calls launched with run_in_background — their spy outlives the tool_result */
  backgroundToolUseIds?: Set<string>;
  /** Nested-agent children buffered into turnEvents this turn (see MAX_NESTED_TURN_EVENTS) */
  nestedBuffered?: number;
  /** Monotonic sequence for streamed events, used to detect a downstream content gap. */
  streamSeq: number;
  /** When the last client left, for evicting the least recently used warm subprocess */
  idleSince?: number;
  /** When the last turn completed — the moment this session's prompt cache was last written */
  lastTurnEndedAt?: number;
  /** Transcript replayed to the API on that turn — what re-caching it would cost again */
  lastTurnPrefixTokens?: number;
  /** Context that turn actually held, measured per API call rather than summed */
  lastTurnContextTokens?: number;
  /** Cache window the API reported on that turn, outranking the credential-shaped guess */
  lastTurnCacheTtlMs?: number;
  /** A compaction the last turn ended on, which leaves the cached prefix inapplicable */
  lastTurnCompactedAt?: number;
  /**
   * When the message that opened the current turn reached the server — what "time to first
   * event" is measured from. The consumer loop outlives turns, so its own clock would count
   * the idle gap before a follow-up as waiting on the provider.
   */
  turnRequestedAt?: { at: number; cold: boolean };
  /**
   * The latest turns a sent message opened, newest last (`turn_started`). Kept past the turn, in
   * every greeting, so a device that joins later can still tell which turn its message became.
   */
  turnBindings?: TurnBinding[];
  /** When the phase last left idle; cleared when it returns there. */
  runningSince?: number;
  /** Pending release of the subprocess once its prompt cache lapses */
  cacheReleaseTimer?: ReturnType<typeof setTimeout>;
  /** The socket whose message opened the latest turn: where the AI's tab tools open a tab. */
  lastSender?: ChatWsSocket;
  /**
   * The tab that socket belongs to. Outlives the socket: when the tab reconnects (a network blip,
   * or a Codex rename reopening it under the thread id) its new socket is the chatting device.
   * Moves with the entry when the session is re-keyed.
   */
  lastSenderClientId?: string;
  /** Events broadcast with no client attached since the session last went idle — logged then, as one count. */
  droppedEvents?: number;
  /**
   * Who sent the latest message, i.e. whose turn the running one is: a message typed mid-turn
   * takes it over. In a `watch` turn nothing is asked of the user — every approval is refused.
   */
  turnOrigin?: ChatMessageOrigin;
  /** The owner of the turn a message queued behind the running one will open (`chat-turn-origin.ts`). */
  nextTurnOrigin?: ChatMessageOrigin;
  /** A release cut the running turn (`announceReleasedMidTurn`); the consumer's end reports it failed. */
  releasedMidTurn?: { error: string; stop: TurnStop };
  /** The running turn was started by a person typing, not by a script through the same door. */
  turnByPerson?: boolean;
  /**
   * What a person last typed into this chat (a browser or Telegram, never another chat, a script or
   * PPM): the request Smart's judge weighs a call against. Another AI's words never stand in for it.
   */
  lastPersonRequest?: string;
  /**
   * The latest message that reached the chat from anywhere, with who sent it: what Smart's judge
   * reads when no person wrote in this chat (its work came from another chat or a schedule).
   */
  lastRequest?: { text: string; from: string };
  nextTurnByPerson?: boolean;
  /**
   * Messages other than a watch report that are on their way in and have not yet started or
   * joined a turn. A cold session's first message spends a while awaiting `resumeSession` with
   * the phase still idle; a watch report arriving then must wait rather than take that turn over.
   */
  messagesArriving?: number;
  /**
   * A watch report or a scheduled message is on its way in. Neither counts in `messagesArriving`
   * (it would find itself arriving and never go in), so without this one each could pass the
   * quiet check while the other was still resuming the session, and both land in one turn.
   */
  quietMessageArriving?: boolean;
  /**
   * Someone pressed Stop (or sent `/stop`) while the current turn ran: it ends as asked, not on
   * an error. Told to `turn_ended` listeners once, then cleared.
   */
  cancelledBy?: ChatMessageOrigin;
  /**
   * Created by the server for a message no browser sent (another session's AI) and joined by no
   * browser since. Such a session's consumer loop outlives its turns like any other, so between
   * turns it counts as idle for the warm-subprocess cap and the cache-expiry release — otherwise
   * nothing would ever free its subprocess, since those run only when a browser socket leaves.
   */
  socketless?: boolean;
  /** The extension whose turn is running (`turnOrigin === "extension"`), for the per-caller cap. */
  extensionId?: string;
  /** Whether the running extension turn may send the "Chat completed" push when it ends. */
  notifyOnDone?: boolean;
  /**
   * An extension's message queued behind the running turn: what its own turn gets (caller,
   * budget, push) once the provider starts it, which is when the running turn ends.
   */
  queuedExtensionTurn?: ExtensionTurnSpec;
  /**
   * One-shot callbacks fired when the running turn ends (`endTurn`). The consumer loop
   * outlives turns, so anything scoped to one turn — a wall-clock budget — must hang off this
   * rather than off the loop's own end.
   */
  onTurnEnd?: Set<() => void>;
  /** The timers that deny an extension turn's approvals nobody answered, by request id. */
  approvalDeadlines?: Map<string, ReturnType<typeof setTimeout>>;
  /** The first error the running (or last) turn reported, for an extension polling `chat:state`. */
  lastError?: string;
  /**
   * Something the subprocess fixed when it started changed (an extension's binding, the PPM
   * Assistant's permission switches): restart it when idle.
   */
  bindingRestartPending?: boolean;
  /** Why, for the log and the reason the abort carries; an extension binding when absent. */
  restartWhy?: { reason: string; note: string };
}

/** An extension's message refused because the next turn already belongs to someone else. */
export const EXTENSION_QUEUE_TAKEN = "BUSY_QUEUED";

/** What an extension's turn carries besides its message (see {@link deliverExtensionMessage}). */
export interface ExtensionTurnSpec {
  /** The extension behind the call; a REST caller shares one name. */
  extensionId: string;
  notifyOnDone: boolean;
  /** Arms the turn's wall-clock budget once the turn is running; tied to that turn's end. */
  onStart?: (entry: SessionEntry) => void;
}

/**
 * Fire and clear the running turn's one-shot callbacks and its extension state. Called once per
 * ended turn — from `emitTurnEnded` and from the consumer's teardown — so nothing scoped to a turn
 * survives the turn that armed it. Idempotent.
 */
function endTurn(sessionId: string, entry: SessionEntry): void {
  for (const timer of entry.approvalDeadlines?.values() ?? []) clearTimeout(timer);
  entry.approvalDeadlines = undefined;
  entry.extensionId = undefined;
  entry.notifyOnDone = undefined;
  const callbacks = entry.onTurnEnd;
  entry.onTurnEnd = undefined;
  if (!callbacks) return;
  for (const cb of callbacks) {
    try { cb(); } catch (e) { log.error(`session=${sessionId} onTurnEnd callback threw: ${(e as Error).message}`); }
  }
}

/** The extension's turn is running now: its caller, its push and its budget apply. */
function beginExtensionTurn(entry: SessionEntry, spec: ExtensionTurnSpec): void {
  entry.extensionId = spec.extensionId;
  entry.notifyOnDone = spec.notifyOnDone;
  entry.lastError = undefined;
  spec.onStart?.(entry);
}

/** An extension started the running turn and no browser is attached to answer for it. */
function unattendedExtensionTurn(entry: SessionEntry): boolean {
  return entry.turnOrigin === "extension" && entry.clients.size === 0;
}

/**
 * A browser is attached to an extension's turn, so its approval is shown as usual — but only for
 * `EXTENSION_APPROVAL_DEADLINE_MS`, after which it is denied the way an unattended one is,
 * whether it is on screen by then or still queued behind another card.
 */
function armExtensionApprovalDeadline(sessionId: string, entry: SessionEntry, requestId: string): void {
  if (entry.turnOrigin !== "extension") return;
  const deadlines = (entry.approvalDeadlines ??= new Map());
  const previous = deadlines.get(requestId);
  if (previous) clearTimeout(previous);
  deadlines.set(requestId, setTimeout(() => {
    entry.approvalDeadlines?.delete(requestId);
    if (activeSessions.get(sessionId) !== entry) return;
    const event = [entry.pendingApprovalEvent, ...(entry.approvalQueue ?? [])].find((e) => e?.requestId === requestId);
    if (!event) return;
    log.info(`session=${sessionId} extension turn: approval ${requestId} unanswered after ${extensionApprovalDeadlineMs / 1000}s, denied`);
    const reason = APPROVAL_END.extensionDeadline;
    // PPM's own approval is settled through its broker, which takes the card off every device
    // itself; a provider's is refused here, as the extension's door, and its card announced gone.
    const ppm = isPpmApproval(event);
    if (!ppm) chatService.resolveApproval(entry.providerId, sessionId, requestId, false, undefined, { reason: reason.code, origin: "extension" });
    if (approvals.clear(sessionId, entry, requestId, reason, ppm ? { deny: true } : { announce: true })) {
      broadcast(sessionId, { type: "phase_changed", phase: entry.phase });
    }
  }, extensionApprovalDeadlineMs));
}

/**
 * The registry's project path for a session — what a running turn actually uses, which can
 * differ from the DB row for an entry made with no row at all.
 */
export function getActiveSessionProjectPath(sessionId: string): string | undefined {
  return activeSessions.get(resolveMigratedSession(sessionId))?.projectPath;
}

/**
 * Who started the session's running turn, as the vault weighs it: the origin, except that a
 * browser-door message a script sent (a schedule's `ctx.ai.chat`) counts as `schedule`, since no
 * person is there to see it. Undefined with no entry.
 */
export function getSessionTurnOwnerForVault(sessionId: string): ChatMessageOrigin | undefined {
  const entry = activeSessions.get(resolveMigratedSession(sessionId));
  if (!entry?.turnOrigin) return undefined;
  if ((entry.turnOrigin === "ws" || entry.turnOrigin === "telegram") && !entry.turnByPerson) return "schedule";
  return entry.turnOrigin;
}

/** Whose the session's running (or last) turn is; undefined with no entry. */
export function getSessionTurnOrigin(sessionId: string): ChatMessageOrigin | undefined {
  return activeSessions.get(resolveMigratedSession(sessionId))?.turnOrigin;
}

/** What an extension polling a session needs: whether a turn runs, its phase, its first error. */
export function getSessionTurnState(sessionId: string): { running: boolean; phase: SessionPhase; lastError?: string } {
  const entry = activeSessions.get(resolveMigratedSession(sessionId));
  if (!entry) return { running: false, phase: "idle" };
  return { running: entry.phase !== "idle", phase: entry.phase, ...(entry.lastError && { lastError: entry.lastError }) };
}

/** Sessions a call of each extension is delivering to right now: extension id → session id → calls. */
const extensionTurnReservations = new Map<string, Map<string, number>>();

/**
 * How many sessions other than `except` have a turn of `extensionId` in flight: running, queued
 * behind another turn, or still being delivered by a call that has reserved its place.
 */
export function countExtensionTurnsInFlight(extensionId: string, except: string): number {
  const sessions = new Set<string>();
  for (const [id, entry] of activeSessions) {
    if (id === except) continue;
    const running = entry.phase !== "idle" && entry.turnOrigin === "extension" && entry.extensionId === extensionId;
    if (running || entry.queuedExtensionTurn?.extensionId === extensionId) sessions.add(id);
  }
  for (const id of extensionTurnReservations.get(extensionId)?.keys() ?? []) if (id !== except) sessions.add(id);
  return sessions.size;
}

/**
 * Take one of the extension's `max` places for a turn in `sessionId`, or null when they are all in
 * use. Checked and taken in one synchronous step, so calls arriving together for different sessions
 * — each behind its own session lock — cannot all pass the check before any of them has started.
 * The caller releases the place once the message is delivered, when the turn counts by itself.
 */
export function reserveExtensionTurn(extensionId: string, sessionId: string, max: number): (() => void) | null {
  if (countExtensionTurnsInFlight(extensionId, sessionId) >= max) return null;
  const held = extensionTurnReservations.get(extensionId) ?? new Map<string, number>();
  extensionTurnReservations.set(extensionId, held);
  held.set(sessionId, (held.get(sessionId) ?? 0) + 1);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const left = (held.get(sessionId) ?? 1) - 1;
    if (left > 0) held.set(sessionId, left);
    else held.delete(sessionId);
    if (held.size === 0 && extensionTurnReservations.get(extensionId) === held) extensionTurnReservations.delete(extensionId);
  };
}

/**
 * Whether nothing is running in the session right now: no consumer loop, or a socketless session
 * between turns with no approval and no background work.
 */
function idleBetweenTurns(sessionId: string, entry: SessionEntry): boolean {
  if (!entry.isStreamingActive) return true;
  return !!entry.socketless && entry.phase === "idle" && !entry.pendingApprovalEvent && !hasBackgroundWork(sessionId)
    && !providerTurnRunning(sessionId, entry);
}

/**
 * Whether the provider's CLI is running a turn the phase does not show yet. A turn the CLI opens
 * by itself (a background task's notification) leaves `idle` only at its first content, and one
 * that hits a 401 is rebuilt before it has any: on 09/12/2026 such a turn was released as idle
 * five seconds into its rebuild, and its chat stayed silent for nineteen hours.
 */
function providerTurnRunning(sessionId: string, entry: SessionEntry): boolean {
  return providerRegistry.get(entry.providerId)?.isTurnInFlight?.(sessionId) === true;
}

/**
 * Whether `sessionId` is an id the session migrated away from while the session lives on under
 * its current id. A tab that missed `session_migrated` reopens the old id and gets a fresh, idle
 * entry, but that entry owns no subprocess: providers resolve the old id to the live one, so an
 * abort by the old id lands on the current session — on 2026-11-10 a socket opened and closed
 * under the old id cut a running spec turn with `cache_expired`. Nothing that frees a subprocess
 * because *this* entry looks idle may act on such an id.
 */
function supersededByLiveEntry(sessionId: string): boolean {
  const current = resolveMigratedSession(sessionId);
  return current !== sessionId && activeSessions.has(current);
}

/** Sessions with no client attached, not mid-turn, still holding a live subprocess. */
function listWarmIdleSessions(): { sessionId: string; entry: SessionEntry; idleSince?: number }[] {
  const out: { sessionId: string; entry: SessionEntry; idleSince?: number }[] = [];
  for (const [sessionId, entry] of activeSessions) {
    if (entry.clients.size > 0 || !idleBetweenTurns(sessionId, entry)) continue;
    if (supersededByLiveEntry(sessionId)) continue;
    const provider = providerRegistry.get(entry.providerId);
    if (!provider?.hasStreamingSession?.(sessionId)) continue;
    out.push({ sessionId, entry, idleSince: entry.idleSince });
  }
  return out;
}

/** Release a session's subprocess, if it still has one and nobody is using it. */
function releaseSubprocess(sessionId: string, reason: string, note: string): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  // Disarm before deciding anything: past this point the pending release is either being
  // performed or is moot, and a timer left armed is not merely stale. startCleanupTimer
  // reschedules itself while `cacheReleaseTimer` is set, so an entry evicted by
  // enforceWarmIdleCap — which calls straight in here — would outlive its own subprocess by
  // up to the full TTL, holding its turnEvents buffer, ping interval, team watchers and
  // shell registry. That is the accumulation the 5-minute cleanup exists to stop, on the one
  // path that only runs when memory is already tight. Clearing here covers every caller.
  if (entry.cacheReleaseTimer) {
    clearTimeout(entry.cacheReleaseTimer);
    entry.cacheReleaseTimer = undefined;
  }
  if (entry.clients.size > 0 || !idleBetweenTurns(sessionId, entry)) return;
  if (supersededByLiveEntry(sessionId)) return;
  const provider = providerRegistry.get(entry.providerId);
  if (!provider?.hasStreamingSession?.(sessionId)) return;
  abortAndReap(entry.providerId, sessionId, reason);
  log.info(`session=${sessionId} released subprocess (${reason}): ${note}`);
}

/**
 * Abort the session's subprocess and, on Windows, end what its CLI started (MCP servers, shells)
 * that would otherwise outlive it (`cli-leftover-reaper.ts`). The abort itself is synchronous, as
 * every caller expects; the children are read right after it, while the CLI is still closing.
 */
function abortAndReap(providerId: string, sessionId: string, reason: string): void {
  // Which CLI it is, read before the abort: the tracker forgets a child once it has exited.
  const cliPids = process.platform === "win32" ? spawnTracker.pidsForSession(sessionId, "claude") : [];
  chatService.abortQuery(providerId, sessionId, reason, "ws");
  if (cliPids.length === 0) return;
  void import("../../services/cli-leftover-reaper.ts")
    .then(async ({ snapshotCliLeftovers, reapCliLeftovers }) => reapCliLeftovers(sessionId, await snapshotCliLeftovers(cliPids)))
    .catch(() => {});
}

/**
 * Drop a session's live subprocess so its next turn is rebuilt from what is on disk.
 *
 * Two kinds of caller need this, both because the subprocess holds state that a change
 * made behind its back cannot reach. A route that rewrites the JSONL: the user strips an
 * oversized image, sends again, and the same image is re-sent from memory and fails
 * identically. And a codex account switch: the app-server was spawned with one account's
 * CODEX_HOME and keeps serving that account no matter what the session's binding now says.
 *
 * `listRunningSessions()` does not cover either case — that skips `phase === "idle"`, and a
 * warm idle subprocess is exactly what both are about. Unlike `releaseSubprocess` this does
 * not require the session to be clientless, because having the tab open is the normal way
 * to reach both buttons.
 */
export function dropIdleSubprocess(sessionId: string, reason: string, note: string): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  // An entry under an id the provider has migrated away from owns no subprocess: the provider
  // resolves the old id to the live session, so aborting here would cut that session's turn.
  if (supersededByLiveEntry(sessionId)) return;
  const provider = providerRegistry.get(entry.providerId);
  if (!provider?.hasStreamingSession?.(sessionId)) return;
  const midTurn = entry.phase !== "idle" || providerTurnRunning(sessionId, entry);
  // Said before the abort: the trace's stop is an error with nothing after it but the abort.
  if (midTurn) announceReleasedMidTurn(sessionId, entry, reason);
  abortAndReap(entry.providerId, sessionId, reason);
  if (entry.cacheReleaseTimer) {
    clearTimeout(entry.cacheReleaseTimer);
    entry.cacheReleaseTimer = undefined;
  }
  if (midTurn) log.warn(`session=${sessionId} released subprocess (${reason}) mid-turn: ${note}`);
  else log.info(`session=${sessionId} released subprocess (${reason}): ${note}`);
}

/**
 * A release that cuts a running turn ends that turn as failed, with an error the chat shows and
 * the trace keeps (`turn-stop-reader.ts`), so a tab opened later and the chat's listeners (its
 * manager, Telegram) hear it. Without this the turn simply vanished: the consumer ends normally
 * and a turn whose phase was still `idle` ends none.
 */
function announceReleasedMidTurn(sessionId: string, entry: SessionEntry, reason: string): void {
  const message = `PPM stopped this chat's ${entry.providerId === "claude" ? "Claude" : "AI"} process (${reason}) while a turn was still running, so that turn did not finish.\nSend a message to continue.`;
  const stop: TurnStop = { message, at: Date.now() };
  traceServerEvent(sessionId, entry.providerId, "error", { message });
  bufferAndBroadcast(sessionId, { type: "error", message });
  broadcast(sessionId, { type: "turn_stop", stop });
  // The consumer's end announces it, so it comes once whatever phase the turn had reached; with
  // no consumer running there is nothing left to wait for.
  if (entry.isStreamingActive) entry.releasedMidTurn = { error: message, stop };
  else emitTurnEnded(sessionId, entry, "failed", { error: message, stop });
}

/**
 * Whether a background agent or shell the session started is still running in its subprocess.
 * The SDK's own task lifecycle is the primary signal (`chat-background-tasks.ts`): it is the only
 * one that sees an agent resumed by `SendMessage`. The launch-ack set and the shell registry stay
 * as well, since each was the only signal for its kind of work before.
 */
export function hasBackgroundWork(sessionId: string): boolean {
  const entry = activeSessions.get(sessionId);
  if (entry && hasRunningTasks(entry)) return true;
  if ((entry?.backgroundToolUseIds?.size ?? 0) > 0) return true;
  return backgroundShellRegistry.list(sessionId).some((sh) => sh.status !== "stopped");
}

/**
 * Release the subprocesses of chats that have been quiet too long, tab open or not, of chats
 * waiting for memory (`memory_wait`), and under memory pressure a few more
 * (`memory-guard/idle-subprocess-release.ts` picks). Only chats between turns with nothing a
 * release would lose: no card, no message arriving or queued, no background work, and not woken a
 * moment ago (its wake message may not have opened its turn yet). Called on every memory reading of
 * the server's watchdog. Returns what it released.
 */
export function releaseQuietSubprocesses(opts: {
  idleMinutes: number;
  pressure: MemoryPressure;
  waits?: Pick<MemoryWaits, "isWaiting" | "recentlyWoken">;
  now?: number;
}): ReleasePick[] {
  const now = opts.now ?? Date.now();
  const quiet: QuietSession[] = [];
  for (const [sessionId, entry] of activeSessions) {
    if (supersededByLiveEntry(sessionId)) continue;
    const provider = providerRegistry.get(entry.providerId);
    if (!provider?.hasStreamingSession?.(sessionId)) continue;
    const busy = entry.phase !== "idle" || !!entry.pendingApprovalEvent || (entry.approvalQueue?.length ?? 0) > 0
      || (entry.messagesArriving ?? 0) > 0 || entry.nextTurnOrigin !== undefined || hasBackgroundWork(sessionId)
      || providerTurnRunning(sessionId, entry);
    if (busy || opts.waits?.recentlyWoken(sessionId)) continue;
    const quietSince = Math.max(entry.lastTurnEndedAt ?? 0, entry.idleSince ?? 0);
    if (!quietSince) continue;
    quiet.push({ sessionId, quietSince, ...(opts.waits?.isWaiting(sessionId) ? { waitingForMemory: true } : {}) });
  }
  const picks = selectIdleReleases(quiet, now, opts);
  for (const p of picks) {
    const [reason, note] = p.why === "idle"
      ? ["idle_release", `Subprocess released: the chat was quiet for ${opts.idleMinutes} min; the next message starts a new one`]
      : p.why === "memory_wait"
        ? ["memory_wait", "Subprocess released: the chat is waiting for memory; PPM wakes it once memory is back"]
        : ["memory_pressure", "Subprocess released: the machine is low on memory and this chat was among the longest quiet"];
    dropIdleSubprocess(p.sessionId, reason, note);
  }
  return picks;
}

/** Tear down the longest-idle subprocesses once too many sessions are holding one. */
function enforceWarmIdleCap(): void {
  const warmIdle = listWarmIdleSessions();
  for (const sessionId of selectWarmIdleEvictions(warmIdle, MAX_WARM_IDLE_SESSIONS)) {
    releaseSubprocess(
      sessionId,
      "warm_idle_cap",
      `Subprocess released early: more than ${MAX_WARM_IDLE_SESSIONS} idle sessions were holding one`,
    );
  }
}

/**
 * Schedule the subprocess release for when this session's prompt cache lapses.
 *
 * Timed from the last completed turn rather than from the disconnect: the cache clock started
 * when the turn was sent, so a session whose last turn is already older than the TTL has
 * nothing left to protect and its subprocess goes at once.
 */
function scheduleSubprocessRelease(sessionId: string): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  if (entry.cacheReleaseTimer) clearTimeout(entry.cacheReleaseTimer);
  entry.cacheReleaseTimer = undefined;

  const provider = providerRegistry.get(entry.providerId);
  if (!provider?.hasStreamingSession?.(sessionId)) return;

  const note = "Subprocess released: its prompt cache has expired, so keeping it warm saves nothing";
  // The window is the provider's to state: an API-key install's cache dies at five minutes,
  // so holding the subprocess for an hour there guards nothing and costs ~350MB.
  // The API's own answer where the turn gave one, the provider's inference otherwise: an
  // install wrongly read as API-key would drop a subprocess at minute five and pay to rebuild
  // a prefix whose cache had fifty-five minutes left. Entry-only, with no DB lookup — a
  // session with no turn in this process has no `lastTurnEndedAt` either, so the delay is 0
  // regardless of the window.
  const ttlMs = entry.lastTurnCacheTtlMs ?? provider.promptCacheTtlMs?.(sessionId);
  const delay = cacheReleaseDelayMs(entry.lastTurnEndedAt, Date.now(), ttlMs);
  if (delay === 0) {
    releaseSubprocess(sessionId, "cache_expired", note);
    return;
  }
  entry.cacheReleaseTimer = setTimeout(() => {
    const e = activeSessions.get(sessionId);
    if (e) e.cacheReleaseTimer = undefined;
    releaseSubprocess(sessionId, "cache_expired", note);
  }, delay);
}

/**
 * What a reconnecting client needs to say whether this session's prompt cache is still warm.
 *
 * The three facts are only known here: when the cache was last written, how long this
 * install's caches live, and how much transcript would have to be re-sent. The browser has
 * none of them after a reload — `ChatMessage.usage` is attached from the live `done` event
 * and is not in the transcript — so a tab reopened the next morning would otherwise have no
 * way to warn that the first message of the day is the expensive one.
 *
 * Null until a turn has both completed and reported its usage: with nothing cached there is
 * nothing to lose, and a size PPM cannot measure must not be guessed at.
 */
function promptCacheSnapshot(sessionId: string, entry: SessionEntry): PromptCacheState | null {
  const provider = providerRegistry.get(entry.providerId);
  const declaredTtlMs = provider?.promptCacheTtlMs?.(sessionId);
  // A provider with no opinion has no Anthropic prompt cache to warn about. Asked before the
  // measured window is consulted, because this gate is about whether there is a cache at all.
  if (declaredTtlMs == null) return null;

  // The entry is memory, and memory is the short-lived half of this. `CLEANUP_TIMEOUT_MS`
  // drops it five minutes after the last tab leaves, and a restart drops it at once — both
  // well inside the hour the cache it describes actually lives. So a session reopened later
  // has to answer from `turn_usage`, which recorded the same three facts on every turn.
  // Memory still wins when it has them: it is this process's own turn, with no clock
  // conversion between here and SQLite's UTC text.
  const persisted = entry.lastTurnEndedAt == null ? getLastTurnCacheState(sessionId) : null;
  const lastTurnEndedAt = entry.lastTurnEndedAt ?? persisted?.endedAtMs;
  const billedPrefixTokens = entry.lastTurnPrefixTokens ?? persisted?.prefixTokens;
  const contextTokens = entry.lastTurnContextTokens ?? persisted?.contextTokens;
  // `usage.cache_creation` beats the guess `promptCacheTtlMs` makes from the credential's
  // shape, which is wrong for a proxy, a custom base_url, or a subscription past its limits.
  const ttlMs = entry.lastTurnCacheTtlMs ?? persisted?.cacheTtlMs ?? declaredTtlMs;
  // Memory first again, and here that matters in the other direction: a live entry that has
  // re-cached since holds `undefined`, which must beat the stale compaction still on the
  // row this session's last turn wrote.
  const compactedAt = entry.lastTurnEndedAt != null ? entry.lastTurnCompactedAt : persisted?.compactedAt;

  return {
    ttlMs,
    // Sent even before a turn has completed: the window is the install's, and a tab that
    // stays connected all day needs it to arm the notice from its own turns.
    ...(lastTurnEndedAt != null && { lastTurnEndedAt }),
    ...(billedPrefixTokens != null && { billedPrefixTokens }),
    ...(contextTokens != null && { contextTokens }),
    ...(compactedAt != null && { compactedAt }),
  };
}

/** Push the current background-shell registry snapshot to a session's clients. */
function broadcastBackgroundRegistry(sessionId: string): void {
  broadcast(sessionId, {
    type: "background_registry",
    sessionId,
    shells: backgroundShellRegistry.list(sessionId),
  });
}

/** Tracks active sessions — persists even when FE disconnects */
const activeSessions = new Map<string, SessionEntry>();
registerMemoryGauge("chat.activeSessions", () => activeSessions.size);
registerMemoryGauge("chat.turnEvents", () => {
  let n = 0;
  for (const e of activeSessions.values()) n += e.turnEvents.length;
  return n;
});
registerMemoryGauge("chat.clients", () => {
  let n = 0;
  for (const e of activeSessions.values()) n += e.clients.size;
  return n;
});

/**
 * A call to `server` came back with an error that reads like an expired or revoked sign-in. The
 * chat's CLI reconnects the server and says what it is now; only `needs-auth` is a lost sign-in:
 * the chat's bar then lists the server and the Assistant gets its notice. Anything else (a wrong
 * database password, a fetched page's 401, no live CLI) is left alone.
 */
async function confirmMcpSignInLost(sessionId: string, entry: SessionEntry, server: string): Promise<void> {
  let status: string | null = null;
  try {
    const provider = providerRegistry.get(entry.providerId) as { reconnectMcpServer?: (s: string, n: string) => Promise<string | null> } | undefined;
    status = (await provider?.reconnectMcpServer?.(sessionId, server)) ?? null;
  } catch { /* unknown: nothing to tell */ }
  if (status !== "needs-auth" || activeSessions.get(sessionId) !== entry) return;
  if (!(entry.mcpNeedsAuth ??= []).includes(server)) entry.mcpNeedsAuth.push(server);
  broadcast(sessionId, mcpStatusEvent(entry.mcpNeedsAuth));
  const servers = confirmMcpSignInRefusal(entry, server);
  if (servers.length) chatLifecycle.emit("mcp_sign_in_needed", { sessionId, servers, ...cardPlace(entry) });
}

registerMcpSignInSync({
  sessions: () => activeSessions.entries(),
  broadcast: (sessionId, event) => broadcast(sessionId, event),
  reconnect: async (providerId, sessionId, serverName) => {
    const provider = providerRegistry.get(providerId) as { reconnectMcpServer?: (s: string, n: string) => Promise<string | null> } | undefined;
    return provider?.reconnectMcpServer?.(sessionId, serverName) ?? null;
  },
  // Background agents and shells outlive the turn inside the subprocess; a sign-in elsewhere
  // must never be what kills them.
  canDrop: (sessionId) => {
    const entry = activeSessions.get(sessionId);
    if (!entry || entry.isStreamingActive) return false;
    return !hasBackgroundWork(sessionId);
  },
  dropIdle: (sessionId, serverName) => dropIdleSubprocess(
    sessionId,
    "mcp_sign_in",
    `Subprocess released: it could not see the new ${serverName} sign-in, the next turn starts a fresh one`,
  ),
});

const tokenRotationDeps: TokenRotationDeps = {
  liveSubprocesses: () => {
    const provider = providerRegistry.get("claude") as {
      liveSubprocessCredentials?: () => Array<{ sessionId: string; credential: SubprocessCredential }>;
    } | undefined;
    return (provider?.liveSubprocessCredentials?.() ?? []).map(({ sessionId, credential }) => {
      const entry = activeSessions.get(sessionId);
      // The consumer loop outlives each turn, so a live subprocess between turns sits at
      // `idle` with `isStreamingActive` still set. A subprocess with no entry here belongs to
      // something else (a scheduled run) and is never ours to judge idle.
      const busy = !entry || entry.phase !== "idle" || !!entry.pendingApprovalEvent || hasBackgroundWork(sessionId)
        || providerTurnRunning(sessionId, entry);
      // A renewal revokes the token and can wait, so it also holds off while the CLI is still
      // emitting background events: the safety net for work it runs without reporting a task.
      const holdRenewal = !!entry && !busy && backgroundEventRecent(entry);
      return { sessionId, credential, busy, holdRenewal };
    });
  },
  dropIdle: (sessionId) => dropIdleSubprocess(
    sessionId,
    "token_rotated",
    "Subprocess restarted: its account's sign-in token was renewed, the next message resumes on the new one",
  ),
};
registerTokenRotation(tokenRotationDeps);

/**
 * Whether a session is working, for the sweep that stops what a chat left running once it has been
 * idle long enough. Busy is a turn running through any door, an approval waiting, or background
 * work still in the subprocess. An open socket is not activity: a closed tab or a backgrounded phone
 * must not start the countdown on a turn that is still running.
 */
export function leftoverSessionActivity(sessionId: string): { busy: boolean; lastActiveAt?: number } {
  const run = chatService.turnActivity(sessionId);
  const entry = activeSessions.get(sessionId);
  const busy = run.running
    || (!!entry && (entry.phase !== "idle" || !!entry.pendingApprovalEvent || hasBackgroundWork(sessionId) || providerTurnRunning(sessionId, entry)));
  const last = Math.max(run.lastEndedAt ?? 0, entry?.lastTurnEndedAt ?? 0);
  return { busy, lastActiveAt: last || undefined };
}

registerLeftoverSweeper({
  activity: leftoverSessionActivity,
});

/**
 * How many chats a server restart would cut short right now, for the supervisor's memory recycle
 * (`server-activity-file.ts`). Busy as for the leftover sweep, plus anything that has arrived and
 * not been answered yet: a card waiting in line, a message still arriving or queued for a turn.
 */
export function busyChatCount(): number {
  const ids = new Set<string>([...activeSessions.keys(), ...chatService.runningTurnSessions()]);
  let busy = 0;
  for (const sessionId of ids) {
    const entry = activeSessions.get(sessionId);
    const waiting = !!entry && ((entry.approvalQueue?.length ?? 0) > 0 || (entry.messagesArriving ?? 0) > 0 || entry.nextTurnOrigin !== undefined);
    if (waiting || leftoverSessionActivity(sessionId).busy) busy++;
  }
  return busy;
}

/**
 * Sessions with a turn in flight, optionally narrowed to one project.
 *
 * Exists because the frontend only learns a session's phase by connecting to its
 * WebSocket, which requires the chat tab to be mounted. Tabs mount lazily, so a
 * background turn would otherwise show no spinner in the tab strip and no
 * indicator in the document title. Reads the in-memory registry only — no DB.
 */
export function listRunningSessions(
  projectName?: string,
): { sessionId: string; phase: SessionPhase; projectName: string }[] {
  const running: { sessionId: string; phase: SessionPhase; projectName: string }[] = [];
  for (const [sessionId, entry] of activeSessions) {
    if (entry.phase === "idle") continue;
    if (projectName && entry.projectName !== projectName) continue;
    running.push({ sessionId, phase: entry.phase, projectName: entry.projectName ?? "" });
  }
  return running;
}

/** The registry entry for any id the session has been known by. */
function entryOf(sessionId: string): SessionEntry | undefined {
  return activeSessions.get(sessionId) ?? activeSessions.get(resolveMigratedSession(sessionId));
}

/**
 * What the session tools may know of a session open in this process, or null when it is not open:
 * read from the registry only, never from a transcript.
 */
export function collabLiveState(sessionId: string): LiveSessionState | null {
  const entry = entryOf(sessionId);
  if (!entry) return null;
  const pending = entry.pendingApprovalEvent;
  return {
    providerId: entry.providerId,
    ...(entry.projectName ? { projectName: entry.projectName } : {}),
    ...(entry.projectPath ? { projectPath: entry.projectPath } : {}),
    phase: entry.phase,
    ...(entry.permissionMode ? { permissionMode: entry.permissionMode } : {}),
    ...(entry.model ? { model: entry.model } : {}),
    waitingFor: !pending ? null : pending.tool === "AskUserQuestion" ? "question" : "approval",
    ...(pending ? { waitingCard: waitingCardOf(pending) } : {}),
    ...(pending && cardRaisedFor(pending) ? { waitingCardFor: cardRaisedFor(pending)! } : {}),
    ...(entry.lastAnswer ? { lastAnswer: entry.lastAnswer } : {}),
    ...(entry.lastFullAnswer ? { lastFullAnswer: entry.lastFullAnswer } : {}),
    updatedAt: entry.phase !== "idle" ? Date.now() : entry.lastTurnEndedAt ?? entry.turnRequestedAt?.at,
    ...(entry.turnBindings?.length ? { currentTurnId: entry.turnBindings[entry.turnBindings.length - 1]!.turnId } : {}),
  };
}
setCollabIdleProbe((sessionId) => (entryOf(sessionId)?.phase ?? "idle") === "idle");

/** When each pending approval took the session's slot. Keyed by the event, so it goes with it. */
const approvalHeldAt = new WeakMap<object, number>();

export interface SessionLiveState {
  phase: SessionPhase;
  providerId: string;
  projectName?: string;
  pending: { tool: string; requestId: string; since: number } | null;
}

/** Every session this process holds in memory: its phase and what it is waiting on, if anything. */
export function listSessionLiveState(): Map<string, SessionLiveState> {
  const live = new Map<string, SessionLiveState>();
  for (const [sessionId, entry] of activeSessions) {
    const ev = entry.pendingApprovalEvent;
    live.set(sessionId, {
      phase: entry.phase,
      providerId: entry.providerId,
      ...(entry.projectName ? { projectName: entry.projectName } : {}),
      pending: ev ? { tool: ev.tool, requestId: ev.requestId, since: approvalHeldAt.get(ev) ?? Date.now() } : null,
    });
  }
  return live;
}

/**
 * App-wide broadcasts live on the global bus (`/ws/global`), not on chat sockets:
 * chat tabs mount lazily, so a chat socket is not guaranteed to exist. Re-exported
 * here because routes and services already import it from this module.
 */
export { broadcastGlobalEvent } from "./global.ts";

/** Project names already reported as unregistered: a tab reconnects often, and the news is once. */
const reportedUnregisteredProjects = new Set<string>();

/** A chat socket named a project that is not registered, so the session runs with no project path. */
function reportUnregisteredProject(sessionId: string, projectName: string): void {
  const line = `session=${sessionId} project '${projectName}' not registered — running without project path`;
  if (reportedUnregisteredProjects.has(projectName)) {
    log.debug(line);
    return;
  }
  reportedUnregisteredProjects.add(projectName);
  log.warn(line);
}

/** Remove a client from the session, cleaning up its ping interval */
function evictClient(entry: SessionEntry, ws: ChatWsSocket): void {
  clearClientPing(entry, ws);
  entry.clients.delete(ws);
  if (entry.lastSender === ws) entry.lastSender = undefined;
}

/**
 * Hands an AI tool's request to the device that sent the turn's message — the one the user is
 * talking from. When that socket has gone, a non-`strict` call goes to every device showing the
 * chat and the first answer settles it: harmless for opening a tab. A `strict` call goes only to
 * the same tab's new socket if it reconnected, and otherwise nowhere (a locked phone, a closed
 * laptop), because the PPM Assistant's UI operations (switching project, running a command)
 * must never happen on a screen nobody is talking from.
 * Never buffered into `turnEvents`: a device that reconnects later must not act on it again.
 * Returns how many sockets it went to.
 */
export function deliverToChattingDevice(sessionId: string, payload: object, opts: { strict: boolean }): number {
  const entry = activeSessions.get(sessionId);
  if (!entry) return 0;
  const json = JSON.stringify(payload);
  const sendTo = (clients: Iterable<ChatWsSocket>): number => {
    let sent = 0;
    // A socket that shows nothing (the CLI stopping a turn) can neither open a tab nor answer.
    for (const client of [...clients].filter((c) => !c.data.nonViewer)) {
      try { client.send(json); sent++; } catch { evictClient(entry, client); }
    }
    return sent;
  };
  if (entry.lastSender && entry.clients.has(entry.lastSender) && sendTo([entry.lastSender]) > 0) return 1;
  if (!opts.strict) return sendTo(entry.clients);
  // The sender's socket is gone; the same tab reconnected is still the device the user is
  // talking from. One socket only, even if a duplicated tab carries the same id.
  const id = entry.lastSenderClientId;
  for (const client of id ? [...entry.clients] : []) {
    if (client.data.clientId === id && sendTo([client]) > 0) return 1;
  }
  return 0;
}
setTabOpenDelivery((sessionId, request) => deliverToChattingDevice(sessionId, request, { strict: false }), resolveMigratedSession);
setAssistantUiDelivery((sessionId, request) => deliverToChattingDevice(sessionId, request, { strict: true }), resolveMigratedSession);

/** The card as a caller outside the socket layer sees it. */
function liveApprovalCard(ev: PendingApprovalEvent): LiveApprovalCard {
  // A session tool's card gives up after its wait; the deadline goes wherever the card is shown.
  const collab = isPpmApproval(ev) ? collabCardForListeners(ev) : null;
  return {
    requestId: ev.requestId,
    tool: ev.tool,
    input: ev.input,
    ...(ev.summary ? { summary: ev.summary } : {}),
    isQuestion: ev.tool === "AskUserQuestion",
    ...(ev.questions ? { questions: ev.questions } : {}),
    ...(collab?.expiresAt ? { expiresAt: collab.expiresAt } : {}),
    ...(ev.remember ? { remember: ev.remember } : {}),
  };
}

/**
 * A card's request as remembered approvals see it; null for a chat with no project folder, and for
 * the PPM Assistant's own sessions, whose requests are answered one at a time by design.
 */
function rememberRequest(
  entry: SessionEntry, tool: string, input: unknown, sessionId?: string, cardHardLimits?: readonly HardLimitHit[],
): RememberRequest | null {
  if (!entry.projectPath || isAssistantProject(entry.projectName)) return null;
  // A request that hits a Smart hard limit is remembered only as a waiver of exactly those limits:
  // the ones its card showed (the judge may have named one the fixed rules did not), else the
  // fixed rules' own.
  const smart = !cardHardLimits?.length && sessionId
    ? smartDecisionFor(sessionId, entry, tool, input, { boundByExtension: boundPermissionModeFor(sessionId, undefined) !== null })
    : null;
  const hardLimits = cardHardLimits?.length ? [...cardHardLimits]
    : smart?.action === "ask" && smart.hardLimits.length > 0 ? smart.hardLimits : undefined;
  return { tool, input, projectPath: entry.projectPath, projectName: entry.projectName ?? "", ...(hardLimits ? { hardLimits } : {}) };
}

/** A provider's approval request shown as a card, with what PPM worked out for it. */
function offerProviderCard(
  sessionId: string, entry: SessionEntry, ev: Record<string, any>, providerEvent: Record<string, unknown>,
  rawQuestions: unknown, rememberReq: RememberRequest | null, hardLimits: HardLimitHit[] | undefined,
): void {
  // A request the provider withdrew while Smart approvals were still deciding it (the judge) is dead.
  if (entry.withdrawnApprovals?.has(String(ev.requestId))) {
    log.info(`session=${sessionId} no card for ${String(ev.tool).slice(0, 60)}: its request ${ev.requestId} was withdrawn`);
    return;
  }
  const remember = rememberReq ? rememberedApprovals.offerFor(rememberReq) : null;
  // A question card carries its questions normalized, so every surface answers it by id:
  // Codex sends them so (read from its own request); Claude's are read off the tool input.
  const questions = questionsFromWire(rawQuestions)
    ?? (ev.tool === "AskUserQuestion" ? normalizeClaudeQuestions(ev.input) : undefined);
  approvals.offer(sessionId, entry, {
    ...providerEvent, ...(questions ? { questions } : {}), ...(remember ? { remember } : {}), ...(hardLimits ? { hardLimits } : {}),
  } as PendingApprovalEvent);
  armExtensionApprovalDeadline(sessionId, entry, ev.requestId);
}

/**
 * Smart's judge for one in-between call (`smart-judge.service.ts`): an allow answers the provider
 * and marks the tool card "AI-approved"; anything else — ask, a hard limit the judge saw, a failure —
 * shows the card, where a hard limit the judge named may still be waived by a remembered rule.
 * Dropped when the turn that asked is gone by the time the judge answers.
 */
async function judgeThenAnswer(
  sessionId: string, entry: SessionEntry, ev: Record<string, any>, providerEvent: Record<string, unknown>,
  rawQuestions: unknown, rememberReq: RememberRequest | null, looksReadOnly = false,
): Promise<void> {
  const tool = String(ev.tool);
  let judgeStarted = Date.now();
  let judgement: Awaited<ReturnType<typeof import("../../services/smart-approval/smart-judge.service.ts").judgeChatCall>>;
  try {
    const { judgeChatCall } = await import("../../services/smart-approval/smart-judge.service.ts");
    // A person's words when there are any; else the message that started the turn, labelled.
    const request = entry.lastPersonRequest ? { text: entry.lastPersonRequest, from: "the user" } : entry.lastRequest;
    judgeStarted = Date.now();
    judgement = await judgeChatCall({
      call: claudeSmartCall(tool, ev.input), projectPath: entry.projectPath ?? "", projectName: entry.projectName ?? "",
      userRequest: request?.text ?? null, ...(request ? { requestFrom: request.from } : {}),
    });
  } catch (e) {
    judgement = { allow: false, reason: `The judge could not decide (${(e as Error).message}), so you are asked.`, hardLimit: null, failed: true, cached: false };
  }
  if (activeSessions.get(sessionId) !== entry || !entry.isStreamingActive) return;
  // How long the judge took, kept with the verdict: the number that decides whether it helps.
  const judgeMs = Date.now() - judgeStarted;
  log.info(`session=${sessionId} judge answered in ${judgeMs} ms${judgement.cached ? " (cached)" : ""}`);
  traceServerEvent(sessionId, entry.providerId, "smart_judgement", {
    requestId: ev.requestId, tool, allow: judgement.allow, reason: judgement.reason, cached: judgement.cached, ms: judgeMs,
    ...(judgement.allow ? {} : { failed: judgement.failed, hardLimit: judgement.hardLimit }),
  });
  if (judgement.allow) {
    chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, true, undefined, { reason: "smart:judge" });
    noteSmartApproved(sessionId, ev.requestId, tool, "judge", judgement.reason);
    return;
  }
  // A judge that timed out or could not be reached is no reason for a card on a command that only
  // looks like a read (its computed arguments taken as operands): no side effect was ever seen.
  if (judgement.failed && looksReadOnly) {
    chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, true, undefined, { reason: "smart:read_only" });
    noteSmartApproved(sessionId, ev.requestId, tool, "read_only", `it looks read-only and the judge did not answer (${judgement.reason})`);
    return;
  }
  const hardLimits = judgement.hardLimit ? [{ category: judgement.hardLimit, reason: judgement.reason }] : undefined;
  const req = hardLimits && rememberReq ? { ...rememberReq, hardLimits } : rememberReq;
  const waiver = hardLimits && req ? rememberedApprovals.ruleFor(req, entry.turnOrigin) : null;
  if (waiver) {
    chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, true, undefined, { reason: `remembered_rule:${waiver.id}` });
    noteAutoApproved(sessionId, ev.requestId, tool, waiver);
    return;
  }
  log.info(`session=${sessionId} ${tool.slice(0, 60)} judged ask${judgement.failed ? " (judge failed)" : ""}: ${judgement.reason.slice(0, 200)}`);
  offerProviderCard(sessionId, entry, ev, providerEvent, rawQuestions, req, hardLimits);
}

const SHELL_TOOLS = new Set(["Bash", "PowerShell"]);
const isShellTool = (tool: string): boolean => SHELL_TOOLS.has(tool);

/** Who sent a message, in the words Smart's judge reads. */
function requestSender(origin: string | undefined, byPerson: boolean): string {
  if (byPerson) return "the user";
  if (origin === "session") return "another chat that handed this one its work";
  if (origin === "schedule" || origin === "scheduler") return "a schedule";
  if (origin === "assistant") return "the PPM Assistant";
  return origin ? `PPM (${origin})` : "PPM";
}

/**
 * The async half of Smart approvals: a shell command the wider read-only check shows only reads
 * runs (in every mode); else Smart's in-between call goes to the judge and Ask's gets its card.
 */
async function shellCheckThenAnswer(
  sessionId: string, entry: SessionEntry, ev: Record<string, any>, providerEvent: Record<string, unknown>,
  rawQuestions: unknown, rememberReq: RememberRequest | null, judge: boolean,
): Promise<void> {
  const tool = String(ev.tool);
  const { smartShellVerdict } = await import("../../services/smart-approval/smart-shell-readonly.ts");
  const verdict = await smartShellVerdict(claudeSmartCall(tool, ev.input), entry.projectPath);
  if (activeSessions.get(sessionId) !== entry || !entry.isStreamingActive) return;
  // Withdrawn while it was checked (the turn stopped for a new mode): nothing is left to answer.
  if (entry.withdrawnApprovals?.has(String(ev.requestId))) return;
  if (verdict.readOnly) {
    chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, true, undefined, { reason: "smart:read_only" });
    noteSmartApproved(sessionId, ev.requestId, tool, "read_only", verdict.readOnly);
    return;
  }
  if (judge) return judgeThenAnswer(sessionId, entry, ev, providerEvent, rawQuestions, rememberReq, verdict.looksReadOnly);
  offerProviderCard(sessionId, entry, ev, providerEvent, rawQuestions, rememberReq, undefined);
}

/**
 * Smart approvals ran a call without a card (`chat-smart-approval.ts`): logged, and — for a call
 * the judge allowed — one line in the chat, which the tool card shows as its "AI-approved" mark.
 */
function noteSmartApproved(sessionId: string, requestId: string, tool: string, source: SmartApprovalSource, reason: string): void {
  log.info(`session=${sessionId} ${tool.slice(0, 60)} approved by Smart (${source}): ${reason.slice(0, 200)}`);
  if (source !== "judge") return;
  const entry = activeSessions.get(sessionId);
  const toolUseId = entry ? approvedToolUseId(entry, tool) : undefined;
  const event: AutoApprovedEvent = { type: "auto_approved", requestId, tool, source, label: reason, reason, ...(toolUseId ? { toolUseId } : {}) };
  bufferAndBroadcast(sessionId, event);
  // Kept in the trace by the call it belongs to: the transcript has no record of how a call was
  // approved, and a reload or another device reads the marks back from here (`aiApprovedMarks`).
  if (toolUseId && entry) traceServerEvent(sessionId, entry.providerId, "ai_approved", { toolUseId, tool, reason, requestId });
}

/**
 * The tool call an approval was asked for: the newest call of that tool this turn that no mark
 * names yet. A provider streams the call before it asks to run it, which is what makes this safe.
 */
function approvedToolUseId(entry: SessionEntry, tool: string): string | undefined {
  const marked = new Set<string>();
  for (let i = entry.turnEvents.length - 1; i >= 0; i--) {
    const ev = entry.turnEvents[i] as { type?: string; tool?: string; toolUseId?: string; parentToolUseId?: string };
    if (ev?.type === "auto_approved" && ev.toolUseId) marked.add(ev.toolUseId);
    if (ev?.type === "tool_use" && ev.tool === tool && typeof ev.toolUseId === "string" && !marked.has(ev.toolUseId)) return ev.toolUseId;
  }
  return undefined;
}

/** The session's "AI-approved" marks for a greeting; none when the trace cannot be read. */
function aiApprovedMarks(sessionId: string): AiApprovedMark[] {
  try {
    return readAiApprovedMarks(sessionId);
  } catch (e) {
    log.warn(`session=${sessionId} could not read its AI-approved marks: ${(e as Error).message}`);
    return [];
  }
}

/**
 * A rule the user made approved a request without a card: one line in the chat says so (kept for
 * a device that replays the turn), so the user can see what ran and remove the rule.
 */
function noteAutoApproved(sessionId: string, requestId: string, tool: string, rule: ApprovalRuleRow): void {
  log.info(`session=${sessionId} ${tool.slice(0, 60)} approved by remembered rule ${rule.id} (${rule.kind} "${rule.pattern.slice(0, 80)}")`);
  const event: AutoApprovedEvent = { type: "auto_approved", requestId, tool, source: "rule", ruleId: rule.id, label: rule.label };
  bufferAndBroadcast(sessionId, event);
}

/**
 * A person answered a card: an approval counts towards the "remember this?" suggestion, and a
 * press of "approve this kind next time" makes the rule. Never for an AI's answer (`origin`).
 */
function recordPersonAnswer(
  sessionId: string, entry: SessionEntry, tool: string, input: unknown, approved: boolean, remember: boolean | undefined,
  origin: ChatMessageOrigin, cardHardLimits?: readonly HardLimitHit[],
): void {
  const req = rememberRequest(entry, tool, input, sessionId, cardHardLimits);
  if (!req) return;
  try {
    rememberedApprovals.recordAnswer(req, { approved, ...(remember ? { remember } : {}), origin });
  } catch (e) {
    log.warn(`session=${sessionId} could not record the answer for remembered approvals: ${(e as Error).message}`);
  }
}

/** A session tool's card answered over HTTP in PPM's own chat (`routes/session-collab.ts`). */
export function recordCollabCardAnswer(sessionId: string, input: unknown, approved: boolean, remember: boolean): void {
  const resolved = resolveMigratedSession(sessionId);
  const entry = activeSessions.get(resolved);
  if (entry) recordPersonAnswer(resolved, entry, SESSION_COLLAB_APPROVAL, input, approved, remember, "ws");
}

setCollabAutoApprove((sessionId, input) => {
  const entry = activeSessions.get(sessionId);
  const req = entry ? rememberRequest(entry, SESSION_COLLAB_APPROVAL, input) : null;
  const rule = req ? rememberedApprovals.ruleFor(req, entry!.turnOrigin) : null;
  if (!rule) return false;
  noteAutoApproved(sessionId, `remembered-${randomUUID()}`, SESSION_COLLAB_APPROVAL, rule);
  return true;
});

/** Where a chat's cards belong, as card listeners name it. */
function cardPlace(entry: SessionEntry): { projectName: string; providerId: string; projectPath?: string } {
  return { projectName: entry.projectName ?? "", providerId: entry.providerId, ...(entry.projectPath ? { projectPath: entry.projectPath } : {}) };
}

/**
 * Cards left unanswered on a chat's screen for {@link APPROVAL_OVERDUE_MS}: the chat has been
 * stopped on them all that time, so listeners hear it once (the Assistant's card says since when,
 * Telegram rings again). A schedule's turn counts as `scheduled`: nobody is at that chat.
 */
const overdueCards = createApprovalOverdueTimers({
  // An end-to-end test shortens the wait (`PPM_APPROVAL_OVERDUE_MS`); nothing else sets it.
  delayMs: () => (Number(process.env.PPM_APPROVAL_OVERDUE_MS) > 0 ? Number(process.env.PPM_APPROVAL_OVERDUE_MS) : APPROVAL_OVERDUE_MS),
  setTimer: (fn, ms) => setTimeout(fn, ms),
  clearTimer: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
  now: () => Date.now(),
  // Told again at 20 minutes and an hour: the test's shortened first wait keeps only the first.
  repeatsMs: () => (Number(process.env.PPM_APPROVAL_OVERDUE_MS) > 0 ? [] : APPROVAL_OVERDUE_REPEATS_MS),
  fire: (sessionId, requestId, shownAt, round) => {
    const entry = activeSessions.get(sessionId);
    if (!entry || entry.pendingApprovalEvent?.requestId !== requestId) return;
    const scheduled = getSessionTurnOwnerForVault(sessionId) === "schedule";
    log.info(`session=${sessionId} card ${requestId} unanswered for ${Math.round((Date.now() - shownAt) / 1000)}s${scheduled ? " (scheduled turn)" : ""}${round ? ` (reminder ${round + 1})` : ""}`);
    chatLifecycle.emit("approval_overdue", { sessionId, requestId, shownAt, scheduled, round, ...cardPlace(entry) });
  },
});

/** Who is answering a card right now (see answerApprovalCore); undefined when nobody is. */
let resolvingBy: ChatMessageOrigin | undefined;
/**
 * The endpoint request a device's answer is settling right now (see answerApprovalCore). The
 * broker's end callback runs synchronously inside that settle, so this tells an answered request
 * from one that ended by itself (its tool call went away, or its answer window ran out).
 */
let answeringEndpointRequest: string | undefined;

/**
 * Every session's approval cards, provider and Assistant endpoint alike, one shown at a time
 * (see `chat-pending-approval.ts`). A card is a question for the user, not a UI command, so it
 * goes to every device showing the session and is kept for one that connects later.
 */
const approvals: PendingApprovals = createPendingApprovals({
  show: (sessionId, ev) => {
    const entry = activeSessions.get(sessionId);
    if (!entry) return;
    // A session that waits on the user cannot answer anyone: another AI waiting on it hears so now.
    collabTargetWaitingForUser(sessionId, ev);
    // How long the card has stood in front of the user, for the sessions' status (`listSessionLiveState`).
    approvalHeldAt.set(ev, Date.now());
    if (isPpmApproval(ev)) {
      // Not buffered into the turn's replay: the tool call's own card already shows what is
      // asked, and a device that connects later reads the approval from `session_state`. A
      // session tool's card is told to chat listeners whichever chat shows it: the PPM Assistant's
      // "Waiting on you" and Telegram carry it and can answer it. A `db_execute` or vault card is
      // answered over HTTP with a password typed into PPM, nowhere else, so listeners only hear
      // that the chat waits; Telegram gets a notice with no buttons from `db-attention-events.ts`.
      broadcast(sessionId, ev);
      const relayed = collabCardForListeners(ev);
      if (relayed) chatLifecycle.emit("approval_shown", { sessionId, card: relayed, ...cardPlace(entry) });
      else {
        // Only that the chat waits, never what it asks: the Assistant names it and links to the chat.
        const kind = ev.tool === VAULT_CARD_APPROVAL ? "vault" : ev.tool === DB_EXECUTE_APPROVAL ? "db_execute" : null;
        if (kind) chatLifecycle.emit("ppm_only_card_shown", { sessionId, requestId: ev.requestId, kind, ...cardPlace(entry) });
      }
      overdueCards.arm(sessionId, ev.requestId);
      announceApprovalRequest(sessionId, entry, ev, () => activeSessions.get(sessionId)?.pendingApprovalEvent?.requestId === ev.requestId);
      return;
    }
    bufferAndBroadcast(sessionId, ev);
    chatLifecycle.emit("approval_shown", { sessionId, card: liveApprovalCard(ev), ...cardPlace(entry) });
    overdueCards.arm(sessionId, ev.requestId);
    announceApprovalRequest(sessionId, entry, ev, () => activeSessions.get(sessionId)?.pendingApprovalEvent?.requestId === ev.requestId);
    // An endpoint card answers within its own window, counted from now: time spent queued
    // behind another card the user had not answered is not time the user had to answer this one.
    if (isEndpointApproval(ev)) assistantApprovalBroker.shown(ev.requestId);
  },
  announceResolved: (sessionId, requestId, approved, answers) => {
    broadcast(sessionId, { type: "approval_resolved", requestId, approved, answers });
  },
  denyProvider: (sessionId, requestId, reason) => {
    const entry = activeSessions.get(sessionId);
    if (!entry) return;
    chatService.resolveApproval(entry.providerId, sessionId, requestId, false, undefined, { reason: reason.code, origin: "ws" });
    log.info(`session=${sessionId} pending approval ${requestId} refused (${reason.code})`);
  },
  endEndpoint: (requestId, reason) => { assistantApprovalBroker.withdraw(requestId, reason.message); },
  denyPpm: (sessionId, reason) => { ppmApprovals.cancelSession(sessionId, reason.message); },
  queued: (sessionId, ev) => {
    const entry = activeSessions.get(sessionId);
    if (entry) chatLifecycle.emit("approval_queued", { sessionId, card: liveApprovalCard(ev), ...cardPlace(entry) });
  },
  idle: (sessionId, slot) => {
    const waiting = ppmApprovals.pendingEvent(sessionId);
    if (waiting) approvals.offer(sessionId, slot, ppmApprovalEvent(waiting, activeSessions.get(sessionId)));
  },
  ended: (sessionId, ev, reason, how) => {
    overdueCards.cancel(ev.requestId);
    // Every card's end is told, PPM's own included: a listener that named one (the Assistant's
    // "Waiting on you") takes it away. A `db_execute` or vault card's end says only whether it was approved.
    chatLifecycle.emit("approval_resolved", {
      sessionId,
      requestId: ev.requestId,
      approved: how.approved ?? false,
      ...(how.answers != null ? { answers: how.answers } : {}),
      reason: reason.code,
      // Only an answer names who gave it; a card ended by a new turn or a stop was answered by nobody.
      ...(resolvingBy && reason.code === APPROVAL_END.answered.code ? { by: resolvingBy } : {}),
    });
  },
});

setAssistantApprovalDelivery(
  (sessionId, request) => {
    const entry = activeSessions.get(sessionId);
    if (!entry) return 0;
    approvals.offer(sessionId, entry, request);
    return 1;
  },
  // The request ended — answered, timed out or withdrawn — so its card goes, on every device.
  // Only a device's answer is `answered`: a request that ended by itself was answered by nobody,
  // and a listener relaying the card elsewhere must not report it as declined.
  (asked, requestId, approved) => {
    const sessionId = resolveMigratedSession(asked);
    const entry = activeSessions.get(sessionId);
    const reason = answeringEndpointRequest === requestId ? APPROVAL_END.answered : APPROVAL_END.requestEnded;
    if (entry && approvals.clear(sessionId, entry, requestId, reason, { approved })) {
      broadcast(sessionId, { type: "phase_changed", phase: entry.phase });
    }
  },
  resolveMigratedSession,
);

/** One of PPM's own approvals, as the session's approval slot holds it. */
function ppmApprovalEvent(event: { requestId: string; tool: string; input: unknown }, entry?: SessionEntry): PendingApprovalEvent {
  // A session tool's card offers to remember its kind; a database change or a vault unlock never does.
  const req = entry && event.tool === SESSION_COLLAB_APPROVAL ? rememberRequest(entry, event.tool, event.input) : null;
  const remember = req ? rememberedApprovals.offerFor(req) : null;
  return { type: "approval_request", requestId: event.requestId, tool: event.tool, input: event.input, origin: "ppm", ...(remember ? { remember } : {}) };
}

/**
 * PPM's own approvals — a `db_execute` change (`db-approval-broker.ts`) and the session tools'
 * cards (`collab-approval-broker.ts`) — ask the user here. Another card holding the session's
 * one slot keeps it: this one waits in its broker and is shown once the slot is free (the
 * slot's `idle`), rather than taking that card off the user's screen. Answered over HTTP,
 * never over this socket.
 */
function announcePpmApproval(sessionId: string, event: { type: string; requestId: string; tool: string; input: unknown }): boolean {
  const entry = activeSessions.get(sessionId);
  if (!entry) return false;
  // An extension's turn with nobody watching: the broker settles it as unanswerable rather than
  // holding a card for an hour that no device shows.
  if (unattendedExtensionTurn(entry)) return false;
  const shownEvent = ppmApprovalEvent(event, entry);
  const offered = approvals.offer(sessionId, entry, shownEvent);
  // Held in its broker behind another card: the chat waits on it all the same, so a session
  // tool's card is told now as queued (a `db_execute` or vault card says nothing until shown).
  if (offered === "waiting") {
    const relayed = collabCardForListeners(shownEvent);
    if (relayed) chatLifecycle.emit("approval_queued", { sessionId, card: relayed, ...cardPlace(entry) });
  }
  armExtensionApprovalDeadline(sessionId, entry, event.requestId);
  return true;
}

/**
 * One of PPM's own approvals was answered, or given up on: every device drops its card. A session
 * tool's card that nobody answered (timed out, cancelled) comes with a null `answer`. `end` is how
 * the broker settled it; the slot's end reason follows it, so a card nobody answered is never told
 * to listeners as answered, and one that ran out is told as `expired`.
 */
function ppmApprovalResolved(
  sessionId: string, requestId: string, approved: boolean, answer: SessionCollabAnswer | null | undefined, end: PpmCardEnd | undefined,
): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  broadcast(sessionId, { type: "approval_resolved", requestId, approved, answers: answer ? { answer } : null });
  const settled = end ?? (answer === null ? "ended" : "answered");
  const reason = settled === "answered" ? APPROVAL_END.answered : settled === "expired" ? APPROVAL_END.expired : APPROVAL_END.requestEnded;
  approvals.clear(sessionId, entry, requestId, reason, { approved });
  broadcast(sessionId, { type: "phase_changed", phase: entry.phase });
}
/** Hand `db_execute` approvals to this chat; again in a test that swapped in a chat of its own. */
export function registerDbApprovalChat(): void {
  setDbApprovalChat({
    announce: (sessionId, event: DbApprovalEvent) => announcePpmApproval(sessionId, event),
    resolved: (sessionId, requestId, approved, end) => ppmApprovalResolved(sessionId, requestId, approved, undefined, end),
  }, resolveMigratedSession);
}
registerDbApprovalChat();

/** A session tool's card appeared in, or left, a session: the tracking bar follows it app-wide. */
function collabApprovalGlobal(sessionId: string, event: Omit<SessionCollabApprovalEvent, "type" | "projectName" | "sessionId">): void {
  const projectName = activeSessions.get(sessionId)?.projectName ?? "";
  broadcastGlobalEvent({ type: SESSION_COLLAB_APPROVAL_EVENT, projectName, sessionId, ...event } satisfies SessionCollabApprovalEvent);
}
setCollabApprovalChat({
  announce: (sessionId, event: SessionCollabApprovalRequest) => {
    const shown = announcePpmApproval(sessionId, event);
    if (shown) collabApprovalGlobal(sessionId, { requestId: event.requestId, state: "pending", input: event.input });
    return shown;
  },
  resolved: (sessionId, requestId, answer, end) => {
    ppmApprovalResolved(sessionId, requestId, answer === "allow_once" || answer === "allow_session", answer, end);
    collabApprovalGlobal(sessionId, { requestId, state: "resolved", ...(answer ? { answer } : {}) });
  },
}, resolveMigratedSession);

/** The vault's cards ask here like any PPM approval; answered only over HTTP with a password. */
export function registerVaultCardChat(): void {
  setVaultCardChat({
    announce: (sessionId, event: VaultCardEvent) => announcePpmApproval(sessionId, event),
    resolved: (sessionId, requestId, approved, end) => ppmApprovalResolved(sessionId, requestId, approved, undefined, end),
  }, resolveMigratedSession);
  setVaultSessionResolver(resolveMigratedSession);
  setScrubberSessionResolver(resolveMigratedSession);
  setRedactorSessionHooks(resolveMigratedSession, (id) => {
    const entry = activeSessions.get(resolveMigratedSession(id));
    return !!entry && turnRunning(entry);
  });
}
registerVaultCardChat();
// A turn that was handed vault values ends: the provider's history files on disk get them replaced
// (`transcript-redactor.ts`). The running CLI is not touched, so its cache stays.
chatLifecycle.on("turn_ended", (p) => {
  if (!p.turnStillRunning) void transcriptRedactor.turnEnded(p.providerId, p.sessionId);
});

/** What the AI hears when one of PPM's approvals is still waiting as the turn ends. */
const DB_APPROVAL_TURN_OVER = "The turn ended before the user answered, so nothing ran.";

/**
 * Forward an event to connected WS clients for a session (if any).
 * Used by background processes (e.g. Jira debug) that run sessions server-side
 * but want to stream events to any frontend client viewing that session.
 */
export function forwardEventToSession(sessionId: string, event: unknown): void {
  const entry = activeSessions.get(sessionId);
  if (!entry || entry.clients.size === 0) return; // no connected clients, silently drop
  bufferAndBroadcast(sessionId, event);
}

/** Broadcast event to all connected clients for a session */
function broadcast(sessionId: string, event: unknown): void {
  const entry = activeSessions.get(sessionId);
  // Heard by server-side listeners before the no-client drop below: a turn started from
  // Telegram has no browser attached, and its events still have to reach somebody.
  if (entry) chatLifecycle.emit("stream", { sessionId, event });
  if (!entry || entry.clients.size === 0) {
    const evType = (event as any)?.type ?? "unknown";
    if (evType !== "ping" && evType !== "phase_changed") {
      // The normal state of a turn nobody is watching, at the rate of streamed chunks: counted,
      // and said once when the session goes idle (setPhase).
      if (entry) entry.droppedEvents = (entry.droppedEvents ?? 0) + 1;
      else log.debug(`session=${sessionId} broadcast: no session entry, dropping ${evType}`);
    }
    return;
  }
  const json = JSON.stringify(event);
  for (const client of entry.clients) {
    try { client.send(json); } catch { evictClient(entry, client); }
  }
}

/** Buffer event in turnEvents + broadcast to all clients */
export function bufferAndBroadcast(sessionId: string, event: unknown): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  const evType = (event as any)?.type;
  const streamed = evType && BUFFERABLE_TYPES.has(evType)
    ? { ...(event as Record<string, unknown>), streamSeq: ++entry.streamSeq }
    : event;
  if (evType && BUFFERABLE_TYPES.has(evType)) {
    if (entry.turnEvents.length < MAX_TURN_EVENTS) {
      entry.turnEvents.push(streamed);
    }
    // Enrich: embed tool_result onto matching tool_use for reconnect reliability.
    // Reconnecting clients may miss separate tool_result events — this ensures
    // the tool_use event itself carries the result as a fallback.
    if (evType === "tool_result") {
      const toolUseId = (event as any)?.toolUseId;
      if (toolUseId) {
        for (let i = entry.turnEvents.length - 1; i >= 0; i--) {
          const buffered = entry.turnEvents[i] as any;
          if (buffered.type === "tool_use" && buffered.toolUseId === toolUseId) {
            buffered.result = {
              output: (event as any).output, isError: (event as any).isError, exitCode: (event as any).exitCode,
              ...((event as any).autoApproved ? { autoApproved: (event as any).autoApproved } : {}),
            };
            break;
          }
        }
      }
    }
  }
  broadcast(sessionId, streamed);
}

/**
 * Emit a nested-agent child from the provider or disk. Buffered for reconnect replay only
 * while its turn is still in flight and under the nested budget; a background
 * agent that outlives the turn streams its children unbuffered, since the next
 * turn's replay is not the place for them and reload restores them from disk.
 */
function emitNestedChild(sessionId: string, child: unknown): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  const inFlight = entry.isStreamingActive && entry.phase !== "idle";
  if (inFlight && (entry.nestedBuffered ?? 0) < MAX_NESTED_TURN_EVENTS) {
    entry.nestedBuffered = (entry.nestedBuffered ?? 0) + 1;
    bufferAndBroadcast(sessionId, child);
  } else {
    broadcast(sessionId, child);
  }
}

/** How often a session may stat ~/.claude/teams looking for an implicit team. */
const IMPLICIT_TEAM_PROBE_INTERVAL_MS = 3_000;

/** Watch a team's inboxes and announce it to the session's clients. Idempotent. */
async function attachTeamWatcher(sessionId: string, teamName: string): Promise<void> {
  const entry = activeSessions.get(sessionId);
  if (!entry || entry.teamNames.has(teamName)) return;
  entry.teamNames.add(teamName);
  const { startTeamInboxWatcher } = await import("./team-inbox-watcher.ts");
  const watcher = await startTeamInboxWatcher(teamName, {
    onInboxUpdate: (tn, agent, msgs) => broadcast(sessionId, {
      type: "team_inbox", teamName: tn, agent, messages: msgs,
    }),
    onConfigUpdate: (tn, config) => broadcast(sessionId, {
      type: "team_updated", teamName: tn, team: config,
    }),
  });
  // The session may have been torn down while the watcher was starting.
  const live = activeSessions.get(sessionId);
  if (!live) { watcher.cleanup(); return; }
  live.teamWatchers.set(teamName, watcher);
  bufferAndBroadcast(sessionId, { type: "team_detected", teamName });
  log.info(`session=${sessionId} team detected: ${teamName}`);
}

/** Attach to the team Claude Code creates implicitly for this session.
 *  Current releases no longer expose a TeamCreate tool — a team materialises as
 *  ~/.claude/teams/<sessionId>/inboxes/ with no tool call to hook and no
 *  config.json, so the directory itself is the only reliable signal. */
async function detectImplicitTeam(sessionId: string): Promise<void> {
  const entry = activeSessions.get(sessionId);
  if (!entry || entry.teamNames.has(sessionId)) return;
  const now = Date.now();
  if (entry.lastImplicitTeamProbe && now - entry.lastImplicitTeamProbe < IMPLICIT_TEAM_PROBE_INTERVAL_MS) return;
  entry.lastImplicitTeamProbe = now;
  try {
    const { teamExists } = await import("./team-inbox-watcher.ts");
    if (await teamExists(sessionId)) await attachTeamWatcher(sessionId, sessionId);
  } catch { /* teams dir unreadable — nothing to attach */ }
}

/** Transition session phase — guards same-phase, broadcasts phase_changed */
/**
 * Rewrite a typed `/skill` to the sigil the session's provider recognises, in
 * place on the parsed message.
 *
 * Only providers that own a skill runtime (`listSkills`) are affected, so a
 * Claude session is left alone entirely. PPM's own built-ins are checked first
 * and never rewritten: `/clear` and `/version` are handled by PPM regardless of
 * which provider the tab is on, and must keep their slash to be intercepted.
 */
async function rewriteProviderSkillSigil(
  parsed: { content: string },
  providerId: string,
  sessionId: string,
): Promise<void> {
  const content = parsed.content.trimStart();
  if (!content.startsWith("/")) return;
  if (providerId === "antigravity") return;
  const provider = providerRegistry.get(providerId);
  if (!provider?.listSkills) return;

  const { isPpmHandled } = await import("../../services/slash-discovery/index.ts");
  const name = content.match(/^\/(\S+)/)?.[1];
  if (!name || isPpmHandled(name)) return;

  try {
    const { applySkillSigil } = await import("../../services/slash-discovery/provider-skill-sigil.ts");
    const skills = await provider.listSkills(sessionId);
    const rewritten = applySkillSigil(content, new Set(skills.map((s) => s.name)), "$");
    if (rewritten !== content) parsed.content = rewritten;
  } catch (e) {
    // Listing failed (app-server down, account not logged in). Send what the
    // user typed rather than dropping their message.
    log.warn(`session=${sessionId} provider=${providerId} skill list failed, sent unrewritten: ${(e as Error).message}`);
  }
}

function setPhase(sessionId: string, phase: SessionPhase, elapsed?: number): void {
  const entry = activeSessions.get(sessionId);
  if (!entry || entry.phase === phase) return;
  if (phase === "idle") entry.runningSince = undefined;
  else if (entry.phase === "idle" || entry.runningSince === undefined) entry.runningSince = Date.now();
  entry.phase = phase;
  broadcast(sessionId, { type: "phase_changed", phase, ...(elapsed != null ? { elapsed } : {}) });
  // Also announce app-wide: the tab strip and title indicator must reflect a
  // running session whose chat tab is not mounted, and — more importantly — must
  // stop indicating once it goes idle. Volume is a handful of events per turn.
  broadcastGlobalEvent({ type: "session:phase_changed", sessionId, phase, projectName: entry.projectName ?? "" });
  const dropped = phase === "idle" ? entry.droppedEvents : undefined;
  if (dropped) entry.droppedEvents = 0;
  log.debug(`session=${sessionId} phase → ${phase}${dropped ? ` (${dropped} events dropped: no clients)` : ""}`);
}

/** Send buffered turn events to a single client (reconnect sync) */
function sendTurnEvents(sessionId: string, ws: ChatWsSocket): void {
  const entry = activeSessions.get(sessionId);
  if (!entry || entry.turnEvents.length === 0) return;
  const lastBufferedSeq = (entry.turnEvents[entry.turnEvents.length - 1] as { streamSeq?: number } | undefined)?.streamSeq ?? 0;
  const truncated = lastBufferedSeq < entry.streamSeq;
  try {
    ws.send(JSON.stringify({
      type: "turn_events",
      events: entry.turnEvents,
      userMessage: entry.currentUserMessage ?? null,
      ...(entry.currentClientMessageId ? { clientMessageId: entry.currentClientMessageId } : {}),
      // This is an authoritative full snapshot, not a delta. `truncated` tells
      // the client it must wait for the normal idle history reload to recover
      // frames beyond the bounded replay buffer.
      streamSeq: entry.streamSeq,
      ...(truncated ? { truncated: true } : {}),
    }));
  } catch (e) {
    log.warn(`session=${sessionId} sendTurnEvents failed: ${(e as Error).message}`);
  }
}

/** Set up per-client application-level ping */
function setupClientPing(entry: SessionEntry, ws: ChatWsSocket): void {
  const interval = setInterval(() => {
    try { ws.send(JSON.stringify({ type: "ping", streamSeq: entry.streamSeq })); } catch { /* ws may be closed */ }
  }, PING_INTERVAL_MS);
  entry.pingIntervals.set(ws, interval);
}

/** Clear per-client ping */
function clearClientPing(entry: SessionEntry, ws: ChatWsSocket): void {
  const interval = entry.pingIntervals.get(ws);
  if (interval) {
    clearInterval(interval);
    entry.pingIntervals.delete(ws);
  }
}

/** Start cleanup timer — only for idle sessions. Active (streaming) sessions are never cleaned up; they run until done. */
export function startCleanupTimer(sessionId: string): void {
  const entry = activeSessions.get(sessionId);
  if (!entry) return;
  // Never clean up a session that is still streaming — it will self-cleanup in the consumer's finally block
  if (entry.isStreamingActive) return;
  if (entry.cleanupTimer) clearTimeout(entry.cleanupTimer);
  entry.cleanupTimer = setTimeout(() => {
    // Double-check: don't kill if streaming started while timer was pending
    if (entry.isStreamingActive) return;
    // A pending release means the subprocess is still worth holding, and dropping the entry
    // takes it with us. Come back after that timer rather than stretching this one.
    if (entry.cacheReleaseTimer) {
      entry.cleanupTimer = undefined;
      startCleanupTimer(sessionId);
      return;
    }
    log.info(`session=${sessionId} cleanup: idle with no FE for ${CLEANUP_TIMEOUT_MS / 1000}s`);
    // Backstop for the subprocess: scheduleSubprocessRelease normally gets there first,
    // timed off the last turn rather than off this disconnect. It bails when a turn was in
    // flight, so the session entry going away is the last chance to free the process.
    const provider = providerRegistry.get(entry.providerId);
    if (!supersededByLiveEntry(sessionId) && provider?.hasStreamingSession?.(sessionId)) {
      chatService.abortQuery(entry.providerId, sessionId, "idle_timeout", "ws");
    }
    if (entry.cacheReleaseTimer) {
      clearTimeout(entry.cacheReleaseTimer);
      entry.cacheReleaseTimer = undefined;
    }
    for (const interval of entry.pingIntervals.values()) clearInterval(interval);
    entry.pingIntervals.clear();
    for (const w of entry.teamWatchers.values()) w.cleanup();
    entry.teamWatchers.clear();
    backgroundShellRegistry.clearSession(sessionId);
    // A card still here (an endpoint request a background agent made after its turn) could never
    // be shown again: a device reopening the chat gets a fresh entry. End it, so its tool answers
    // "not run" instead of waiting until a restart, and listeners holding the card drop it.
    approvals.clearAll(sessionId, entry, APPROVAL_END.sessionClosed);
    activeSessions.delete(sessionId);
  }, CLEANUP_TIMEOUT_MS);
}

/** Tells server-side listeners a turn is over; the chat is idle by the time this runs. */
function emitTurnEnded(
  sessionId: string,
  entry: SessionEntry,
  outcome: "done" | "stopped" | "failed",
  detail: { finalText?: string; stop?: TurnStop; error?: string },
  how: { turnStillRunning?: boolean } = {},
): void {
  if (how.turnStillRunning) {
    // A PPM builtin answered inside a running turn: listeners hear it, the running turn is untouched.
    chatLifecycle.emit("turn_ended", {
      sessionId, outcome, ...detail, turnStillRunning: true, projectName: entry.projectName ?? "", providerId: entry.providerId,
    });
    return;
  }
  const cancelledBy = entry.cancelledBy;
  entry.cancelledBy = undefined;
  // What was armed for this turn (an extension's budget, its approval deadlines) ends with it.
  endTurn(sessionId, entry);
  chatLifecycle.emit("turn_ended", {
    sessionId, outcome, ...detail, ...(cancelledBy ? { cancelledBy } : {}),
    projectName: entry.projectName ?? "", providerId: entry.providerId,
  });
  // A message queued behind the turn that ended opens the next one, as its sender's.
  turnOriginAfterTurn(entry);
  // An extension's message was that one: its caller, push and budget apply from now.
  const queued = entry.queuedExtensionTurn;
  entry.queuedExtensionTurn = undefined;
  if (queued && entry.turnOrigin === "extension") beginExtensionTurn(entry, queued);
}

/**
 * What a PPM Assistant turn carries besides the message, for `chatService` to render into the
 * turn's shared context: the sending device's screen, the channel typed on, a watch report.
 */
interface TurnContext {
  uiSummary?: UiSummary;
  channel?: "telegram";
  watchEvents?: WatchEventNotice[];
  wakeNews?: WakeNewsNotice[];
}

/** Which turn a sent message opened (`turn_started`). */
export interface TurnBinding {
  turnId: string;
  clientMessageId?: string;
}

/** How many `turn_started` bindings a session keeps for late joiners. */
const MAX_TURN_BINDINGS = 50;

function rememberTurnBinding(entry: SessionEntry, ev: { turnId?: unknown; clientMessageId?: unknown }): void {
  if (typeof ev.turnId !== "string") return;
  const binding: TurnBinding = { turnId: ev.turnId, ...(typeof ev.clientMessageId === "string" ? { clientMessageId: ev.clientMessageId } : {}) };
  const list = (entry.turnBindings ??= []);
  list.push(binding);
  if (binding.clientMessageId) (entry.turnClientIds ??= []).push(binding.clientMessageId);
  if (list.length > MAX_TURN_BINDINGS) list.splice(0, list.length - MAX_TURN_BINDINGS);
  for (const listener of turnBindingListeners) {
    try { listener(binding); } catch (e) { log.warn(`turn binding listener failed: ${(e as Error).message}`); }
  }
}

const turnBindingListeners = new Set<(binding: TurnBinding) => void>();

/** Hears every `turn_started` a session's consumer sees, with the client id it was sent under. */
export function onTurnBinding(listener: (binding: TurnBinding) => void): () => void {
  turnBindingListeners.add(listener);
  return () => { turnBindingListeners.delete(listener); };
}

/** A turn is in flight through any door: a running provider run, or a socket that is not idle. */
setTurnRunningProbe((sessionId) => chatService.turnActivity(sessionId).running
  || (activeSessions.get(sessionId)?.phase ?? "idle") !== "idle");

/**
 * Whether a socket's messages are a person's: a browser tab showing the chat. A socket a server
 * door opened carries an `origin` (a script schedule's `ctx.ai.chat` is `scheduler`), and a
 * non-viewer socket is a background reader — the same test `remember` on an approval uses.
 */
const byPersonOnSocket = (ws: ChatWsSocket): boolean => !ws.data.origin && !ws.data.nonViewer;

/**
 * Whether a message would open the chat: it has no mode of its own yet (none stored under any id it
 * had) and no subprocess has run for it. Only then may a server door's socket give it a mode.
 */
function opensChat(sessionId: string, entry: SessionEntry): boolean {
  if (entry.liveMode !== undefined || entry.isStreamingActive) return false;
  try {
    return !getStoredPermissionModeAnyAlias(sessionId);
  } catch {
    return false;
  }
}

/** What the model reads after a turn was stopped to put a new mode in force. */
export function modeChangeContinueMessage(mode: string): string {
  const label = isChatPermissionMode(mode) ? CHAT_MODE_LABELS[mode] : mode;
  return `Continue where you left off. PPM stopped the turn to switch this chat to ${label}, and every step from `
    + "here runs in the new mode. It stopped once no command it knew of was running, but if your last step's result "
    + "is missing or looks cut short, check it before relying on it.";
}

/**
 * The turn a stopped-for-a-new-mode chat goes on with (`mode_continue`), origin `mode_change`:
 * PPM's message, drawn on every device once the provider has it, never answering a card. Not sent
 * when a message is already on its way in or queued behind the stopped turn: that one continues
 * the chat, and in the new mode.
 */
async function continueAfterModeChange(sessionId: string, mode: string): Promise<void> {
  const entry = activeSessions.get(sessionId);
  if (!entry || !mode) return;
  if (entry.phase !== "idle" || (entry.messagesArriving ?? 0) > 0 || entry.nextTurnOrigin !== undefined) {
    log.info(`session=${sessionId} mode ${mode}: a message already continues the chat, no continue sent`);
    return;
  }
  const result = await withSessionLock(sessionId, async () => entry.phase !== "idle" ? null
    : submitToSession(sessionId, entry, modeChangeContinueMessage(mode), {
      origin: "mode_change",
      priority: "next",
      receivedAt: Date.now(),
      supersedePendingApproval: false,
      echoOnHandOff: true,
      permissionMode: mode,
    }));
  if (result && !result.ok) log.error(`session=${sessionId} continue after the mode change failed: ${result.error}`);
}

/**
 * A turn the provider asked for (`provider_continue`), sent the way another session's message is:
 * every device draws it once the provider has it, and it never answers a pending approval.
 */
async function continueFromProvider(sessionId: string, content: string): Promise<void> {
  const entry = activeSessions.get(sessionId);
  if (!entry || entry.phase !== "idle" || !content) return;
  const result = await withSessionLock(sessionId, async () => entry.phase !== "idle" ? null
    : submitToSession(sessionId, entry, content, {
      origin: "provider",
      priority: "next",
      receivedAt: Date.now(),
      supersedePendingApproval: false,
      echoOnHandOff: true,
    }));
  if (result && !result.ok) log.error(`session=${sessionId} provider continuation failed: ${result.error}`);
}

/**
 * Persistent event consumer — runs for the entire session lifetime.
 * First message creates the query; follow-ups push into the provider's
 * message channel. Events from ALL turns flow through this single loop.
 */
async function startSessionConsumer(sessionId: string, providerId: string, content: string, permissionMode?: string, images?: Array<{ data: string; mediaType: string }>, model?: string, imagePaths?: string[], clientMessageId?: string, origin: TraceOrigin = "ws", turnContext: TurnContext = {}): Promise<void> {
  const { uiSummary, channel, watchEvents, wakeNews } = turnContext;
  const entry = activeSessions.get(sessionId);
  if (!entry) {
    log.error(`session=${sessionId} startSessionConsumer: no entry — aborting`);
    return;
  }
  log.debug(`session=${sessionId} startSessionConsumer started (clients=${entry.clients.size})`);

  entry.isStreamingActive = true;
  // Both providers fix the mode for the life of the subprocess this starts; a follow-up pushed
  // into it runs in this mode whatever it asked for.
  entry.liveMode = effectivePermissionMode(sessionId, providerId, permissionMode);
  entry.pendingLiveMode = undefined;
  entry.withdrawnApprovals = undefined;
  ppmApprovals.cancelSession(sessionId, DB_APPROVAL_TURN_OVER);
  approvals.clearAll(sessionId, entry, APPROVAL_END.turnStarted);
  entry.turnEvents = [];
  entry.nestedBuffered = 0;
  entry.finalText = undefined;
  entry.answerText = undefined;
  entry.turnClientIds = [];
  entry.lastError = undefined;
  setPhase(sessionId, "connecting");

  let heartbeat: ReturnType<typeof setInterval> | undefined;
  let lastContextWindowPct: number | undefined;
  /** The throw that ended the loop mid-turn, announced as a failed turn once the chat is idle. */
  let failure: { error: string; stop?: TurnStop } | undefined;

  try {
    log.debug(`session=${sessionId} sending message to provider=${providerId}`);

    let eventCount = 0;
    let firstEventReceived = false;
    let startTime = Date.now();

    // Heartbeat: while waiting for first response, send elapsed time every 5s
    const CONNECTION_TIMEOUT_S = 120;
    heartbeat = setInterval(() => {
      if (firstEventReceived) {
        clearInterval(heartbeat);
        return;
      }
      const elapsed = Math.round((Date.now() - startTime) / 1000);
      if (elapsed >= CONNECTION_TIMEOUT_S) {
        clearInterval(heartbeat);
        log.error(`session=${sessionId} SDK connection timeout after ${elapsed}s — subprocess may have failed to start`);
        const projectPath = entry?.projectPath ?? "";
        if (providerId === "claude") {
          const isWSL = projectPath.startsWith("/home/") || projectPath.startsWith("/mnt/");
          const wslHint = isWSL
            ? "\n\nWSL detected — this is likely a network issue. Try from your WSL terminal:\n  curl -s https://api.anthropic.com\nIf that fails, check WSL DNS settings (/etc/resolv.conf) or proxy configuration."
            : "";
          const debugCmd = projectPath ? `cd ${projectPath} && claude -p "hi"` : `claude -p "hi"`;
          bufferAndBroadcast(sessionId, {
            type: "error",
            message: `Claude SDK timed out after ${elapsed}s for project "${projectPath || "(no project)"}".${wslHint}\n\nDebug steps:\n1. Run: \`${debugCmd}\` — if it also hangs, the issue is your Claude CLI environment\n2. Check env vars: \`echo $ANTHROPIC_API_KEY $ANTHROPIC_BASE_URL\` — stale/invalid keys cause silent hang\n3. Try with env cleared: \`ANTHROPIC_API_KEY="" ANTHROPIC_BASE_URL="" ${debugCmd}\`\n4. Check hooks/MCP: \`cat ${projectPath}/.claude/settings.local.json\`\n5. Refresh auth: \`claude login\``,
          });
        } else {
          bufferAndBroadcast(sessionId, {
            type: "error",
            message: `Provider "${providerId}" timed out after ${elapsed}s for project "${projectPath || "(no project)"}" — the subprocess may have failed to start. Check that the provider's CLI is installed and authenticated, then retry.`,
          });
        }
        return;
      }
      broadcast(sessionId, { type: "phase_changed", phase: "connecting", elapsed });
    }, 5_000);

    // Per-session effort/thinking overrides (sticky, read fresh each turn). Null = inherit
    // provider config: omit so the provider falls back. thinking 0 = explicit OFF (overrides config).
    const effortOverride = getSessionEffort(sessionId) ?? undefined;
    const thinkingBudget = getSessionThinking(sessionId);
    for await (const event of chatService.sendMessage(providerId, sessionId, content, { permissionMode, images, ...(imagePaths?.length && { imagePaths }), ...(model && { model }), ...(effortOverride && { effort: effortOverride }), ...(thinkingBudget != null && { thinkingBudget }), ...(clientMessageId && { clientMessageId }), ...(uiSummary && { uiSummary }), ...(channel && { channel }), ...(watchEvents?.length && { watchEvents }), ...(wakeNews?.length && { wakeNews }), origin })) {
      eventCount++;
      const ev = event as any;
      const evType = ev.type ?? "unknown";
      /** How this event ended the turn, when it is the turn's `done`; announced once the chat is idle. */
      let turnEnd: { stop: TurnStop | null; finalText?: string } | undefined;

      // Claude's own next-message suggestion (opt-in) arrives after the turn's `done`: it is not
      // turn content, and only the suggestion service decides whether anyone sees it.
      if (evType === "prompt_suggestion") {
        nextMessageSuggestions()?.nativeSuggestion(sessionId, String(ev.text ?? ""));
        continue;
      }

      // A call (the chat's or a subagent's) refused for want of an MCP sign-in: the only time PPM says so.
      if (evType === "tool_use" || evType === "tool_result") {
        const { refused, suspect } = mcpBlockedServers(entry, ev);
        if (refused.length) chatLifecycle.emit("mcp_sign_in_needed", { sessionId, servers: refused, ...cardPlace(entry) });
        // Words that only look like a lost sign-in: the chat's CLI says whether it really is one.
        for (const server of suspect) void confirmMcpSignInLost(sessionId, entry, server);
      }

      // Child streams can outlive the root turn. Their content and terminal
      // events belong to the Agent card, never to the root turn's lifecycle.
      if (ev.parentToolUseId) {
        noteBackgroundEvent(entry);
        emitNestedChild(sessionId, event);
        continue;
      }
      // Codex's synthetic Agent card result has no parentToolUseId. A late
      // completion still updates connected cards, but cannot start a root turn
      // or create replay that would replace the completed assistant history.
      if (evType === "tool_result" && ev.toolUseId?.startsWith("subagent-") && entry.phase === "idle") {
        broadcast(sessionId, event);
        continue;
      }
      // A provider asking for a turn of its own: a follow-up like one the user sends, shown as
      // their message. Ignored while a turn runs, which reaches the provider anyway.
      if (evType === "provider_continue") {
        if (entry.phase === "idle") void continueFromProvider(sessionId, String(ev.content ?? ""));
        continue;
      }
      // The provider declined a card itself (the turn stopped for a new mode before the call ran):
      // the card leaves every device and the slot, so the next turn's card is not queued behind it.
      if (evType === "approval_withdrawn") {
        const requestId = String((ev as { requestId?: unknown }).requestId ?? "");
        // Remembered too: Smart approvals may still be deciding this request, and must not show it.
        if (requestId) (entry.withdrawnApprovals ??= new Set()).add(requestId);
        if (requestId && approvals.clear(sessionId, entry, requestId, APPROVAL_END.modeChanged, { announce: true })) {
          broadcast(sessionId, { type: "phase_changed", phase: entry.phase });
        }
        continue;
      }
      // The turn that kept the old policy is over: what Smart approvals read is the new mode now.
      if (evType === "mode_applied") {
        const applied = String((ev as { mode?: unknown }).mode ?? "");
        if (entry.liveMode !== undefined && applied) entry.liveMode = applied;
        if (entry.pendingLiveMode === applied) entry.pendingLiveMode = undefined;
        continue;
      }
      // The provider stopped the turn at a safe point for a new mode: the chat goes on in it.
      if (evType === "mode_continue") {
        void continueAfterModeChange(sessionId, String((ev as { mode?: unknown }).mode ?? ""));
        continue;
      }

      // System events → transition connecting → thinking, forward compact events
      if (evType === "system") {
        const sub = (ev as any).subtype;
        if (sub === "init") {
          if (Array.isArray(ev.mcpServers)) {
            entry.mcpNeedsAuth = needsAuthServerNames(ev.mcpServers);
            broadcast(sessionId, mcpStatusEvent(entry.mcpNeedsAuth));
            // No notice here: a server needing a sign-in is the bar's to show until a call to it is
            // refused (`mcpBlockedServers`). Signing in never waits on the user.
            entry.mcpConnected = connectedServerNames(ev.mcpServers);
          }
          // Not awaited: the turn goes on while the CLI answers.
          void refreshEffortStatus({
            sessionId,
            session: entry,
            provider: providerRegistry.get(entry.providerId),
            isCurrent: () => activeSessions.get(sessionId) === entry,
            broadcast: (event) => broadcast(sessionId, event),
            log: (line) => log.info(`session=${sessionId} ${line}`),
          });
        } else if (sub === "compacting") {
          entry.compactStatus = "compacting";
          log.debug(`session=${sessionId} compact_status=compacting (persisted on entry)`);
          broadcast(sessionId, { type: "compact_status", status: "compacting" });
        } else if (sub === "compact_done") {
          entry.compactStatus = null;
          log.debug(`session=${sessionId} compact_status=done (via compact_boundary)`);
          broadcast(sessionId, { type: "compact_status", status: "done" });
        } else if (sub === "task_progress") {
          // One per step of a running task, still arriving after the turn that started it ended.
          // Not a timer: a task blocked on one long command sends none, which the task tracking covers.
          noteBackgroundEvent(entry);
        } else if (sub === "task_started" || sub === "task_updated" || sub === "task_notification") {
          // Background command (local_bash) lifecycle. shellId === SDK task_id.
          const taskId = (ev as any).taskId as string | undefined;
          const taskStatus = (ev as any).taskStatus as string | undefined;
          const taskToolUseId = (ev as any).taskToolUseId as string | undefined;
          const outputFile = (ev as any).outputFile as string | undefined;
          // What the subprocess counts as running. An agent woken again by SendMessage appears
          // only here: its tool result is not the launch ack, and its task id already ended once.
          if (noteTaskEvent(entry, sub, taskId, taskStatus)) {
            const ended = !entry.runningTaskIds?.has(taskId!);
            bgShellLog.info(`session=${sessionId} task ${taskId} ${ended ? `ended (${taskStatus})` : "running"} tasksRunning=${entry.runningTaskIds?.size ?? 0}`);
            // Its notification goes to the CLI, which should open a turn to answer it: a turn that
            // never comes is told to the chat's manager (`child-chat-alerts.ts`).
            if (ended && chatLifecycle.has("woken")) {
              const command = backgroundShellRegistry.get(sessionId, taskId!)?.command?.replace(/\s+/g, " ").trim().slice(0, 80);
              chatLifecycle.emit("woken", {
                sessionId, kind: "background",
                detail: `its background task ${command ? `\`${command}\`` : taskId} ended (${taskStatus})`,
                projectName: entry.projectName ?? "", providerId: entry.providerId,
              });
            }
          }
          // A backgrounded Agent reports its outcome only here — its tool_result was a
          // launch ack the card must not read as "finished". Forward the terminal state so
          // the card can settle. Harmless for background bash tasks: no card matches them.
          if (sub === "task_notification" && taskToolUseId && isTerminalAgentStatus(taskStatus)) {
            broadcast(sessionId, { type: "subagent_status", toolUseId: taskToolUseId, status: taskStatus });
            // The agent is done, so its nested workers are too — release the tail.
            nestedSubagentSpy.stopSpy(taskToolUseId);
            entry.backgroundToolUseIds?.delete(taskToolUseId);
          }
          if (taskId) {
            // Ensure the shell is registered even if the spy missed the file (fallback).
            if (!backgroundShellRegistry.get(sessionId, taskId) && outputFile) {
              backgroundShellRegistry.register(sessionId, {
                shellId: taskId,
                command: backgroundShellRegistry.get(sessionId, taskId)?.command ?? "",
                outputPath: outputFile,
                toolUseId: taskToolUseId ?? "",
              });
            }
            const done = taskStatus === "completed" || taskStatus === "failed" || taskStatus === "stopped" || taskStatus === "killed";
            if (done && backgroundShellRegistry.setStatus(sessionId, taskId, "stopped")) {
              const sh = backgroundShellRegistry.get(sessionId, taskId);
              if (sh?.toolUseId) { bashOutputSpy.stopSpy(sh.toolUseId); entry.backgroundToolUseIds?.delete(sh.toolUseId); }
              bgShellLog.info(`session=${sessionId} task ${taskId} -> stopped (${taskStatus})`);
              broadcastBackgroundRegistry(sessionId);
            } else {
              broadcastBackgroundRegistry(sessionId);
            }
          }
        }
        // Promote connecting → thinking only while a turn is actually in flight.
        // The provider subprocess outlives a turn and keeps emitting system events
        // between turns (`commands_changed` when skills/commands change on disk,
        // status pings, ...). Every turn leaves `idle` before its first event
        // arrives, so an idle phase here means no turn is running — promoting it
        // would strand the session non-idle forever: no `done` follows to reset it,
        // and the FE spinner (tab strip + `/sessions/running` seed) never clears.
        if (!firstEventReceived && entry.phase !== "idle") {
          if (heartbeat) clearInterval(heartbeat);
          setPhase(sessionId, "thinking");
        }
        continue;
      }

      // First content event — stop heartbeat, transition phase
      // status_update is PPM's pre-flight account selection — not actual SDK content
      // `turn_started` arrives before the model has said anything: the turn has an id, not content.
      const isMetadataEvent = evType === "account_info" || evType === "account_retry" || evType === "streaming_status" || evType === "status_update" || evType === "turn_started" || evType === "session_migrated" || evType === "session_recovered";
      if (!firstEventReceived && !isMetadataEvent) {
        firstEventReceived = true;
        const requested = entry.turnRequestedAt;
        entry.turnRequestedAt = undefined;
        // A turn nobody sent over this socket (scheduler, remote trigger) has no receipt time.
        const waitMs = Date.now() - (requested?.at ?? startTime);
        const path = requested ? (requested.cold ? "cold" : "warm") : "unsent";
        log.info(`session=${sessionId} first SDK event after ${waitMs}ms: type=${evType} path=${path}`);
        if (heartbeat) clearInterval(heartbeat);
        const newPhase = evType === "thinking" ? "thinking" : "streaming";
        setPhase(sessionId, newPhase);
      }

      // Dynamic phase transitions between thinking/streaming
      if (firstEventReceived) {
        if (evType === "text" && entry.phase === "thinking") setPhase(sessionId, "streaming");
        if (evType === "thinking" && entry.phase === "streaming") setPhase(sessionId, "thinking");
      }

      // A top-level tool call starts a new block, so only the text after the last one is the answer.
      if (!ev.parentToolUseId) {
        if (evType === "text" && typeof ev.content === "string") {
          const text: string = (entry.finalText ?? "") + ev.content;
          entry.finalText = text.length > FINAL_TEXT_KEEP ? text.slice(0, FINAL_TEXT_KEEP) : text;
          const whole: string = (entry.answerText ?? "") + ev.content;
          entry.answerText = whole.length > ANSWER_TEXT_KEEP ? whole.slice(0, ANSWER_TEXT_KEEP) : whole;
        } else if (evType === "tool_use") {
          entry.finalText = undefined;
          entry.answerText = undefined;
        }
      }

      if (evType === "tool_use") {
        // Track TeamCreate calls for team detection
        if (ev.tool === "TeamCreate") {
          entry.pendingTeamCreate = ev.toolUseId;
          log.info(`session=${sessionId} TeamCreate tool_use detected, toolUseId=${ev.toolUseId}`);
        }
        // A session-level Agent card: the SDK streams its agent's own steps, but
        // nothing from agents that agent spawns in turn. Tail those nested
        // transcripts from disk so the card keeps moving instead of freezing on
        // the step that forked them. Claude-SDK-only — the layout is the CLI's.
        if (providerId === "claude" && (ev.tool === "Agent" || ev.tool === "Task") && ev.toolUseId && !ev.parentToolUseId) {
          const sessionDir = resolveSessionDir(sessionId, entry.projectPath);
          if (sessionDir) {
            nestedSubagentSpy.startSpy(sessionId, ev.toolUseId, sessionDir, (events) => {
              for (const child of events) emitNestedChild(sessionId, child);
            });
          }
        }
        // Start output spy for real-time streaming (Bash on Linux/macOS, PowerShell on Windows).
        // Claude-SDK-only: it tails the SDK's per-tool output file. Other providers
        // (codex/cursor) run commands in their own subprocess with no such file.
        if (providerId === "claude" && (ev.tool === "Bash" || ev.tool === "PowerShell") && ev.toolUseId) {
          const command = typeof ev.input === "object" && ev.input
            ? String((ev.input as any).command ?? "")
            : "";
          const isBackground = typeof ev.input === "object" && ev.input
            ? (ev.input as any).run_in_background === true
            : false;
          const toolUseId = ev.toolUseId;
          if (command) {
            if (isBackground) {
              (entry.backgroundToolUseIds ??= new Set()).add(toolUseId);
              bgShellLog.debug(`session=${sessionId} background command started toolUseId=${toolUseId}`);
            }
            bashOutputSpy.startSpy(toolUseId, command, sessionId, (output) => {
              broadcast(sessionId, {
                type: "bash_output",
                toolUseId: output.toolUseId,
                content: output.newContent,
                lineCount: output.totalLineCount,
              });
            }, entry.projectPath ?? "", isBackground ? (filePath) => {
              // Resolved .output path → register the background shell (shellId = basename w/o ext)
              const shellId = basename(filePath).replace(/\.output$/, "");
              backgroundShellRegistry.register(sessionId, { shellId, command, outputPath: filePath, toolUseId });
              bgShellLog.info(`session=${sessionId} registered shellId=${shellId} clients=${activeSessions.get(sessionId)?.clients.size ?? 0} file=${filePath}`);
              broadcastBackgroundRegistry(sessionId);
            } : undefined);
          }
        }
        // Background command stopped via SDK KillShell — flip status to stopped
        if (providerId === "claude" && ev.tool === "KillShell") {
          const sid = typeof ev.input === "object" && ev.input
            ? String((ev.input as any).task_id ?? (ev.input as any).shell_id ?? (ev.input as any).shellId ?? "")
            : "";
          if (sid) {
            const killed = backgroundShellRegistry.get(sessionId, sid);
            if (backgroundShellRegistry.setStatus(sessionId, sid, "stopped")) {
              if (killed?.toolUseId) {
                bashOutputSpy.stopSpy(killed.toolUseId);
                entry.backgroundToolUseIds?.delete(killed.toolUseId);
              }
              broadcastBackgroundRegistry(sessionId);
            }
          }
        }
      } else if (evType === "tool_result") {
        log.debug(`session=${sessionId} tool_result toolUseId=${ev.toolUseId} isError=${ev.isError ?? false} chars=${typeof ev.output === "string" ? ev.output.length : 0}`);
        // A backgrounded Agent's tool_result is only a launch ack while the agent
        // runs on — keep its nested spy until the terminal task_notification.
        // Keyed off the ack text: `input.run_in_background` is optional and absent
        // from most recorded calls (see background-agent-status.ts).
        if (ev.toolUseId && !ev.parentToolUseId && isAsyncAgentLaunchAck(ev.output)) {
          (entry.backgroundToolUseIds ??= new Set()).add(ev.toolUseId);
        }
        // Stop bash output spy for this tool — EXCEPT background commands, whose
        // process keeps running after tool_result; keep tailing their .output.
        if (ev.toolUseId && !entry.backgroundToolUseIds?.has(ev.toolUseId)) {
          bashOutputSpy.stopSpy(ev.toolUseId);
          nestedSubagentSpy.stopSpy(ev.toolUseId);
        }
        // Detect team creation from TeamCreate tool_result (legacy explicit teams)
        if (entry.pendingTeamCreate && entry.pendingTeamCreate === ev.toolUseId) {
          const { extractTeamName } = await import("./team-inbox-watcher.ts");
          const teamName = extractTeamName(ev.output ?? "");
          log.info(`session=${sessionId} TeamCreate result matched, extracted teamName=${teamName}`);
          if (teamName) await attachTeamWatcher(sessionId, teamName);
          entry.pendingTeamCreate = undefined;
        }
        // Implicit teams have no tool result to key off — the session's own team
        // directory can appear after any Agent/SendMessage call, so poll (throttled).
        void detectImplicitTeam(sessionId);
      } else if (evType === "error") {
        const errorDetail = ev.message ?? JSON.stringify(ev).slice(0, 500);
        log.error(`session=${sessionId} error: ${errorDetail}`);
        entry.lastError ??= String(errorDetail).slice(0, 500);
      } else if (evType === "done") {
        // Turn complete — transition to idle, clear buffer for next turn
        if (ev.contextWindowPct != null) lastContextWindowPct = ev.contextWindowPct;
        // The prompt cache was just written, which is what the retention window is measured
        // from. A turn can complete with nobody watching (remote trigger, scheduler), and the
        // release pending from the disconnect was timed against the previous turn — re-time it
        // or it fires while the cache it was protecting is still fresh.
        entry.lastTurnEndedAt = Date.now();
        if (ev.usage) entry.lastTurnPrefixTokens = prefixTokens(ev.usage);
        if (ev.usage?.contextTokens != null) entry.lastTurnContextTokens = ev.usage.contextTokens;
        if (ev.usage?.cacheTtlMs != null) entry.lastTurnCacheTtlMs = ev.usage.cacheTtlMs;
        // Assigned rather than only-when-present: the provider clears this the moment an API
        // call re-caches, and that clearing is the signal the cache is usable again. Skipping
        // the undefined case would leave a session cold for the rest of its life.
        if (ev.usage) entry.lastTurnCompactedAt = ev.usage.compactedAt;
        if (entry.clients.size === 0) scheduleSubprocessRelease(sessionId);

        // Fire-and-forget: fetch updated session title (DB title takes priority) + notification
        if (entry.providerId === "antigravity") {
          const title = resolveDisplaySessionTitle(sessionId, entry.providerId, chatService.getSession(sessionId)?.title);
          if (title) {
            broadcast(sessionId, { type: "title_updated", title });
            const session = chatService.getSession(sessionId);
            if (session) session.title = title;
          }
        } else {
          sdkListSessions({ dir: entry.projectPath, limit: 50 }).then((sessions) => {
            const found = sessions.find((s) => s.sessionId === sessionId || s.sessionId === ev.sessionId);
            const dbTitle = getSessionTitle(found?.sessionId ?? sessionId);
            const title = dbTitle ?? found?.customTitle ?? found?.summary;
            if (title) {
              broadcast(sessionId, { type: "title_updated", title });
              const session = chatService.getSession(sessionId);
              if (session) session.title = title;
            }
          }).catch(() => {});
        }
        // Persist unread to DB + broadcast to all tabs/devices
        const doneSession = chatService.getSession(sessionId);
        const doneTitle = resolveDisplaySessionTitle(sessionId, entry.providerId, doneSession?.title) ?? undefined;
        // The project comes from the connection, not from a separate write on open: a
        // session PPM did not create has no metadata row until this runs, and this is the
        // one place that knows both the session and its project.
        incrementSessionUnread(sessionId, "done", doneTitle, entry.projectName || null);
        broadcastGlobalEvent({ type: "session:unread_changed", sessionId, unreadCount: -1, unreadType: "done", projectName: entry.projectName || "", sessionTitle: doneTitle || null });

        // The trace already holds this `done`: ChatService records an event before yielding it.
        // Sent ahead of the `done` itself, so the bar is there the moment the turn goes idle.
        const turnStop = lastTurnStop(sessionId);
        if (turnStop) broadcast(sessionId, { type: "turn_stop", stop: turnStop });
        const stopped = turnStop ? describeTurnStop(turnStop) : null;

        const finalText = entry.finalText;
        turnEnd = { stop: turnStop, finalText };
        // The consumer outlives the turn (Claude pushes a follow-up into the same stream), so
        // the next turn's answer must not start with this one's.
        entry.finalText = undefined;
        if (finalText) entry.lastAnswer = finalText;
        // Kept with the messages this turn took, and only for a turn that finished: a session
        // waiting on this one must never get another turn's answer, nor a stopped turn's half of one.
        if (entry.answerText && !turnStop) {
          entry.lastFullAnswer = { text: entry.answerText, at: Date.now(), clientMessageIds: entry.turnClientIds ?? [] };
        }
        entry.answerText = undefined;
        entry.turnClientIds = [];
        // An AI-created session finishing is its creator's business, not the user's: no "Chat
        // completed". A turn stopped by an error still says so. Held back too when the user is
        // being told elsewhere (the turn was answered on Telegram); the unread mark above stays.
        if (!stopped && isSpawned(sessionId)) {
          log.debug(`session=${sessionId} turn done: no notification for an AI-created session`);
        } else if (entry.turnOrigin === "extension" && !entry.notifyOnDone) {
          // An extension's turn pushes "Chat completed" only when asked: a push keyed on this
          // session would replace the extension's own notification for it, and a night run has
          // nobody to tell. The unread mark above stays.
          log.debug(`session=${sessionId} turn done: no notification for an extension's turn`);
        } else if (!isNotificationSuppressed(sessionId, "done")) import("../../services/notification.service.ts").then(({ notificationService }) => {
          const project = entry.projectName || "Project";
          const session = chatService.getSession(sessionId);
          const sessionTitle = session?.title || `Session ${sessionId.slice(0, 8)}`;
          notificationService.broadcast("done", {
            title: stopped ? "Chat stopped" : "Chat completed",
            body: `${project} — ${sessionTitle}`,
            project: entry.projectName || "",
            sessionId,
            providerId: entry.providerId,
            sessionTitle,
            detail: stopped ? [stopped.title, stopped.detail].filter(Boolean).join("\n") : finalText,
            detailStyle: "quote",
          }, {
            // Any browser showing the session clears its unread mark at once.
            stillUnseen: () => getSessionUnreadCount(sessionId) > 0,
          });
        }).catch(() => {});
      } else if (evType === "approval_request") {
        // Shown (buffered, broadcast and notified) now, or queued behind the card already
        // shown — e.g. an Assistant endpoint request — and shown once that one is answered.
        // Never anything the provider says: the card's `origin` is the endpoint's alone.
        const { origin: _origin, summary: _summary, questions: rawQuestions, remember: _remember, hardLimits: _hardLimits, ...providerEvent } = ev;
        // A turn PPM started on its own asks the user nothing: a watch report carries another
        // chat's words, a card here would be one tap away from acting on them, and nobody may be
        // there for the turn a deferred card's outcome opens either (`isUnattendedTurn`). The
        // provider hears a plain denial; the turn's context already told the model why.
        if (entry.turnOrigin === "watch" || isUnattendedTurn(sessionId)) {
          chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, false, undefined, { reason: "watch_turn", origin: "watch" });
          log.info(`session=${sessionId} approval for ${String(ev.tool).slice(0, 60)} refused without asking: ${UNATTENDED_TURN_REFUSAL}`);
          continue;
        }
        // An extension's turn with no device showing the chat: nobody is there to answer, and the
        // provider's wait has no timeout of its own, so it is denied at once — before the slot,
        // the unread mark and the push would be set. The request and its denial are buffered
        // together, so a device that replays the turn later sees an answered card.
        if (unattendedExtensionTurn(entry)) {
          const reason = APPROVAL_END.extensionUnattended;
          chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, false, undefined, { reason: reason.code, origin: "extension" });
          log.info(`session=${sessionId} extension turn: ${String(ev.tool).slice(0, 60)} approval ${ev.requestId} denied, no device attached`);
          bufferAndBroadcast(sessionId, { ...providerEvent, approved: false });
          bufferAndBroadcast(sessionId, { type: "approval_resolved", requestId: ev.requestId, approved: false, answers: null });
          continue;
        }
        // Smart approvals: what the fixed rules and the chat's mode say before any card. A hard
        // limit asks in every mode; a read-only call or (in Smart) an edit inside the project runs.
        const smart = smartDecisionFor(sessionId, entry, String(ev.tool), ev.input, {
          boundByExtension: boundPermissionModeFor(sessionId, entry.permissionMode) !== null,
        });
        if (smart?.action === "allow") {
          chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, true, undefined, { reason: `smart:${smart.source}` });
          noteSmartApproved(sessionId, ev.requestId, String(ev.tool), smart.source, smart.reason);
          continue;
        }
        // A kind of request the user chose to have approved without a card: no card at all. A
        // hard-limited request matches only a waiver of exactly its limits.
        const rememberReq = ev.tool === "AskUserQuestion" ? null : rememberRequest(entry, String(ev.tool), ev.input, sessionId);
        const rule = rememberReq ? rememberedApprovals.ruleFor(rememberReq, entry.turnOrigin) : null;
        if (rule) {
          chatService.resolveApproval(entry.providerId, sessionId, ev.requestId, true, undefined, { reason: `remembered_rule:${rule.id}` });
          noteAutoApproved(sessionId, ev.requestId, String(ev.tool), rule);
          continue;
        }
        // A shell command Smart's wider read-only check can prove only reads runs in every mode;
        // that check parses (PowerShell's own parser), so it runs after this loop has moved on.
        // Then Smart's in-between call goes to the judge; until either answers, the provider
        // simply waits, as it would for a card.
        if (smart?.action === "judge" || (smart?.action === "ask" && smart.hardLimits.length === 0 && isShellTool(String(ev.tool)))) {
          void shellCheckThenAnswer(sessionId, entry, ev, providerEvent, rawQuestions, rememberReq, smart.action === "judge");
          continue;
        }
        const hardLimits = smart?.action === "ask" && smart.hardLimits.length > 0 ? smart.hardLimits : undefined;
        offerProviderCard(sessionId, entry, ev, providerEvent, rawQuestions, rememberReq, hardLimits);
        continue;
      } else if (evType === "turn_started") {
        rememberTurnBinding(entry, ev);
      } else if (evType === "session_migrated") {
        // CLI providers discover real session ID from CLI output — migrate WS tracking
        const newId = ev.newSessionId as string;
        if (newId && newId !== sessionId) {
          log.info(`session_migrated: ${sessionId} → ${newId}`);
          // Persist the link before re-keying. A tab that opened under the old
          // id keeps it in its own storage, so without this the conversation
          // becomes unreachable from that tab the moment the turn ends.
          setSessionMigratedTo(sessionId, newId);
          pairCounter.renameSession(sessionId, newId);
          collabSessionRenamed(sessionId, newId);
          // Stop spies tagged with old session ID before re-keying
          bashOutputSpy.stopAllForSession(sessionId);
          nestedSubagentSpy.stopAllForSession(sessionId);
          backgroundShellRegistry.clearSession(sessionId);
          const oldEntry = activeSessions.get(sessionId);
          if (oldEntry) {
            activeSessions.delete(sessionId);
            activeSessions.set(newId, oldEntry);
            // Re-point each live socket's session key so follow-up messages over
            // the same connection resolve to the moved entry (not auto-create a stale one).
            for (const client of oldEntry.clients) {
              try { (client as any).data.sessionId = newId; } catch { /* ignore */ }
            }
          }
          // Announce the rename app-wide too. Every later phase change goes out under the
          // new id, so a client that only hears the global bus — which is every client whose
          // chat tab is not mounted — would keep the old id marked running for good: its
          // `idle` is never coming, because nothing is keyed to it any more.
          broadcastGlobalEvent({
            type: "session:migrated",
            oldSessionId: sessionId,
            newSessionId: newId,
            projectName: oldEntry?.projectName ?? "",
          });
          if (oldEntry && oldEntry.phase !== "idle") {
            broadcastGlobalEvent({
              type: "session:phase_changed",
              sessionId: newId,
              phase: oldEntry.phase,
              projectName: oldEntry.projectName ?? "",
            });
          }
          // The consumer must target the new id for every subsequent broadcast —
          // including this session_migrated event — since the entry moved. Without
          // this, a provider that always migrates (e.g. codex: threadId ≠ ppm id)
          // would have all its stream events dropped.
          const oldId = sessionId;
          sessionId = newId;
          chatLifecycle.emit("migrated", { oldSessionId: oldId, newSessionId: newId });
        }
      }

      // Buffer + broadcast content events
      bufferAndBroadcast(sessionId, event);

      // After "done", transition to idle + clear turn buffer for next turn
      // Consumer loop continues — query waits for next message in generator
      if (evType === "done") {
        entry.turnEvents = [];
        entry.nestedBuffered = 0;
        // Cards stay through a `done`, the provider's as well as the endpoint's: a request is not
        // tied to the turn it arrived in — a background agent asks whenever it gets there, and its
        // tool call keeps waiting after the foreground turn ends. Each card leaves by its answer,
        // a message the user sends instead, the consumer ending, or the session closing. PPM's own
        // approvals (a database change, a session tool's card) belong to the turn and end with it.
        ppmApprovals.cancelSession(sessionId, DB_APPROVAL_TURN_OVER);
        // Clear stale compact status if turn ended without compact_boundary.
        // SDK may emit `status: compacting` without a matching boundary (deferred,
        // resolved, or errored); without this clear, UI shows stuck "Compacting…".
        if (entry.compactStatus === "compacting") {
          entry.compactStatus = null;
          log.debug(`session=${sessionId} compact_status=done (cleared on turn done without boundary)`);
          broadcast(sessionId, { type: "compact_status", status: "done" });
        }
        setPhase(sessionId, "idle");
        // A binding change waiting for this idle moment restarts the subprocess now; deferred so
        // the drop does not close the query from inside the loop that is reading it.
        if (entry.bindingRestartPending) setTimeout(() => restartForBindingIfIdle(sessionId), 0);
        // Waits on this session are judged, and a created session stops counting as starting.
        collabTurnEnded(sessionId);
        // A renewal that landed while this turn ran left its subprocess holding a revoked
        // token; restart it now rather than let the next message open with a 401. Deferred so
        // the drop does not close the query from inside the loop that is reading it.
        setTimeout(() => dropStaleIdle(tokenRotationDeps), 0);
        // A session no browser has joined is idle now, which is when its subprocess becomes
        // releasable (`idleBetweenTurns`); re-timed here because the release scheduled at `done`
        // ran while the turn was still in flight. Deferred for the same reason as above.
        if (entry.socketless && entry.clients.size === 0) {
          setTimeout(() => {
            if (activeSessions.get(sessionId) !== entry || entry.clients.size > 0) return;
            scheduleSubprocessRelease(sessionId);
            enforceWarmIdleCap();
          }, 0);
        }
        // Reset heartbeat tracking for next turn
        firstEventReceived = false;
        startTime = Date.now();
        // After the idle transition, so a listener reading the chat's state sees it finished.
        // A release already told the chat this turn did not finish: its `done` (the provider's
        // closing one, or a turn a retry carried on regardless) ends it as that, once, and leaves
        // nothing for the consumer's end to announce a second time.
        const released = entry.releasedMidTurn;
        entry.releasedMidTurn = undefined;
        if (released) emitTurnEnded(sessionId, entry, "failed", released);
        else emitTurnEnded(sessionId, entry, turnEnd?.stop ? "stopped" : "done", {
          ...(turnEnd?.finalText ? { finalText: turnEnd.finalText } : {}),
          ...(turnEnd?.stop ? { stop: turnEnd.stop } : {}),
        });
      }
    }

    log.info(`session=${sessionId} session consumer completed (${eventCount} events)`);
  } catch (e) {
    const errMsg = (e as Error).message;
    log.error(`session=${sessionId} provider=${providerId} consumer failed:`, e);
    entry.lastError ??= String(errMsg).slice(0, 500);
    bufferAndBroadcast(sessionId, { type: "error", message: errMsg });
    // ChatService wrote `run_failed` and flushed the trace before the throw reached here.
    const turnStop = lastTurnStop(sessionId);
    if (turnStop) broadcast(sessionId, { type: "turn_stop", stop: turnStop });
    // Announced by the finally below once the chat is idle; a throw between turns ends none.
    if (entry.phase !== "idle") failure = { error: errMsg, ...(turnStop ? { stop: turnStop } : {}) };
  } finally {
    // A turn still in flight here never got its `done`: the provider threw, or its stream ended
    // mid-turn (a stopped turn usually ends this way).
    const endedMidTurn = entry.phase !== "idle";
    if (heartbeat) clearInterval(heartbeat);
    // Drain nested-agent tails while their turn buffer still exists, so the last
    // records land in this turn's replay instead of the head of the next one.
    nestedSubagentSpy.stopAllForSession(sessionId);
    entry.isStreamingActive = false;
    entry.turnEvents = [];
    // Force-clear compact status on stream teardown (error, close, etc.)
    if (entry.compactStatus === "compacting") {
      entry.compactStatus = null;
      log.debug(`session=${sessionId} compact_status=done (cleared on stream teardown)`);
      broadcast(sessionId, { type: "compact_status", status: "done" });
    }
    setPhase(sessionId, "idle");
    entry.liveMode = undefined;
    entry.pendingLiveMode = undefined;
    // PPM's own approvals first: settled while another card still holds the slot, none of them
    // is shown again on its way out.
    ppmApprovals.cancelSession(sessionId, DB_APPROVAL_TURN_OVER);
    approvals.clearAll(sessionId, entry, APPROVAL_END.turnEnded);
    collabTurnEnded(sessionId);
    const released = entry.releasedMidTurn;
    entry.releasedMidTurn = undefined;
    if (failure) emitTurnEnded(sessionId, entry, "failed", failure);
    else if (released) emitTurnEnded(sessionId, entry, "failed", released);
    else if (endedMidTurn) emitTurnEnded(sessionId, entry, "stopped", {});
    // The consumer is gone: nothing armed for a turn outlives it, and nothing queued behind the
    // last turn will run on it.
    endTurn(sessionId, entry);
    entry.queuedExtensionTurn = undefined;
    // Cleanup bash output spies
    bashOutputSpy.stopAllForSession(sessionId);
    // SDK subprocess teardown kills its background children — reflect as stopped
    backgroundShellRegistry.markAllStopped(sessionId);
    // and forget the tasks and launches it was running, or one whose end never arrived would keep
    // the session busy (never released, never moved onto a renewed token) for good.
    clearBackgroundTasks(entry);
    entry.backgroundToolUseIds?.clear();
    broadcastBackgroundRegistry(sessionId);
    // Cleanup team watchers
    for (const w of entry.teamWatchers.values()) w.cleanup();
    entry.teamWatchers.clear();
    // Close streaming session in provider
    const provider = providerRegistry.get(entry.providerId);
    if (provider && "closeStreamingSession" in provider) {
      (provider as any).closeStreamingSession(sessionId);
    }
    if (entry.clients.size === 0) {
      startCleanupTimer(sessionId);
    }
    log.info(`session=${sessionId} consumer loop ended`);
  }
}

/** How a message reaches {@link deliverUserMessage}, and who sent it. */
interface DeliverOpts {
  /**
   * "ws": a device's message, `sender` being its socket.
   * "telegram": the user typing on Telegram — their own message, so it answers a waiting card
   * as a typed message does, but no PPM screen typed it, so none stays the chatting device.
   * "watch": the server reporting on a watched chat — never the user, so it is refused while a
   * card waits or a turn runs rather than cancelling or steering it, and it leaves no chatting
   * device either.
   * "schedule": a session schedule sending its prompt — PPM, not the user, so like a watch it waits
   * for a quiet chat; unlike one, the turn it opens is ordinary and its approvals wait for the user.
   * Another session's AI, the PPM Assistant included, comes in through `deliverToSession`.
   */
  origin: "ws" | MessageServerOrigin | "extension";
  /** With `schedule` only: the run, encoded in front of the prompt. */
  scheduleRun?: ScheduleRunReference;
  /** With `extension` only: the turn the message opens or waits to open (see `deliverExtensionMessage`). */
  extension?: ExtensionTurnSpec;
  sender?: ChatWsSocket;
  /** The channel the user typed on, when it is not a PPM screen. */
  channel?: "telegram";
  images?: Array<{ data: string; mediaType: string }>;
  imagePaths?: string[];
  replyTo?: ReplyReference;
  priority?: "now" | "next" | "later";
  uiSummary?: UiSummary;
  /** The mode a turn this message starts runs in; the chat's sticky mode when absent. */
  permissionMode?: string;
  receivedAt?: number;
  /** A `watch` message's news, rendered into the turn's shared context. */
  watchEvents?: WatchEventNotice[];
  /** A `watch` message's news from manager chats (reports, late replies); likewise. */
  wakeNews?: WakeNewsNotice[];
  /** The browser's own id for the message, handed back on `message_accepted` and `turn_started`. */
  clientMessageId?: string;
  /** Turns of other chats the person referenced, already validated; granted to this session's AI. */
  turnRefs?: TurnReference[] | null;
  /** The PPM tasks the message is about, read from the store by the server (never sent ready-made). */
  taskRefs?: TaskReference[] | null;
  /**
   * The door an in-process caller of the chat socket named (`scheduler` for a script schedule),
   * recorded in the trace in place of `origin`. Such a message is not a person writing: it grants
   * no turn references and resets no session-tool limits.
   */
  traceOrigin?: TraceOrigin;
}

/** Messages that find the chat quiet or do not go in: neither may cancel a card or steer a turn. */
const waitsForQuiet = (origin: DeliverOpts["origin"]): boolean => origin === "watch" || origin === "schedule";

/** A watch or schedule message finds the chat quiet, or does not go in: see {@link DeliverOpts.origin}. */
const busyForWatch = (entry: SessionEntry): boolean =>
  !!entry.pendingApprovalEvent || entry.phase !== "idle" || (entry.messagesArriving ?? 0) > 0;

/**
 * A user's message, from the point it is valid and its sticky settings are stored: rewritten
 * to what will actually run, echoed to the session's other devices, then started as a turn or
 * pushed into the running one.
 */
/** A delivery as the server sees it: how the message went in, which the public answer leaves out. */
type MessageDelivery = { ok: true; sessionId: string; delivered?: SessionDelivery; newConsumer?: boolean } | { ok: false; error: string };

async function deliverUserMessage(sessionId: string, entry: SessionEntry, text: string, opts: DeliverOpts): Promise<MessageDelivery> {
  // Counted from before the first await until the message has started or joined a turn (or was
  // refused), so a watch report checking in between sees the chat as busy. A message that waits for
  // a quiet chat is not counted: it would find itself arriving and never go in.
  if (waitsForQuiet(opts.origin)) {
    // One at a time: the second finds the chat busy and waits for the turn the first opens.
    if (entry.quietMessageArriving) return { ok: false, error: CHAT_BUSY };
    entry.quietMessageArriving = true;
    try {
      return await deliverMessage(sessionId, entry, text, opts);
    } finally {
      entry.quietMessageArriving = false;
    }
  }
  entry.messagesArriving = (entry.messagesArriving ?? 0) + 1;
  try {
    return await deliverMessage(sessionId, entry, text, opts);
  } finally {
    entry.messagesArriving = Math.max(0, (entry.messagesArriving ?? 1) - 1);
  }
}

async function deliverMessage(sessionId: string, entry: SessionEntry, text: string, opts: DeliverOpts): Promise<MessageDelivery> {
  // A script reaching this handler through a loopback socket carries its own origin on the socket.
  const scriptSocket = !!(opts.sender as { data?: { origin?: unknown } } | undefined)?.data?.origin;
  const byPerson = (opts.origin === "ws" && !scriptSocket) || opts.origin === "telegram";
  if (byPerson) entry.lastPersonRequest = text.slice(0, 4000);
  entry.lastRequest = { text: text.slice(0, 4000), from: requestSender(opts.origin, byPerson) };
  const providerId = entry.providerId;
  const parsed = { content: text };
  // Only the user's own messages (typed in PPM or on Telegram) may push a waiting card aside.
  const fromUser = opts.origin === "ws" || opts.origin === "telegram";
  // A watch report waits for a quiet chat: pushed into a running turn it would steer the user's
  // work mid-way, and with a card waiting it would cancel the card. So would a scheduled run.
  // A wait the chat is standing in ends, though: the turn can then finish and let this one in.
  if (waitsForQuiet(opts.origin) && busyForWatch(entry)) {
    collabWaits.interruptWaiter(sessionId, { kind: "ppm", queued: true });
    return { ok: false, error: CHAT_BUSY };
  }

  // Kits that self-namespace their skills (AgentKit's `/ak:debug`) publish a
  // name the runtime never registers — it names plugin items after the plugin
  // and directory instead. Rewrite before the echo so every consumer (other
  // devices, the stored transcript, the SDK) sees the name that actually ran.
  const typedContent = parsed.content.trimStart();
  if (typedContent.startsWith("/")) {
    const { listSlashItems, rewriteSlashAlias } = await import("../../services/slash-discovery/index.ts");
    const canonical = rewriteSlashAlias(typedContent, listSlashItems(entry.projectPath ?? "", providerId));
    if (canonical !== typedContent) parsed.content = canonical;
  }

  // Providers with their own skill runtime may not use a leading slash.
  // Codex resolves a skill from a `$name` mention in the prompt; sent as
  // `/imagegen` it is inert prose, so the picked skill would silently not
  // run. Rewritten before the echo for the same reason as the alias above:
  // other devices and the stored transcript must show what actually ran.
  await rewriteProviderSkillSigil(parsed, providerId, sessionId);
  // Asked again after the awaits above: a message may have started a turn meanwhile, and a watch
  // message going in now would be pushed into it.
  if (waitsForQuiet(opts.origin) && busyForWatch(entry)) return { ok: false, error: CHAT_BUSY };
  // Only the server writes PPM's own tags (the shared-context block, a watch report). Typed or
  // pasted into an Assistant session, one would read to the model as the server speaking.
  if (fromUser && isAssistantSession(sessionId, entry.projectPath)) parsed.content = neutralizePpmTags(parsed.content);
  // A person sent these references from an authenticated browser: the one moment this session's
  // AI is granted their turns in other projects. Never derived from message text. An in-process
  // caller of the chat socket (a script schedule) names its own door and grants nothing.
  const fromBrowser = opts.origin === "ws" && !opts.traceOrigin;
  if (fromBrowser && opts.turnRefs?.length) recordTurnGrants(sessionId, opts.turnRefs);
  // A scheduled `/skill` stays the message's first characters where the provider runs it as one;
  // the alias and sigil rewrites above have already given it the name that provider knows.
  const runPlacement = opts.origin === "schedule" && opts.scheduleRun ? scheduleRunPlacement(parsed.content.trimStart(), providerId) : "before";
  if (runPlacement === "after") parsed.content = parsed.content.trimStart();
  // A voice message the person sent as Whisper heard it gets the words it may have got wrong,
  // written here and nowhere else. A script posting through the socket is not a person.
  const voiceHints = fromUser && !opts.traceOrigin && splitVoiceMessage(parsed.content).voice
    ? await (await import("../../services/voice-message/voice-hints.ts")).voiceHintsForMessage(
      parsed.content,
      isAssistantSession(sessionId, entry.projectPath) ? ASSISTANT_PROJECT_NAME : entry.projectName ?? "",
      opts.origin === "telegram" ? "telegram" : "composer",
    )
    : null;
  // The typed text has its block markers broken, so the only blocks that decode are these.
  parsed.content = encodeMessageBlocks(parsed.content, {
    turnRefs: opts.turnRefs ?? null, taskRefs: opts.taskRefs ?? null, replyTo: opts.replyTo ?? null, ownProject: entry.projectName || undefined,
    ...(opts.origin === "schedule" && opts.scheduleRun ? { scheduleRun: opts.scheduleRun, scheduleRunPlacement: runPlacement } : {}),
    ...(voiceHints ? { voiceHints } : {}),
  });
  // The sender drew its own copy of this message before sending. Hand it the text as it now
  // stands, so the copy matches the transcript, the echo and a replay byte for byte.
  if (opts.sender && opts.clientMessageId) {
    try {
      opts.sender.send(JSON.stringify({ type: "message_accepted", clientMessageId: opts.clientMessageId, content: parsed.content, serverTime: Date.now() }));
    } catch { evictClient(entry, opts.sender); }
  }

  // Echo the user message to the clients that did not type it (a second device or tab).
  // The sender renders it optimistically; without this echo a live-connected
  // second device only sees the assistant stream for this turn.
  if (entry.clients.size > (opts.sender ? 1 : 0)) {
    echoUserMessage(entry, parsed.content, {
      ...(opts.sender ? { except: opts.sender } : {}),
      ...(opts.clientMessageId ? { clientMessageId: opts.clientMessageId } : {}),
      imageCount: opts.images?.length ?? 0,
    });
  }
  // Server-side listeners hear every message, including the one a device typed: the echo above
  // reaches only other browsers.
  chatLifecycle.emit("user_message", {
    sessionId, text: parsed.content, origin: opts.origin, imageCount: opts.images?.length ?? 0,
    projectName: entry.projectName ?? "", providerId, ...(opts.traceOrigin ? { traceOrigin: opts.traceOrigin } : {}),
  });

  // Intercept PPM-handled built-in commands (e.g. /skills, /version)
  const content = parsed.content.trim();
  const slashMatch = content.match(/^\/(\S+)/);
  if (slashMatch) {
    const { isPpmHandled, executeBuiltin } = await import("../../services/slash-discovery/index.ts");
    const cmdName = slashMatch[1]!;
    if (isPpmHandled(cmdName)) {
      const response = executeBuiltin(cmdName, entry.projectPath ?? "");
      if (response) {
        broadcast(sessionId, { type: "text", content: response });
        broadcast(sessionId, { type: "done", resultSubtype: "builtin", numTurns: 0 });
        // A listener waiting on the message's turn gets its end, though no provider turn ran. Typed
        // into a running turn, it ends nothing of that turn: its owner, budget and queue stay.
        emitTurnEnded(sessionId, entry, "done", { finalText: response.slice(0, FINAL_TEXT_KEEP) }, { turnStillRunning: turnRunning(entry) });
        return { ok: true, sessionId };
      }
    }
  }

  // A person writing (in PPM or on Telegram, not a script posting through a chat socket): every
  // pair of sessions this one is in may message each other automatically again.
  const fromPerson = fromUser && !opts.traceOrigin;
  if (fromPerson) pairCounter.resetForSession(sessionId);

  // User sent a message instead of answering a pending question/approval.
  // The SDK generator is blocked inside canUseTool awaiting that approval, so
  // it can't consume the pushed message — resolve the approval as skipped to
  // unblock it, then the follow-up message flows through normally.
  // Every waiting card goes, the queued ones too: a provider still blocked on a second
  // request could not take the message either, and an Assistant endpoint request ends
  // with "not run" so its agent reads the new message instead of waiting on the card.
  if (fromUser) supersedeApprovals(sessionId, entry);

  // Whose turn this is from now on: the user typing into a watch turn makes it theirs, and the
  // approvals it then asks for are shown again. A scheduled script posting into a PPM Assistant
  // session is PPM, not the user: a turn it opens is unattended like a watch report's, but it
  // never takes over a turn already running (`chat-turn-origin.ts`).
  const arriving: ArrivingMessage = {
    origin: opts.origin, scripted: !!opts.traceOrigin, assistant: !!opts.traceOrigin && isAssistantSession(sessionId, entry.projectPath),
    priority: opts.priority ?? "next",
  };
  let wasRunning = turnRunning(entry);
  // An extension's message is placed under the session lock instead, where the turn it would
  // reach is known: a person's message still resuming the session counts as no turn out here.
  const extension = opts.origin === "extension" ? opts.extension : undefined;
  if (!extension) {
    const ownerBefore = entry.turnOrigin;
    claimTurnOrigin(entry, arriving);
    // A person joined an extension's running turn and it is theirs now: the extension's budget
    // and approval deadlines no longer apply to it.
    if (ownerBefore === "extension" && entry.turnOrigin !== "extension" && turnRunning(entry)) endTurn(sessionId, entry);
  }
  // What this device shows, for an Assistant session's turn. Validated and cleaned by
  // chatService, which ignores it for every other session; only an object is passed on.
  const rawSummary = opts.uiSummary as unknown;
  const uiSummary = rawSummary && typeof rawSummary === "object" && !Array.isArray(rawSummary) ? rawSummary as UiSummary : undefined;

  const result = await withSessionLock(sessionId, async () => {
    let priority = opts.priority ?? "next";
    let ownTurn = false;
    if (extension) {
      // It never steers or takes over a running turn that is not its own: behind one it waits
      // as `later`, and owns only the turn it opens.
      wasRunning = turnRunning(entry);
      ownTurn = wasRunning && entry.turnOrigin === "extension" && entry.extensionId === extension.extensionId;
      // The turn that opens after the running one has one owner. One already queued for someone
      // else (a person's `later` message, another extension) keeps it: this message is refused
      // rather than run in a turn whose approvals and budget belong to another.
      // A second message behind a turn that is not its own is refused too: the turn it would join
      // was set up for the first one.
      const queuedForOther = (entry.nextTurnOrigin !== undefined && entry.nextTurnOrigin !== "extension")
        || (!!entry.queuedExtensionTurn && (!ownTurn || entry.queuedExtensionTurn.extensionId !== extension.extensionId));
      if (wasRunning && queuedForOther) return { ok: false as const, error: EXTENSION_QUEUE_TAKEN };
      if (wasRunning && !ownTurn) priority = "later";
      arriving.priority = priority;
      claimTurnOrigin(entry, arriving);
    }
    const runningBefore = turnRunning(entry);
    const submitted = await submitToSession(sessionId, entry, parsed.content, {
      origin: opts.traceOrigin ?? opts.origin,
      ...(opts.clientMessageId ? { clientMessageId: opts.clientMessageId } : {}),
      images: opts.images,
      imagePaths: opts.imagePaths,
      priority,
      ...(opts.sender ? { sender: opts.sender } : {}),
      receivedAt: opts.receivedAt ?? Date.now(),
      // Already done above, for the user's own messages only.
      supersedePendingApproval: false,
      ...(opts.permissionMode ? { permissionMode: opts.permissionMode } : {}),
      turnContext: {
        ...(uiSummary ? { uiSummary } : {}),
        ...(opts.channel ? { channel: opts.channel } : {}),
        ...(opts.watchEvents?.length ? { watchEvents: opts.watchEvents } : {}),
        ...(opts.wakeNews?.length ? { wakeNews: opts.wakeNews } : {}),
      },
    });
    // Still under the lock, so the next message sees whose turn this is: an extension's turn it
    // opened is running now; one queued behind another turn starts when that turn ends.
    if (extension && submitted.ok) {
      if (!wasRunning && submitted.delivered === "started") beginExtensionTurn(entry, extension);
      else if (submitted.delivered === "queued") entry.queuedExtensionTurn = extension;
    }
    // The message is in: a wait this session stands in ends now, since it cannot read the message
    // until its tool call returns — the person's, a script's, an extension's, a task notice. Only
    // after the provider has it, so a refused message never tells the AI one arrived. One that goes
    // in only after the running turn (`later`) tells the chat to finish that turn.
    if (submitted.ok) {
      collabWaits.interruptWaiter(sessionId, { kind: fromPerson ? "user" : "ppm", ...(runningBefore && priority === "later" ? { queued: true } : {}) });
    }
    return submitted;
  });
  if (result.ok) noteQueuedTurnOrigin(entry, arriving, result.delivered, wasRunning);
  // A person's own message queued behind an extension's: the turn they both open is the person's,
  // so its approvals are shown to them rather than denied, and no extension budget cuts it short.
  if (result.ok && result.delivered === "queued" && fromUser && !opts.traceOrigin && entry.nextTurnOrigin === "extension") {
    entry.nextTurnOrigin = arriving.origin;
    entry.queuedExtensionTurn = undefined;
  }
  return result.ok ? { ok: true, sessionId, delivered: result.delivered, ...(result.newConsumer ? { newConsumer: true } : {}) } : result;
}

/** What the AI hears when the user sends a message instead of answering one of PPM's approvals. */
const PPM_APPROVAL_SUPERSEDED = "The user sent a message instead of approving, so nothing ran.";

/**
 * The user answered every waiting card by sending a message instead: provider requests are
 * refused, Assistant endpoint requests end "not run", and PPM's own approvals are settled as
 * not allowed — those first, so none is shown again as the others leave the slot.
 */
function supersedeApprovals(sessionId: string, entry: SessionEntry): void {
  const shown = entry.pendingApprovalEvent?.requestId;
  ppmApprovals.cancelSession(sessionId, PPM_APPROVAL_SUPERSEDED);
  approvals.clearAll(sessionId, entry, APPROVAL_END.superseded, { deny: true, announce: true });
  if (shown) log.info(`session=${sessionId} pending approval ${shown} auto-skipped (user sent a message)`);
}

const MAX_MESSAGE_IMAGES = 5;
const MAX_IMAGE_BASE64_SIZE = 7_000_000; // ~5MB decoded
const SUPPORTED_IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);

/** Why a message's images cannot be sent, or null when they can (or there are none). */
function messageImagesError(images: unknown): string | null {
  if (images == null) return null;
  if (!Array.isArray(images)) return "Images must be a list";
  if (images.length === 0) return null;
  if (images.length > MAX_MESSAGE_IMAGES) return `Max ${MAX_MESSAGE_IMAGES} images per message`;
  for (const img of images as Array<{ data?: unknown; mediaType?: unknown }>) {
    if (!img || typeof img.data !== "string" || typeof img.mediaType !== "string") return "Malformed image";
    if (img.data.length > MAX_IMAGE_BASE64_SIZE) return "Image too large (max 5MB)";
    if (!SUPPORTED_IMAGE_TYPES.has(img.mediaType)) return `Unsupported image type: ${img.mediaType}`;
  }
  return null;
}

/**
 * The mode a message would run in now in this chat, and where that came from: what the PPM
 * Assistant's message card states, and what the message must still run in once it is allowed.
 */
export function chatTargetMode(asked: string, providerId: string): ReturnType<typeof targetChatMode> {
  const sessionId = resolveMigratedSession(asked);
  const entry = activeSessions.get(sessionId);
  const state: ChatDeliveryState = {
    providerId: entry?.providerId ?? providerId,
    running: !!entry?.isStreamingActive,
    ...(entry?.liveMode ? { liveMode: entry.liveMode } : {}),
    ...(entry?.permissionMode ? { entryMode: entry.permissionMode } : {}),
    pendingApproval: !!entry?.pendingApprovalEvent,
  };
  return targetChatMode(sessionId, state);
}

/**
 * The live entry of a chat the server acts on with no socket attached (a message from Telegram,
 * from a watch). A chat nobody has open gets an entry of its own, so
 * whoever opens it later sees the turn; nobody may ever open it, so it is marked idle and goes
 * like any abandoned entry once its turn is over. `sessionId` must already be the current id.
 */
function ensureServerEntry(
  sessionId: string,
  projectName: string,
  providerId: string,
): { ok: true; entry: SessionEntry } | { ok: false; error: string } {
  const existing = activeSessions.get(sessionId);
  if (existing) return { ok: true, entry: existing };
  let projectPath: string | undefined;
  try { projectPath = resolveChatProjectPath(projectName); } catch {
    return { ok: false, error: `Project "${projectName}" is not registered any more.` };
  }
  const entry = createSessionEntry(sessionId, resolveStoredProvider(sessionId) ?? providerId, projectPath, projectName);
  void detectImplicitTeam(sessionId);
  return { ok: true, entry };
}

/**
 * Makes sure a chat has a live entry for one of PPM's own cards to sit in (`ppm chat mode` asks in
 * the chat it changes, which no tab may have open). False when its project is no longer registered.
 */
export function ensureCardEntry(sessionId: string, projectName: string, providerId: string): boolean {
  return ensureServerEntry(resolveMigratedSession(sessionId), projectName, providerId).ok;
}

/**
 * Answers a session's approval card — from a browser, or from the server on a person's behalf
 * (a Telegram button). The one way a card is answered, so whichever answer arrives first wins and
 * the other finds nothing waiting. "stale": nothing waits on that id any more — answered
 * elsewhere, ended, or from before a restart; the caller says so rather than broadcasting a
 * resolution, which would make a stale card look as if the user's answer ran something.
 */
function answerApprovalCore(
  sessionId: string,
  entry: SessionEntry,
  requestId: string,
  answer: ApprovalAnswer,
  origin: ChatMessageOrigin,
): "answered" | "stale" {
  const approved = answer.approved === true;
  // A vault card is never answered here — not from Telegram, not by the Assistant answering
  // another chat's card: it takes the tier's password, typed into PPM by the user.
  if (vaultUnlockBroker.has(requestId)) return "stale";
  // PPM's own approvals are answered over authenticated HTTP (a `db_execute` change with PPM's
  // password). The one exception is a session tool's card pressed on Telegram or on its mirror in
  // the PPM Assistant, which settles it through its broker, once and never "for the session"
  // (see `chat-collab-approval-relay.ts`).
  if (ppmApprovals.has(requestId)) {
    const previous = resolvingBy;
    resolvingBy = origin;
    const asked = collabApprovalBroker.pendingEvent(sessionId);
    try {
      const result = settleCollabApprovalFromServer(sessionId, requestId, approved, origin);
      if (result === "answered" && asked?.requestId === requestId) {
        recordPersonAnswer(sessionId, entry, asked.tool, asked.input, approved, answer.remember, origin);
      }
      return result;
    } finally {
      resolvingBy = previous;
    }
  }
  // A question card is answered by question id, from any surface (an older tab still sends the
  // provider's own shape); the provider gets its own shape, and every device is shown the
  // answers keyed by question text, the way the transcript's question card reads them.
  const card = [entry.pendingApprovalEvent, ...(entry.approvalQueue ?? [])].find((e) => e?.requestId === requestId);
  const questions = card?.questions;
  let data: unknown = answer.answers;
  let shown: unknown = answer.answers;
  // What the session trace keeps of the answer: a secret answer (a Codex question marked secret)
  // goes to the provider and nowhere else, so the trace records only that it was answered.
  let traced: unknown = answer.answers;
  if (questions) {
    const byId = answer.answersById !== undefined
      ? coerceAnswersById(questions, answer.answersById)
      : legacyAnswersToById(questions, answer.answers);
    // No answer at all is a skip, as it always was: Claude reads a missing answer as "skipped".
    const answered = approved && Object.keys(byId).length > 0;
    data = answered ? toProviderAnswers(entry.providerId, questions, byId) : undefined;
    shown = answered ? answersForDisplay(questions, byId) : undefined;
    traced = answered ? toProviderAnswers(entry.providerId, questions, withSecretAnswersHidden(questions, byId)) : undefined;
  }
  // Answered: the buffered request carries the answer, so a replay renders it answered
  // (an AskUserQuestion card shows its chosen answers).
  const recordAnswer = () => {
    for (let i = entry.turnEvents.length - 1; i >= 0; i--) {
      const buffered = entry.turnEvents[i] as any;
      if (buffered.type === "approval_request" && buffered.requestId === requestId) {
        buffered.approved = approved;
        if (buffered.tool === "AskUserQuestion" && shown) {
          buffered.input = { ...(buffered.input && typeof buffered.input === "object" ? buffered.input : {}), answers: shown };
        }
        break;
      }
    }
  };
  // Whoever settles the card is named on the `approval_resolved` it leaves with. Clearing is
  // synchronous — the broker's end callback included — so the name cannot leak to another card.
  const previous = resolvingBy;
  resolvingBy = origin;
  try {
    // The Assistant endpoint's own request: the first device to answer settles it, and the
    // broker's end takes the card away on every device (see setAssistantApprovalDelivery).
    if (assistantApprovalBroker.owns(requestId)) {
      answeringEndpointRequest = requestId;
      let settled: boolean;
      try {
        settled = assistantApprovalBroker.settle(sessionId, requestId, approved);
      } finally {
        answeringEndpointRequest = undefined;
      }
      if (settled) {
        recordAnswer();
        return "answered";
      }
    }
    if (!approvals.has(entry, requestId)) {
      log.info(`session=${sessionId} approval_response${origin === "ws" ? "" : ` (${origin})`} for unknown request ${requestId.slice(0, 64)} refused as no longer valid`);
      return "stale";
    }
    chatService.resolveApproval(entry.providerId, sessionId, requestId, approved, data, { origin, traceData: traced });
    recordAnswer();
    if (card && !questions) recordPersonAnswer(sessionId, entry, card.tool, card.input, approved, answer.remember, origin, card.hardLimits);
    // Tell every connected device this approval was resolved so their live prompt clears —
    // even the device that didn't answer — and show the next card waiting, if any.
    approvals.clear(sessionId, entry, requestId, APPROVAL_END.answered, { announce: true, approved, answers: shown ?? null });
    broadcast(sessionId, { type: "phase_changed", phase: entry.phase });
    return "answered";
  } finally {
    resolvingBy = previous;
  }
}

/**
 * Stops a session's running turn: its subprocess is torn down, so the next message resumes.
 * `traceOrigin` is the door an in-process caller of the chat socket named, when one did.
 */
function cancelTurnCore(sessionId: string, entry: SessionEntry, origin: ChatMessageOrigin, traceOrigin?: TraceOrigin, reason = `${origin}_cancel`): void {
  const phase = entry.phase ?? "unknown";
  const who = origin === "ws" ? "FE" : origin;
  log.info(`session=${sessionId} ${origin === "ws" ? "WS" : origin} cancel received from ${who} (phase=${phase})`);
  // Only a running turn can be stopped; a cancel between turns must not mark the next one.
  if (entry.phase && entry.phase !== "idle") entry.cancelledBy = origin;
  // PPM's own approvals are settled as not allowed. Stop covers this session only: its waits
  // end, the sessions it waits for run on.
  ppmApprovals.cancelSession(sessionId, "The user stopped the chat before approving, so nothing ran.");
  collabWaits.cancelWaiter(sessionId);
  // An Assistant endpoint request is withdrawn here rather than left to the provider closing
  // its HTTP call: the card goes at once and its tool answers "not run".
  approvals.clearAll(sessionId, entry, APPROVAL_END.cancelled, { only: "endpoint" });
  chatService.abortQuery(entry.providerId, sessionId, reason, traceOrigin ?? origin);
}

/**
 * An extension's message into a chat it created, through the same door a typed message takes
 * (`deliverUserMessage`: alias rewrite, skill sigil, echo, builtins, the consumer), under the
 * origin `extension`. It never steers or takes over a running turn that is not its own: behind
 * another turn it waits as `later`, and its caller, budget and push apply from the moment its own
 * turn starts. It answers no waiting card either: only the user's own message does that.
 */
export async function deliverExtensionMessage(
  sessionId: string,
  entry: SessionEntry,
  text: string,
  spec: ExtensionTurnSpec & {
    images?: Array<{ data: string; mediaType: string }>;
    imagePaths?: string[];
    replyTo?: ReplyReference;
    priority?: "now" | "next" | "later";
  },
): Promise<MessageDelivery> {
  const { images, imagePaths, replyTo, priority, ...turn } = spec;
  return deliverUserMessage(sessionId, entry, text, {
    origin: "extension",
    extension: turn,
    ...(images?.length ? { images } : {}),
    ...(imagePaths?.length ? { imagePaths } : {}),
    ...(replyTo ? { replyTo } : {}),
    priority: priority === "later" ? "later" : "next",
    receivedAt: Date.now(),
  });
}

/**
 * Stop the session's running turn on an extension's request: its `chat:cancel` (reason
 * `extension_cancel`) or the REST cancel (`rest_cancel`), which the trace tells apart.
 */
export function cancelExtensionTurn(asked: string, providerId: string, reason: "extension_cancel" | "rest_cancel" = "extension_cancel"): void {
  const sessionId = resolveMigratedSession(asked);
  const entry = activeSessions.get(sessionId);
  if (entry) cancelTurnCore(sessionId, entry, "extension", "extension", reason);
  else chatService.abortQuery(providerId, sessionId, reason, "extension");
}

function liveChatState(entry: SessionEntry): LiveChatState {
  return {
    phase: entry.phase,
    running: entry.phase !== "idle",
    projectName: entry.projectName ?? "",
    providerId: entry.providerId,
    // A vault card is never handed to server-side readers (Telegram's /status, a watch, the
    // Assistant's chats_attention): its purpose and item names stay in PPM, and nothing there
    // could answer it. The chat still counts as waiting on the user.
    ...(entry.pendingApprovalEvent && entry.pendingApprovalEvent.tool !== VAULT_CARD_APPROVAL
      ? { card: liveApprovalCard(entry.pendingApprovalEvent) } : {}),
    ...(entry.pendingApprovalEvent && approvalHeldAt.has(entry.pendingApprovalEvent)
      ? { cardShownAt: approvalHeldAt.get(entry.pendingApprovalEvent)! } : {}),
    queuedCards: entry.approvalQueue?.length ?? 0,
    ...(entry.turnOrigin ? { turnOrigin: entry.turnOrigin } : {}),
    ...(entry.turnBindings?.length ? { turnId: entry.turnBindings[entry.turnBindings.length - 1]!.turnId } : {}),
    ...(entry.phase !== "idle" && entry.runningSince !== undefined ? { runningSince: entry.runningSince } : {}),
  };
}

/** The server's own message doors; the PPM Assistant's messages go through the session tools instead. */
const SERVER_ORIGINS: readonly MessageServerOrigin[] = ["telegram", "watch", "schedule", "ppm_ui"];

/** A client message id a server sender names its message with: printable, short, no spaces. */
const SERVER_CLIENT_MESSAGE_ID_RE = /^[A-Za-z0-9_.:-]{1,128}$/;

setChatControl({
  async sendUserMessage(asked, text, opts) {
    // Checked here as well as by the types: this is the boundary every server-side sender crosses.
    if (!SERVER_ORIGINS.includes(opts.origin)) return { ok: false, error: `Unknown message origin "${String(opts.origin)}".` };
    if (typeof text !== "string" || (!text.trim() && !opts.images?.length)) return { ok: false, error: "Message content is required" };
    const imageError = messageImagesError(opts.images);
    if (imageError) return { ok: false, error: imageError };
    if (opts.permissionMode && !VALID_PERMISSION_MODES.includes(opts.permissionMode as typeof VALID_PERMISSION_MODES[number])) {
      return { ok: false, error: `Unknown permission mode "${opts.permissionMode}".` };
    }
    // A scheduled run uses the chat's own mode: a mode sent with it would become the chat's sticky
    // one. Its run block is checked here, since only this door may put one in front of a prompt.
    // PPM's own screens send what the user chose, not a mode: one sent with it would become the
    // chat's sticky mode. Its text is defused here too, whatever the caller already did.
    if (opts.origin === "ppm_ui" && opts.permissionMode) return { ok: false, error: "A ppm_ui message uses the chat's own permission mode." };
    if (opts.origin === "ppm_ui") text = neutralizePpmTags(text);
    let scheduleRun: ScheduleRunReference | undefined;
    if (opts.origin === "schedule") {
      if (opts.permissionMode) return { ok: false, error: "A scheduled run uses the chat's own permission mode." };
      const run = validateScheduleRun(opts.scheduleRun);
      if (!run) return { ok: false, error: "A scheduled run needs a valid schedule-run reference." };
      scheduleRun = run;
    } else if (opts.scheduleRun !== undefined) {
      return { ok: false, error: "Only a scheduled run carries a schedule-run reference." };
    }
    if (opts.clientMessageId !== undefined && (typeof opts.clientMessageId !== "string" || !SERVER_CLIENT_MESSAGE_ID_RE.test(opts.clientMessageId))) {
      return { ok: false, error: "Invalid client message id." };
    }
    // Only a watch message carries watch news, and only in the shape the watch service builds.
    let watchEvents: WatchEventNotice[] | undefined;
    if (opts.watchEvents !== undefined) {
      if (opts.origin !== "watch") return { ok: false, error: "Only a watch message carries watch events." };
      const parsed = parseWatchEventNotices(opts.watchEvents);
      if (!parsed) return { ok: false, error: "The watch events are malformed." };
      watchEvents = parsed;
    }
    let wakeNews: WakeNewsNotice[] | undefined;
    if (opts.wakeNews !== undefined) {
      if (opts.origin !== "watch") return { ok: false, error: "Only a watch message carries manager news." };
      const parsed = parseWakeNews(opts.wakeNews);
      if (!parsed) return { ok: false, error: "The manager news is malformed." };
      wakeNews = parsed;
    }
    const sessionId = resolveMigratedSession(asked);
    const ensured = ensureServerEntry(sessionId, opts.projectName, opts.providerId);
    if (!ensured.ok) return ensured;
    const { entry } = ensured;
    // Only a Telegram message quotes what it replied to, and only into the chat it is for.
    let replyTo: ReplyReference | undefined;
    if (opts.replyTo !== undefined) {
      if (opts.origin !== "telegram") return { ok: false, error: "Only a Telegram message carries a reply reference." };
      const reply = validateReply(opts.replyTo);
      if (!reply || resolveMigratedSession(reply.sessionId) !== sessionId || reply.providerId !== entry.providerId) {
        return { ok: false, error: "Invalid reply reference for this session." };
      }
      replyTo = { ...reply, sessionId };
    }
    const result = await deliverUserMessage(sessionId, entry, text, {
      origin: opts.origin,
      ...(replyTo ? { replyTo } : {}),
      ...(opts.images?.length ? { images: opts.images } : {}),
      ...(opts.permissionMode ? { permissionMode: opts.permissionMode } : {}),
      ...(opts.clientMessageId ? { clientMessageId: opts.clientMessageId } : {}),
      // Its own turn, never joined to one: if a turn started after the quiet check, `later` waits
      // for that turn to end instead of steering it.
      ...(scheduleRun ? { scheduleRun, priority: "later" as const } : {}),
      // PPM's own screens (a decision's option, "tell the manager now"): not the user typing, so
      // it answers no card and steers no turn — behind a running turn, a card-blocked one
      // included, it waits for that turn to end and opens its own.
      ...(opts.origin === "ppm_ui" ? { priority: "later" as const } : {}),
      ...(opts.channel ? { channel: opts.channel } : {}),
      ...(watchEvents ? { watchEvents } : {}),
      ...(wakeNews ? { wakeNews } : {}),
      receivedAt: Date.now(),
    });
    // Nobody is watching: the entry goes once it is idle (a running turn re-arms this when it ends).
    if (entry.clients.size === 0) startCleanupTimer(sessionId);
    if (!result.ok) return result;
    // Only a schedule's and PPM's own senders track the turn, so only they are told whether the
    // message started one or waits behind a running turn.
    const tracked = !!scheduleRun || opts.origin === "ppm_ui";
    return { ok: true, sessionId: result.sessionId, ...(tracked && result.delivered ? { delivered: result.delivered } : {}) };
  },
  answerApproval(asked, requestId, answer, origin) {
    // PPM's own screens never answer a card on the user's behalf.
    if ((origin as string) === "ppm_ui") return "stale";
    const sessionId = resolveMigratedSession(asked);
    const entry = activeSessions.get(sessionId);
    if (!entry || typeof requestId !== "string" || !requestId) return "stale";
    // Away from PPM's own chat (Telegram, a mirror, the Assistant) a card that is not whole there —
    // one marked to be allowed only in PPM, a request cut short — can be denied, never allowed,
    // whatever button a surface drew.
    if (answer.approved === true) {
      const card = [entry.pendingApprovalEvent, ...(entry.approvalQueue ?? [])].find((e) => e?.requestId === requestId) as
        { tool?: unknown; input?: unknown; summary?: ApprovalSummary; questions?: unknown } | undefined;
      if (card && !card.questions && typeof card.tool === "string" && !decidingInput({ tool: card.tool, input: card.input, summary: card.summary }).complete) {
        return "stale";
      }
    }
    return answerApprovalCore(sessionId, entry, requestId, answer, origin);
  },
  cancelTurn(asked, origin) {
    if ((origin as string) === "ppm_ui") return false;
    const sessionId = resolveMigratedSession(asked);
    const entry = activeSessions.get(sessionId);
    if (!entry) return false;
    cancelTurnCore(sessionId, entry, origin);
    return true;
  },
  liveState(asked) {
    const entry = activeSessions.get(resolveMigratedSession(asked));
    return entry ? liveChatState(entry) : null;
  },
  messageQueued(asked, clientMessageId) {
    const sessionId = resolveMigratedSession(asked);
    const entry = activeSessions.get(sessionId);
    // No entry, no consumer: nothing of this process can still be holding the message.
    if (!entry) return false;
    const provider = providerRegistry.get(entry.providerId);
    return provider?.isMessageQueued ? provider.isMessageQueued(sessionId, clientMessageId) : null;
  },
  listLive() {
    return [...activeSessions].map(([sessionId, entry]) => ({ sessionId, ...liveChatState(entry) }));
  },
});

// Next-message suggestions listen to every chat through `chatLifecycle`; they reach a chat's
// browsers unbuffered (a reconnect gets the current one in `session_state`).
startNextMessageSuggestions({
  publish: (sessionId, event) => broadcast(resolveMigratedSession(sessionId), event),
  hasBackgroundWork: (sessionId) => hasBackgroundWork(resolveMigratedSession(sessionId)),
  liveMode: (sessionId) => activeSessions.get(resolveMigratedSession(sessionId))?.liveMode,
  isDesign: (sessionId) => {
    try { return !!getSessionDesignSlug(sessionId); } catch { return false; }
  },
  provider: (id) => providerRegistry.get(id),
});

/** The suggestion a (re)connecting browser should show, only while the chat is idle. */
function suggestionForGreeting(sessionId: string, phase: string): { id: string; turnId?: string; text: string } | null {
  if (phase !== "idle") return null;
  const s = nextMessageSuggestions()?.current(sessionId);
  return s ? { id: s.id, ...(s.turnId ? { turnId: s.turnId } : {}), text: s.text } : null;
}

/**
 * The permission fields of a connect greeting. A chat remembers its mode on the server, and
 * one created elsewhere (the session tools' `create_session`, another device) reaches a tab whose
 * metadata holds no mode at all — so the browser has to be told which mode the chat runs in.
 * `permissionMode` is only the stored mode, null when none is stored: the browser adopts it,
 * and adopting a provider default instead would pin that default on the next send.
 * `defaultPermissionMode` is what a message carrying no mode runs in when nothing is stored (the
 * project's default for new chats, else the provider's) — the browser shows it but never sends it.
 */
function greetingPermission(sessionId: string, providerId: string): { permissionMode: string | null; defaultPermissionMode: string; boundPermissionMode: string | null } {
  let stored: string | null = null;
  try { stored = getSessionPermissionMode(sessionId); } catch (e) {
    log.warn(`session=${sessionId} could not read the stored permission mode: ${(e as Error).message}`);
  }
  return {
    permissionMode: stored, defaultPermissionMode: chatDefaultMode(sessionId, providerId).mode,
    boundPermissionMode: boundPermissionModeFor(sessionId, stored ?? undefined),
  };
}

/**
 * The mode a chat an extension bound with a tool policy really runs in, which the picker does
 * not show (bypass and plan are clamped); null for every other chat, and when the stored
 * binding cannot be read — the turn itself refuses that one.
 */
function boundPermissionModeFor(sessionId: string, picked: string | undefined): string | null {
  try {
    if (!sessionBindingFor(sessionId)?.toolPolicy) return null;
    return clampBoundPermissionMode(picked ?? getSessionPermissionMode(sessionId) ?? undefined);
  } catch {
    return null;
  }
}

/**
 * Put a changed extension binding in force. A live subprocess keeps the system prompt, tools
 * and policy it was started with, so it is restarted like a model switch restarts it: at once
 * when the session is idle, otherwise at the first idle moment — the end of the running turn,
 * or of a later one while background work is still running, since that is never killed for
 * this. Until then the session runs under the binding it started with. Answers whether the
 * restart is still to come.
 */
export function applyBindingChange(sessionId: string): { pendingRestart: boolean } {
  const id = resolveMigratedSession(sessionId);
  const entry = activeSessions.get(id);
  // No entry means no subprocess of ours: dropping the entry is what ends one.
  if (!entry) return { pendingRestart: false };
  entry.bindingRestartPending = true;
  restartForBindingIfIdle(id);
  return { pendingRestart: entry.bindingRestartPending === true };
}

/** Where a chat's new mode took effect (`applyChatPermissionMode`). */
export interface AppliedChatMode {
  sessionId: string;
  /**
   * `none`: no subprocess to restart — none runs, it already ran in the mode, or it took the mode
   * live (`live`). `now` / `after-turn`: the provider could not switch it live, so it is restarted
   * at once (idle) or at its first idle moment, and the running turn finishes in the old mode.
   */
  restart: "none" | "now" | "after-turn";
  /** Set when the running subprocess took the mode without a restart (`LiveModeSwitch`). */
  live?: "next_tool_call" | "safe_point" | "next_turn";
  /** With `safe_point`: a spawned agent runs, and the turn keeps its old mode until it finishes. */
  waitingFor?: "agent";
}

/**
 * Hand a chat's new mode to its live subprocess, the turn in progress included: Claude switches the
 * running CLI (the next tool call is decided in the new mode), Codex stops the turn at a safe point
 * between two tool calls and goes on in it (`mode_continue`). Null when there is nothing to switch,
 * or the chat's mode is not the stored one's to decide: a PPM Assistant chat runs under its own
 * policy and an extension-bound chat under its tool policy, both fixed when the subprocess starts.
 * On success the chat's `liveMode` is the new mode, which is what Smart approvals read.
 */
async function followModeLive(id: string, entry: SessionEntry, mode: string): Promise<LiveModeSwitch | null> {
  if (entry.liveMode === undefined || targetMode(entry) === mode) return null;
  if (isAssistantSession(id, entry.projectPath) || boundPermissionModeFor(id, mode) !== null) return null;
  const provider = providerRegistry.get(entry.providerId);
  if (!provider?.setLivePermissionMode || !provider.hasStreamingSession?.(id)) return null;
  const switched = await provider.setLivePermissionMode(id, mode);
  if (!switched.ok) return switched;
  // Only while the same subprocess still runs: one that ended meanwhile took no mode. A provider
  // that stops the turn first keeps the old policy until then, and says when it is gone (`mode_applied`).
  if (entry.liveMode !== undefined) {
    if (switched.takesEffect === "safe_point") entry.pendingLiveMode = mode;
    else {
      entry.liveMode = mode;
      entry.pendingLiveMode = undefined;
    }
  }
  if (entry.restartWhy?.reason === "permission_mode") {
    // An earlier change that could not go live was waiting for an idle moment; this one did.
    entry.bindingRestartPending = false;
    entry.restartWhy = undefined;
  }
  return switched;
}

/** The mode a chat's live subprocess runs in, or will once a pending stop is over. */
const targetMode = (entry: SessionEntry): string | undefined => entry.pendingLiveMode ?? entry.liveMode;

/**
 * Put a chat's new permission mode in force (`chat-mode/chat-mode-change.ts` decides whether it
 * may change; this only carries it out). The mode is stored at once, so every later turn starts in
 * it; the open tabs are told, so their next message repeats it rather than sending their old mode
 * back. A live subprocess takes it live where its provider can (`followModeLive`), its running turn
 * included. One that cannot keeps the mode it started with, and is restarted the way a binding
 * change restarts it: at once when idle, else at its first idle moment.
 */
export async function applyChatPermissionMode(sessionId: string, mode: string): Promise<AppliedChatMode> {
  const id = resolveMigratedSession(sessionId);
  setSessionPermissionMode(id, mode);
  const entry = activeSessions.get(id);
  if (!entry) return { sessionId: id, restart: "none" };
  entry.permissionMode = mode;
  broadcast(id, { type: "permission_mode_changed", sessionId: id, mode });
  const provider = providerRegistry.get(entry.providerId);
  if (!provider?.hasStreamingSession?.(id) || targetMode(entry) === mode) return { sessionId: id, restart: "none" };
  const switched = await followModeLive(id, entry, mode);
  if (switched?.ok) return { sessionId: id, restart: "none", live: switched.takesEffect, ...(switched.waitingFor ? { waitingFor: switched.waitingFor } : {}) };
  return { sessionId: id, restart: restartForModeAtIdle(id, entry, mode) };
}

/**
 * A live subprocess that could not take a new mode keeps the one it started in, so it is restarted
 * the way a binding change restarts it: at once when idle, else at its first idle moment. `none`
 * when no subprocess runs any more (the next turn starts in the mode) or it already runs in it.
 */
function restartForModeAtIdle(id: string, entry: SessionEntry, mode: string): "none" | "now" | "after-turn" {
  const provider = providerRegistry.get(entry.providerId);
  if (!provider?.hasStreamingSession?.(id) || entry.liveMode === undefined || targetMode(entry) === mode) return "none";
  entry.bindingRestartPending = true;
  entry.restartWhy = {
    reason: "permission_mode",
    note: `Subprocess restarted: the chat's permission mode changed to ${mode}, the next message starts in it`,
  };
  restartForBindingIfIdle(id);
  return entry.bindingRestartPending ? "after-turn" : "now";
}

/**
 * The socket doors' half of {@link applyChatPermissionMode} for a mode already stored: switch the
 * live subprocess, or restart it at its first idle moment when it cannot switch.
 */
async function followModeOrRestart(id: string, entry: SessionEntry, mode: string): Promise<LiveModeSwitch | null> {
  const switched = await followModeLive(id, entry, mode);
  if (switched && !switched.ok) {
    const restart = restartForModeAtIdle(id, entry, mode);
    log.warn(`session=${id} mode ${mode} could not go live (${switched.reason}); restart ${restart}`);
  }
  return switched;
}

function restartForBindingIfIdle(sessionId: string): void {
  const entry = activeSessions.get(sessionId);
  if (!entry?.bindingRestartPending) return;
  // A message on its way in, or queued behind the turn that just ended, would be lost with the
  // subprocess; a waiting card would lose its question.
  const busy = entry.phase !== "idle" || !!entry.pendingApprovalEvent || (entry.approvalQueue?.length ?? 0) > 0
    || (entry.messagesArriving ?? 0) > 0 || entry.nextTurnOrigin !== undefined || hasBackgroundWork(sessionId)
    || providerTurnRunning(sessionId, entry);
  if (busy) return;
  entry.bindingRestartPending = false;
  const why = entry.restartWhy ?? {
    reason: "extension_binding",
    note: "Subprocess restarted: the extension that manages this chat changed its instructions, tools or policy, the next message starts under them",
  };
  entry.restartWhy = undefined;
  dropIdleSubprocess(sessionId, why.reason, why.note);
}

/**
 * The PPM Assistant's permission switches changed in a way a running subprocess cannot follow
 * (Edit/Write are offered when the CLI starts, and the mode's section is in its instructions):
 * every open Assistant chat restarts at its first idle moment, the same way a binding change
 * does — at once when idle, never in the middle of a turn, a card or background work. What the
 * mode decides per call (PPM's own cards, commands, the hard limits) has already changed.
 */
onAssistantSettingsSaved((before, after) => {
  if (!startupPermissionsChanged(before, after)) return;
  for (const [id, entry] of activeSessions) {
    if (!isAssistantSession(id, entry.projectPath)) continue;
    entry.bindingRestartPending = true;
    entry.restartWhy = {
      reason: "assistant_permissions",
      note: "Subprocess restarted: the Assistant's permission mode changed, the next message starts under it",
    };
    restartForBindingIfIdle(id);
  }
});

/**
 * A fresh registry entry for a session, with `client` attached, or socketless without one. A
 * session with a stored permission mode (a created session inherits its creator's) starts in it:
 * an entry is made again after cleanup or a restart, and without the stored mode the next turn
 * would fall back to the provider's default, which is usually the most permissive one.
 */
function createSessionEntry(sessionId: string, providerId: string, projectPath: string | undefined, projectName: string | undefined, client?: ChatWsSocket): SessionEntry {
  const storedMode = getStoredPermissionModeAnyAlias(sessionId);
  const entry: SessionEntry = {
    providerId,
    clients: new Set(client ? [client] : []),
    projectPath,
    projectName,
    pingIntervals: new Map(),
    phase: "idle",
    turnEvents: [],
    isStreamingActive: false,
    streamSeq: 0,
    teamWatchers: new Map(),
    teamNames: new Set(),
    compactStatus: null,
    model: getSessionModel(sessionId) ?? undefined,
    ...(storedMode ? { permissionMode: storedMode } : {}),
    ...(client ? {} : { socketless: true, idleSince: Date.now() }),
  };
  activeSessions.set(sessionId, entry);
  if (client) setupClientPing(entry, client);
  return entry;
}

/** A browser joined the session: from now on it is cleaned up as any browser-held session. */
function attachClient(entry: SessionEntry, ws: ChatWsSocket): void {
  entry.clients.add(ws);
  entry.socketless = undefined;
}

/**
 * The session's registry entry, created without a socket when there is none — the same entry a
 * browser connection creates, so a browser that connects later finds the live turn, its replay
 * and its phase exactly as if it had sent the message itself.
 */
export function ensureSessionEntry(sessionId: string, providerId: string, projectPath?: string, projectName?: string): SessionEntry {
  const existing = activeSessions.get(sessionId);
  if (existing) {
    if (projectPath && !existing.projectPath) existing.projectPath = projectPath;
    if (projectName && !existing.projectName) existing.projectName = projectName;
    return existing;
  }
  const entry = createSessionEntry(sessionId, providerId, projectPath, projectName);
  void detectImplicitTeam(sessionId);
  return entry;
}

/** One submission at a time per session, browser and server alike (see `withSessionLock`). */
const sessionLocks = new Map<string, Promise<void>>();

/**
 * Runs `fn` once every earlier submission to the same session has finished. Without it a browser
 * message and a message from another session arriving together could both see no consumer
 * running and start two runs of one session.
 */
export function withSessionLock<T>(sessionId: string, fn: () => Promise<T>): Promise<T> {
  const previous = sessionLocks.get(sessionId) ?? Promise.resolve();
  const run = previous.then(fn, fn);
  const tail = run.then(() => undefined, () => undefined);
  sessionLocks.set(sessionId, tail);
  void tail.then(() => { if (sessionLocks.get(sessionId) === tail) sessionLocks.delete(sessionId); });
  return run;
}

/** Sends the message to every connected device but `except`, as the `user_message` echo. */
export function echoUserMessage(entry: SessionEntry, content: string, opts: { except?: ChatWsSocket; clientMessageId?: string; imageCount: number }): void {
  const echo = JSON.stringify({
    type: "user_message",
    content,
    // Lets the other device tie this message to the `turn_started` it opens, too.
    ...(opts.clientMessageId ? { clientMessageId: opts.clientMessageId } : {}),
    imageCount: opts.imageCount,
    timestamp: new Date().toISOString(),
  });
  for (const client of [...entry.clients]) {
    if (client === opts.except) continue;
    try { client.send(echo); } catch { evictClient(entry, client); }
  }
}

export interface SubmitToSessionOpts {
  /**
   * `ws` for a browser send, `session` for one from another session's AI, or the door an
   * in-process caller of the chat socket named (`scheduler` for a script schedule).
   */
  origin: TraceOrigin;
  clientMessageId?: string;
  images?: Array<{ data: string; mediaType: string }>;
  imagePaths?: string[];
  priority?: "now" | "next" | "later";
  /** The socket that sent it; none for a server-originated message. */
  sender?: ChatWsSocket;
  /** When the message reached the server, for the time-to-first-event log. */
  receivedAt: number;
  /**
   * Whether a pending approval or question is answered "no" by this message. A person typing
   * instead of answering means that; a message from another session must never decide for the
   * person, so it waits behind the approval instead.
   */
  supersedePendingApproval: boolean;
  /**
   * Draw the message on every device showing the session once the provider has it — for a
   * message no device drew itself. Never before: a refused delivery must not leave a bubble.
   */
  echoOnHandOff?: boolean;
  /** The mode a turn this message starts runs in; the chat's sticky mode when absent. */
  permissionMode?: string;
  /** A PPM Assistant turn's extra context (see {@link TurnContext}). */
  turnContext?: TurnContext;
}

/** `newConsumer` when the message started the session's consumer rather than joining a live one. */
export type SubmitResult = { ok: true; delivered: SessionDelivery; newConsumer?: boolean } | { ok: false; error: string };

/**
 * What a follow-up handed to the live stream right now will do. Codex says for itself whether
 * it can steer; for Claude a turn waiting on the user or compacting reads its input stream only
 * once that is over.
 */
function followUpDelivery(sessionId: string, entry: SessionEntry): SessionDelivery {
  const provider = providerRegistry.get(entry.providerId) as { followUpDisposition?: (id: string) => SessionDelivery | null } | undefined;
  const told = provider?.followUpDisposition?.(sessionId);
  if (told) return told;
  if (entry.phase === "idle") return "started";
  if (entry.pendingApprovalEvent || entry.compactStatus === "compacting") return "queued";
  return "inserted";
}

/** How long a server-originated message waits for a starting or ending consumer to settle. */
const LIVE_STREAM_WAIT_MS = 30_000;
const LIVE_STREAM_POLL_MS = 25;

/**
 * Waits until the session either has no consumer or has one whose provider stream is live — the
 * two states in which a message is never dropped. False when neither came within the bound.
 */
async function awaitLiveStreamOrNone(sessionId: string, entry: SessionEntry): Promise<boolean> {
  const deadline = Date.now() + LIVE_STREAM_WAIT_MS;
  for (;;) {
    if (!entry.isStreamingActive) return true;
    const provider = providerRegistry.get(entry.providerId);
    // A provider that cannot say keeps the browser path's behaviour: trust the consumer.
    if (!provider?.hasStreamingSession || provider.hasStreamingSession(sessionId)) return true;
    if (Date.now() >= deadline) return false;
    await Bun.sleep(LIVE_STREAM_POLL_MS);
  }
}

/**
 * Hands an accepted message to the session: starts the persistent consumer when none is running
 * (resuming the session first), or pushes it into the live stream. The one path a browser message
 * and a server-originated one share; callers hold `withSessionLock`.
 */
export async function submitToSession(sessionId: string, entry: SessionEntry, content: string, opts: SubmitToSessionOpts): Promise<SubmitResult> {
  // User sent a message instead of answering a pending question/approval.
  // The SDK generator is blocked inside canUseTool awaiting that approval, so
  // it can't consume the pushed message — resolve the approval as skipped to
  // unblock it, then the follow-up message flows through normally.
  if (opts.supersedePendingApproval) supersedeApprovals(sessionId, entry);

  // A push the provider has no stream for goes nowhere. That happens while a consumer is still
  // opening its stream, or is on its way out. A server-originated message waits until either the
  // stream is up or the consumer is gone, then pushes or starts.
  if (!opts.sender && !(await awaitLiveStreamOrNone(sessionId, entry))) {
    return { ok: false, error: STILL_STARTING };
  }
  const handed = await handOffToSession(sessionId, entry, content, opts);
  if (handed !== "stream_closed") return handed;
  // The live stream closed between that check and the push (an idle release, the warm-idle cap,
  // a token rotation — none of them waits for this lock), so the message went nowhere. Once the
  // consumer has wound down it opens a turn of its own instead.
  if (!(await awaitLiveStreamOrNone(sessionId, entry))) return { ok: false, error: STILL_STARTING };
  const retried = await handOffToSession(sessionId, entry, content, opts);
  return retried === "stream_closed"
    ? { ok: false, error: "The session closed before it could take the message; try again in a moment" }
    : retried;
}

const STILL_STARTING = "The session is still starting; try again in a moment";

const echoHandedOff = (entry: SessionEntry, content: string, opts: SubmitToSessionOpts): void =>
  echoUserMessage(entry, content, {
    ...(opts.sender ? { except: opts.sender } : {}),
    ...(opts.clientMessageId ? { clientMessageId: opts.clientMessageId } : {}),
    imageCount: opts.images?.length ?? 0,
  });

/**
 * Starts a turn with the message, or pushes it into the live stream. `stream_closed` when the
 * provider had no stream left to take the push, so the message was not delivered.
 */
async function handOffToSession(sessionId: string, entry: SessionEntry, content: string, opts: SubmitToSessionOpts): Promise<SubmitResult | "stream_closed"> {
  const providerId = entry.providerId ?? providerRegistry.getDefault().id;
  const provider = providerRegistry.get(providerId);

  // Store user message for reconnect replay (turn_events includes only assistant events)
  entry.currentUserMessage = content;
  entry.currentClientMessageId = opts.clientMessageId;
  if (opts.sender) {
    entry.lastSender = opts.sender;
    // A tab that sends no id (an older bundle) must not inherit the previous sender's.
    entry.lastSenderClientId = opts.sender.data.clientId;
    // The user wrote from this tab: a manager's `open_for_user` opens there (and nowhere, for a tab
    // that sends no id). A script schedule's loopback socket is not the user and changes nothing.
    userDevices.fromChatSocket(sessionId, opts.sender.data, Date.now());
  } else {
    // The user is not at any PPM screen for this turn (Telegram, a watch, another session's AI):
    // the UI tools must answer "no device" rather than drive the screen the user last typed on,
    // which may be in another room.
    entry.lastSender = undefined;
    entry.lastSenderClientId = undefined;
  }
  // Only a message that opens a turn is timed; one typed mid-turn joins the running turn.
  if (!entry.isStreamingActive || entry.phase === "idle") {
    entry.turnRequestedAt = { at: opts.receivedAt, cold: !entry.isStreamingActive };
  }

  if (!entry.isStreamingActive) {
    // First message or post-crash recovery: start persistent consumer
    // Resume session in provider (can be slow on first call — sdkListSessions)
    if (provider && "resumeSession" in provider) {
      const t0 = Date.now();
      try {
        await (provider as any).resumeSession(sessionId);
      } catch (e) {
        // The message is dropped, as it was when this rejected out of the handler; this
        // names the session and provider that the socket dispatcher's catch cannot.
        log.error(`session=${sessionId} resume failed provider=${providerId}:`, e);
        return { ok: false, error: `Could not resume the session: ${(e as Error).message}` };
      }
      const elapsed = Date.now() - t0;
      if (elapsed > 500) {
        log.warn(`session=${sessionId} resumeSession took ${elapsed}ms`);
      }
    }
    if (entry.projectPath && provider && "ensureProjectPath" in provider) {
      (provider as any).ensureProjectPath(sessionId, entry.projectPath);
    }
    // Nothing below can refuse the message; the consumer has not started, so no event precedes it.
    if (opts.echoOnHandOff) echoHandedOff(entry, content, opts);

    entry.turnEvents = [];
    setPhase(sessionId, "initializing");

    const permMode = opts.permissionMode ?? entry.permissionMode;
    const msgModel = entry.model;
    let consumerStarted!: () => void;
    const started = new Promise<void>((resolve) => { consumerStarted = resolve; });
    entry.streamPromise = new Promise<void>((resolve) => {
      setTimeout(() => {
        const run = startSessionConsumer(sessionId, providerId, content, permMode, opts.images, msgModel, opts.imagePaths, opts.clientMessageId, opts.origin, opts.turnContext);
        // The consumer marks itself streaming before its first await: the lock may go now.
        consumerStarted();
        run.then(resolve, resolve);
      }, 0);
    });
    await started;
    return { ok: true, delivered: "started", newConsumer: true };
  }

  // Follow-up: push into existing generator via provider. A `later` message never joins the
  // running turn: the provider holds it until that turn is over.
  const disposition = followUpDelivery(sessionId, entry);
  const delivered: SessionDelivery = opts.priority === "later" && disposition === "inserted" ? "queued" : disposition;
  if (provider && "pushMessage" in provider) {
    const effort = getSessionEffort(sessionId) ?? undefined;
    const thinkingBudget = getSessionThinking(sessionId);
    try {
      const ctx = opts.turnContext;
      const pushed = await chatService.pushMessage(providerId, sessionId, content, {
        origin: opts.origin,
        priority: opts.priority ?? "next",
        images: opts.images,
        imagePaths: opts.imagePaths,
        ...(opts.clientMessageId ? { clientMessageId: opts.clientMessageId } : {}),
        ...(ctx?.channel ? { channel: ctx.channel } : {}),
        ...(ctx?.watchEvents?.length ? { watchEvents: ctx.watchEvents } : {}),
        ...(ctx?.wakeNews?.length ? { wakeNews: ctx.wakeNews } : {}),
        ...(ctx?.uiSummary ? { uiSummary: ctx.uiSummary } : {}),
        ...(entry.model ? { model: entry.model } : {}),
        ...(effort ? { effort } : {}),
        ...(thinkingBudget != null ? { thinkingBudget } : {}),
      });
      if (!pushed) return "stream_closed";
      if (opts.echoOnHandOff) echoHandedOff(entry, content, opts);
    } catch (e) {
      log.error(`session=${sessionId} follow-up failed provider=${providerId}:`, e);
      return { ok: false, error: `Could not deliver the message: ${(e as Error).message}` };
    }
  } else if (opts.origin === "session") {
    return { ok: false, error: `Provider "${providerId}" cannot take a message while a turn is running` };
  }
  // Clear turn events for new turn display + transition phase. A superseded approval was settled
  // before the push; one that filled during it is a live request and stays on screen. A message
  // from another session leaves a pending approval where it is: it waits behind it.
  entry.turnEvents = [];
  setPhase(sessionId, "thinking");
  log.debug(`session=${sessionId} follow-up pushed to generator`);
  return { ok: true, delivered };
}

/**
 * Chat WebSocket handler for Bun.serve().
 *
 * Session lifecycle: BE owns Claude connection. FE disconnect does NOT abort Claude.
 * Streaming runs in standalone async function, not tied to WS message handler.
 */
export const chatWebSocket = {
  open(ws: ChatWsSocket) {
    const { sessionId, projectName, providerHint } = ws.data;
    const session = chatService.getSession(sessionId);
    adoptProviderHint(sessionId, providerHint);
    const providerId = resolveStoredProvider(sessionId) ?? providerRegistry.getDefault().id;

    let projectPath: string | undefined;
    if (projectName) {
      try { projectPath = resolveChatProjectPath(projectName); } catch { reportUnregisteredProject(sessionId, projectName); }
    }
    if (session && !session.projectPath && projectPath) {
      session.projectPath = projectPath;
    }

    const existing = activeSessions.get(sessionId);
    if (existing) {
      // A message that arrived before `open` may have created this entry under a
      // provider guessed before the hint was stored. Nothing has run on it while it is
      // idle, so it can still follow the session's real owner.
      if (existing.phase === "idle" && existing.providerId !== providerId) existing.providerId = providerId;
      // FE reconnecting to existing session — clear cleanup timer
      if (existing.cleanupTimer) {
        clearTimeout(existing.cleanupTimer);
        existing.cleanupTimer = undefined;
      }
      // No longer idle: not a candidate for warm-idle eviction, and its subprocess is in
      // use again so the pending cache-expiry release must not fire under it.
      existing.idleSince = undefined;
      if (existing.cacheReleaseTimer) {
        clearTimeout(existing.cacheReleaseTimer);
        existing.cacheReleaseTimer = undefined;
      }
      if (projectPath) existing.projectPath = projectPath;
      if (projectName) existing.projectName = projectName;

      // Send state + turnEvents BEFORE joining clients Set (ordering matters)
      ws.send(JSON.stringify({
        type: "session_state",
        serverTime: Date.now(),
        sessionId,
        phase: existing.phase,
        // The last event number this session broadcast: a client holding the same number has
        // missed nothing, so its greeting does not need to reload history.
        streamSeq: existing.streamSeq,
        pendingApproval: existing.pendingApprovalEvent ?? null,
        sessionTitle: resolveDisplaySessionTitle(sessionId, existing.providerId, session?.title),
        compactStatus: existing.compactStatus ?? null,
        mcpNeedsAuth: existing.mcpNeedsAuth ?? [],
        model: resolveSessionModel(sessionId),
        effort: resolveSessionEffort(sessionId),
        effortStatus: resolveEffortStatus(sessionId, existing),
        thinking: resolveSessionThinkingEnabled(sessionId),
        promptCache: promptCacheSnapshot(sessionId, existing),
        turnStop: existing.phase === "idle" ? lastTurnStop(sessionId) : null,
        suggestion: suggestionForGreeting(sessionId, existing.phase),
        aiApproved: aiApprovedMarks(sessionId),
        ...greetingPermission(sessionId, existing.providerId),
        turnBindings: existing.turnBindings ?? [],
      }));

      // If actively streaming, send buffered turn events for reconnect sync
      if (existing.phase !== "idle") {
        sendTurnEvents(sessionId, ws);
      }

      // NOW add to clients Set + set up ping
      attachClient(existing, ws);
      setupClientPing(existing, ws);

      // A team created in an earlier turn (or before a server restart) leaves no
      // live event to replay — re-attach from disk so the UI comes back.
      void detectImplicitTeam(sessionId);

      // Async: resolve title from SDK if in-memory title is generic (DB title takes priority)
      if (isGenericSessionTitle(session?.title, existing.providerId)) {
        if (existing.providerId === "antigravity") {
          const title = resolveDisplaySessionTitle(sessionId, existing.providerId, session?.title);
          if (title) {
            broadcast(sessionId, { type: "title_updated", title });
            if (session) session.title = title;
          }
        } else {
          sdkListSessions({ dir: projectPath, limit: 50 }).then((sessions) => {
            const found = sessions.find((s) => s.sessionId === sessionId);
            const dbTitle = getSessionTitle(found?.sessionId ?? sessionId);
            const title = dbTitle ?? found?.customTitle ?? found?.summary;
            if (title) {
              broadcast(sessionId, { type: "title_updated", title });
              if (session) session.title = title;
            }
          }).catch(() => {});
        }
      }
      log.debug(`session=${sessionId} FE reconnected (phase=${existing.phase}, clients=${existing.clients.size})`);
      return;
    }

    // New session entry
    createSessionEntry(sessionId, providerId, projectPath, projectName, ws);

    // Resuming a session whose team already exists on disk (server restart, or a
    // team created many turns ago) — re-attach the watcher.
    void detectImplicitTeam(sessionId);

    ws.send(JSON.stringify({
      type: "session_state",
      serverTime: Date.now(),
      sessionId,
      phase: "idle",
      streamSeq: activeSessions.get(sessionId)?.streamSeq ?? 0,
      pendingApproval: null,
      sessionTitle: resolveDisplaySessionTitle(sessionId, providerId, session?.title),
      compactStatus: null,
      model: resolveSessionModel(sessionId),
      turnStop: lastTurnStop(sessionId),
      suggestion: suggestionForGreeting(sessionId, "idle"),
      aiApproved: aiApprovedMarks(sessionId),
      ...greetingPermission(sessionId, providerId),
    }));

    // Async: resolve title from SDK if in-memory title is generic (DB title takes priority)
    if (isGenericSessionTitle(session?.title, providerId)) {
      if (providerId === "antigravity") {
        const title = resolveDisplaySessionTitle(sessionId, providerId, session?.title);
        if (title) {
          broadcast(sessionId, { type: "title_updated", title });
          if (session) session.title = title;
        }
      } else {
        sdkListSessions({ dir: projectPath, limit: 50 }).then((sessions) => {
          const found = sessions.find((s) => s.sessionId === sessionId);
          const dbTitle = getSessionTitle(found?.sessionId ?? sessionId);
          const title = dbTitle ?? found?.customTitle ?? found?.summary;
          if (title) {
            broadcast(sessionId, { type: "title_updated", title });
            if (session) session.title = title;
          }
        }).catch(() => {});
      }
    }
  },

  async message(ws: ChatWsSocket, msg: string | ArrayBuffer | Uint8Array) {
    const { sessionId } = ws.data;
    const text =
      typeof msg === "string" ? msg : new TextDecoder().decode(msg as ArrayBuffer);

    let parsed: ChatWsClientMessage;
    try {
      parsed = JSON.parse(text) as ChatWsClientMessage;
    } catch {
      ws.send(JSON.stringify({ type: "error", message: "Invalid JSON" }));
      return;
    }

    // A device answering an AI tab tool (see deliverToChattingDevice). Settles only a call
    // pending for this very session; anything else is dropped without a reply.
    if (parsed.type === "tab_open_result") {
      const result = parseTabOpenResult(parsed);
      if (result) tabOpenBroker.settle(sessionId, result);
      return;
    }
    // The same for the PPM Assistant's UI tools.
    if (parsed.type === "assistant_ui_result") {
      const result = parseAssistantUiResult(parsed);
      if (result) assistantUiBroker.settle(sessionId, result);
      return;
    }

    // Reject invalid references before creating entries, changing model or resolving approval.
    if (parsed.type === "message" && parsed.replyTo != null) {
      const clientMessageId = typeof parsed.clientMessageId === "string" && parsed.clientMessageId.length <= 128 ? parsed.clientMessageId : undefined;
      const reply = validateReply(parsed.replyTo);
      const expectedProvider = activeSessions.get(sessionId)?.providerId
        ?? chatService.getSession(sessionId)?.providerId ?? getSessionProvider(sessionId) ?? providerRegistry.getDefault().id;
      if (!reply || reply.sessionId !== sessionId || reply.providerId !== expectedProvider) {
        ws.send(JSON.stringify({ type: "message_rejected", clientMessageId, content: parsed.content, replyTo: reply, message: "Invalid reply reference for this session" }));
        return;
      }
      const slash = typeof parsed.content === "string" ? parsed.content.trimStart().match(/^\/(\S+)/) : null;
      if (slash) {
        const { isPpmHandled } = await import("../../services/slash-discovery/index.ts");
        if (isPpmHandled(slash[1]!)) {
          ws.send(JSON.stringify({ type: "message_rejected", clientMessageId, content: parsed.content, replyTo: reply, message: "Cancel reply before running a built-in command" }));
          return;
        }
      }
      parsed.replyTo = reply;
    }

    // Turn references are checked here, where the browser's own fields arrive; only what passes
    // is encoded into the message and granted to this session's AI (see recordTurnGrants below).
    // An empty list is a composer with no chips, not a malformed reference.
    if (parsed.type === "message" && Array.isArray(parsed.turnRefs) && parsed.turnRefs.length === 0) parsed.turnRefs = null;
    if (parsed.type === "message" && parsed.turnRefs != null) {
      const projectNames = new Set(configService.get("projects").map((p) => p.name));
      const refs = validateTurnRefs(parsed.turnRefs, (name) => projectNames.has(name));
      if (!refs) {
        const clientMessageId = typeof parsed.clientMessageId === "string" && parsed.clientMessageId.length <= 128 ? parsed.clientMessageId : undefined;
        ws.send(JSON.stringify({ type: "message_rejected", clientMessageId, content: parsed.content, replyTo: parsed.replyTo ?? null, turnRefs: null, message: "Invalid turn reference" }));
        return;
      }
      // A built-in command never reaches the AI, so references sent with it would be granted
      // for nothing; handed back like a reply is, so the composer can show them again.
      const slash = typeof parsed.content === "string" ? parsed.content.trimStart().match(/^\/(\S+)/) : null;
      if (slash) {
        const { isPpmHandled } = await import("../../services/slash-discovery/index.ts");
        if (isPpmHandled(slash[1]!)) {
          const clientMessageId = typeof parsed.clientMessageId === "string" && parsed.clientMessageId.length <= 128 ? parsed.clientMessageId : undefined;
          ws.send(JSON.stringify({ type: "message_rejected", clientMessageId, content: parsed.content, replyTo: parsed.replyTo ?? null, turnRefs: refs, message: "Remove turn references before running a built-in command" }));
          return;
        }
      }
      parsed.turnRefs = refs;
    }

    // Task references arrive as ids alone. Checked for shape here; read from the store and checked
    // against this chat's project below, once the session's entry is known.
    if (parsed.type === "message" && Array.isArray(parsed.taskRefs) && parsed.taskRefs.length === 0) parsed.taskRefs = null;
    let taskIds: string[] | null = null;
    if (parsed.type === "message" && parsed.taskRefs != null) {
      const clientMessageId = typeof parsed.clientMessageId === "string" && parsed.clientMessageId.length <= 128 ? parsed.clientMessageId : undefined;
      taskIds = validateTaskIds(parsed.taskRefs);
      const slash = typeof parsed.content === "string" ? parsed.content.trimStart().match(/^\/(\S+)/) : null;
      const builtin = slash ? (await import("../../services/slash-discovery/index.ts")).isPpmHandled(slash[1]!) : false;
      if (!taskIds || builtin) {
        ws.send(JSON.stringify({
          type: "message_rejected", clientMessageId, content: parsed.content, replyTo: parsed.replyTo ?? null, turnRefs: parsed.turnRefs ?? null,
          message: taskIds ? "Remove the task before running a built-in command" : "Invalid task reference",
        }));
        return;
      }
    }

    let entry = activeSessions.get(sessionId);

    // Auto-create entry if missing — handles: message before open (Bun race), or session cleaned up
    if (!entry) {
      const { projectName: pn, providerHint } = ws.data;
      // Same order as open(): a message can beat it here (the Bun race above), and
      // without the hint a new claude session on a codex-default install would run
      // its first turn through codex.
      adoptProviderHint(sessionId, providerHint);
      const pid = resolveStoredProvider(sessionId) ?? providerRegistry.getDefault().id;
      let pp: string | undefined;
      if (pn) { try { pp = resolveChatProjectPath(pn); } catch { reportUnregisteredProject(sessionId, pn); } }
      entry = createSessionEntry(sessionId, pid, pp, pn, ws);
      log.info(`session=${sessionId} auto-created entry in message handler`);
    }

    // Ensure ws is in clients set
    if (!entry.clients.has(ws)) {
      attachClient(entry, ws);
    }

    const providerId = entry.providerId ?? providerRegistry.getDefault().id;

    // Client-initiated handshake — FE sends "ready" after onopen.
    // Re-send status so tunnel connections (Cloudflare) that missed the
    // open-handler message still get connected/status confirmation.
    if (parsed.type === "ready" || parsed.type === "resync") {
      ws.send(JSON.stringify({
        type: "session_state",
        serverTime: Date.now(),
        sessionId,
        phase: entry.phase,
        streamSeq: entry.streamSeq,
        pendingApproval: entry.pendingApprovalEvent ?? null,
        sessionTitle: resolveDisplaySessionTitle(sessionId, entry.providerId, chatService.getSession(sessionId)?.title),
        compactStatus: entry.compactStatus ?? null,
        mcpNeedsAuth: entry.mcpNeedsAuth ?? [],
        model: resolveSessionModel(sessionId),
        effort: resolveSessionEffort(sessionId),
        effortStatus: resolveEffortStatus(sessionId, entry),
        thinking: resolveSessionThinkingEnabled(sessionId),
        promptCache: promptCacheSnapshot(sessionId, entry),
        turnStop: entry.phase === "idle" ? lastTurnStop(sessionId) : null,
        suggestion: suggestionForGreeting(sessionId, entry.phase),
        aiApproved: aiApprovedMarks(sessionId),
        turnBindings: entry.turnBindings ?? [],
        boundPermissionMode: boundPermissionModeFor(sessionId, entry.permissionMode),
      }));
      if (entry.phase !== "idle") {
        sendTurnEvents(sessionId, ws);
      }
      // Replay background-shell registry so a reconnecting client repopulates its bar.
      const shells = backgroundShellRegistry.list(sessionId);
      if (shells.length > 0) {
        ws.send(JSON.stringify({ type: "background_registry", sessionId, shells }));
      }
      return;
    }

    if (parsed.type === "message") {
      // Taken before any awaited work below (slash rewrites, resume), which is part of the wait.
      const messageReceivedAt = Date.now();
      // Images count as content: a message may carry only a picture, with nothing typed.
      const hasInlineImages = Array.isArray((parsed as { images?: unknown }).images)
        && ((parsed as { images: unknown[] }).images.length > 0);
      if (typeof parsed.content !== "string" || (!parsed.content.trim() && !hasInlineImages)) {
        ws.send(JSON.stringify({ type: "error", message: "Message content is required" }));
        return;
      }
      const imageError = messageImagesError(parsed.images);
      if (imageError) {
        ws.send(JSON.stringify({ type: "error", message: imageError }));
        return;
      }
      const provider = providerRegistry.get(providerId);
      // A provider that cannot take a message mid-turn would drop it, so the sender is told
      // instead. The message still answers a pending approval, as it does for every provider.
      if (entry.isStreamingActive && !(provider && "pushMessage" in provider)) {
        supersedeApprovals(sessionId, entry);
        ws.send(JSON.stringify({
          type: "error",
          message: "This provider can't take a message while it's working. Wait for the reply, or press Stop.",
        }));
        return;
      }

      // Store permission mode — sticky for this session. A socket that is not a person's (a script
      // schedule's loopback, a non-viewer) gives a chat its mode only when it opens the chat: stored
      // into a chat that already has one, it would reach the user's tab with the next greeting
      // (`storedPermissionToAdopt`), and the user's next message would carry it into the running turn
      // with nobody having chosen it. Such a message runs in the chat's own mode instead.
      if (parsed.permissionMode && !byPersonOnSocket(ws) && !opensChat(sessionId, entry)) {
        log.info(`session=${sessionId} kept its own mode: a message from ${ws.data.origin ?? "a non-viewer socket"} carried ${parsed.permissionMode}`);
      } else if (parsed.permissionMode) {
        entry.permissionMode = parsed.permissionMode;
        // Every chat keeps the mode the user picked, rather than this socket alone: a design
        // session runs callers that pass none (CLI, scheduler) in it, and a message the PPM
        // Assistant sends into the chat runs in it — the approval card says so.
        if (VALID_PERMISSION_MODES.includes(parsed.permissionMode as typeof VALID_PERMISSION_MODES[number])) {
          try { setSessionPermissionMode(sessionId, parsed.permissionMode); } catch (e) {
            log.warn(`session=${sessionId} could not save permission mode: ${(e as Error).message}`);
          }
          // A subprocess already running follows the mode the chat now has, before the message
          // reaches it, so the turn it joins or opens is decided in that mode — when a person picked
          // it. A socket a server door opened (a script schedule's `ctx.ai.chat`) or a non-viewer one
          // never moves a running turn: the mode it carries is not the user's choice.
          if (byPersonOnSocket(ws)) await followModeOrRestart(sessionId, entry, parsed.permissionMode);
        }
      }
      // Store model override — sticky for this session
      if (parsed.model) {
        entry.model = parsed.model;
        setSessionModel(sessionId, parsed.model);
      }
      // Effort/thinking picked on a draft chat (before the WS existed) ride along on the
      // first message so they persist like the model does. Reject invalid effort ("extra").
      if (parsed.effort && VALID_EFFORT_VALUES.includes(parsed.effort as typeof VALID_EFFORT_VALUES[number])) {
        setSessionEffort(sessionId, parsed.effort);
      }
      if (typeof parsed.thinking === "boolean") {
        setSessionThinking(sessionId, parsed.thinking ? THINKING_ADAPTIVE : 0);
      }

      // The browser's own id for this message, handed back on the `turn_started` it opens.
      const clientMessageId = typeof parsed.clientMessageId === "string" && parsed.clientMessageId.length <= 128
        ? parsed.clientMessageId : undefined;
      // The task block is the server's: each id is read from the store and must be this chat's
      // project's (any project for the PPM Assistant). A refusal sends nothing, so the user is never
      // left thinking the AI was told which task they meant.
      let taskRefs: TaskReference[] | null = null;
      if (taskIds) {
        const { resolveTaskRefs } = await import("../../services/ppm-tasks/task-chat-ref.ts");
        const resolved = await resolveTaskRefs(taskIds, isAssistantSession(sessionId, entry.projectPath)
          ? { anyProject: true } : { anyProject: false, projectPath: entry.projectPath });
        if (!resolved.ok) {
          ws.send(JSON.stringify({ type: "message_rejected", clientMessageId, content: parsed.content, replyTo: parsed.replyTo ?? null, turnRefs: parsed.turnRefs ?? null, message: resolved.error }));
          return;
        }
        taskRefs = resolved.refs;
      }
      const delivered = await deliverUserMessage(sessionId, entry, parsed.content, {
        origin: "ws",
        sender: ws,
        images: parsed.images,
        imagePaths: parsed.imagePaths,
        replyTo: parsed.replyTo ?? undefined,
        turnRefs: parsed.turnRefs ?? null,
        taskRefs,
        priority: parsed.priority,
        uiSummary: (parsed as { uiSummary?: UiSummary }).uiSummary,
        receivedAt: messageReceivedAt,
        ...(clientMessageId ? { clientMessageId } : {}),
        // An in-process caller (a script schedule) reaches this handler with `ws.data.origin` set.
        ...(ws.data.origin ? { traceOrigin: ws.data.origin } : {}),
      });
      // A message the session could not take (a resume that failed, a chat closed because the
      // extension that bound it was removed) says why on the device that sent it.
      if (!delivered.ok) {
        try { ws.send(JSON.stringify({ type: "error", message: delivered.error })); } catch { evictClient(entry, ws); }
      }
    } else if (parsed.type === "set_model") {
      // Persist per-session model override. If an idle subprocess is alive,
      // abort it so the next message recreates the query with the new model
      // (history preserved via the resume path). No-op if already streaming.
      if (!parsed.model || typeof parsed.model !== "string") {
        ws.send(JSON.stringify({ type: "error", message: "model is required" }));
        return;
      }
      entry.model = parsed.model;
      setSessionModel(sessionId, parsed.model);
      // Its levels and limits were the old model's; the settings files stand in until the next turn asks.
      entry.effortStatus = undefined;
      const provider = providerRegistry.get(providerId);
      const hasLiveStream = provider?.hasStreamingSession?.(sessionId) ?? false;
      // Only abort when idle between turns — never interrupt an active turn.
      // Aborting the idle-but-alive subprocess forces the next message to take
      // the resume path, recreating the query with the new model.
      if (hasLiveStream && entry.phase === "idle") {
        chatService.abortQuery(providerId, sessionId, "set_model", "ws");
      }
      log.info(`session=${sessionId} model switched to ${parsed.model}`);
      ws.send(JSON.stringify({
        type: "session_state",
        serverTime: Date.now(),
        sessionId,
        phase: entry.phase,
        streamSeq: entry.streamSeq,
        pendingApproval: entry.pendingApprovalEvent ?? null,
        sessionTitle: chatService.getSession(sessionId)?.title || null,
        compactStatus: entry.compactStatus ?? null,
        mcpNeedsAuth: entry.mcpNeedsAuth ?? [],
        model: resolveSessionModel(sessionId),
        effort: resolveSessionEffort(sessionId),
        effortStatus: resolveEffortStatus(sessionId, entry),
        thinking: resolveSessionThinkingEnabled(sessionId),
      }));
    } else if (parsed.type === "set_effort") {
      // Per-session effort override. Reject anything outside the SDK enum — notably
      // "extra" (UI label maps to "xhigh"), which would crash the CLI subprocess.
      if (!parsed.effort || !VALID_EFFORT_VALUES.includes(parsed.effort as typeof VALID_EFFORT_VALUES[number])) {
        ws.send(JSON.stringify({ type: "error", message: `effort must be one of: ${VALID_EFFORT_VALUES.join(", ")}` }));
        return;
      }
      setSessionEffort(sessionId, parsed.effort);
      const provider = providerRegistry.get(providerId);
      // Abort only when idle-but-alive so the next turn recreates the query with the new
      // effort (mirror set_model); never interrupt an active turn.
      if ((provider?.hasStreamingSession?.(sessionId) ?? false) && entry.phase === "idle") {
        chatService.abortQuery(providerId, sessionId, "set_effort", "ws");
      }
      log.info(`session=${sessionId} effort switched to ${parsed.effort}`);
      ws.send(JSON.stringify({
        type: "session_state",
        serverTime: Date.now(),
        sessionId,
        phase: entry.phase,
        streamSeq: entry.streamSeq,
        pendingApproval: entry.pendingApprovalEvent ?? null,
        sessionTitle: chatService.getSession(sessionId)?.title || null,
        compactStatus: entry.compactStatus ?? null,
        mcpNeedsAuth: entry.mcpNeedsAuth ?? [],
        model: resolveSessionModel(sessionId),
        effort: resolveSessionEffort(sessionId),
        effortStatus: resolveEffortStatus(sessionId, entry),
        thinking: resolveSessionThinkingEnabled(sessionId),
      }));
    } else if (parsed.type === "set_thinking") {
      // Per-session thinking toggle. ON = adaptive (model picks depth, guided by effort),
      // OFF = 0 (explicit, overrides provider config). Abort idle like set_model.
      setSessionThinking(sessionId, parsed.enabled ? THINKING_ADAPTIVE : 0);
      const provider = providerRegistry.get(providerId);
      if ((provider?.hasStreamingSession?.(sessionId) ?? false) && entry.phase === "idle") {
        chatService.abortQuery(providerId, sessionId, "set_thinking", "ws");
      }
      log.info(`session=${sessionId} thinking ${parsed.enabled ? "on" : "off"}`);
      ws.send(JSON.stringify({
        type: "session_state",
        serverTime: Date.now(),
        sessionId,
        phase: entry.phase,
        streamSeq: entry.streamSeq,
        pendingApproval: entry.pendingApprovalEvent ?? null,
        sessionTitle: chatService.getSession(sessionId)?.title || null,
        compactStatus: entry.compactStatus ?? null,
        mcpNeedsAuth: entry.mcpNeedsAuth ?? [],
        model: resolveSessionModel(sessionId),
        effort: resolveSessionEffort(sessionId),
        effortStatus: resolveEffortStatus(sessionId, entry),
        thinking: resolveSessionThinkingEnabled(sessionId),
      }));
    } else if (parsed.type === "suggestion_feedback") {
      if (typeof parsed.id === "string" && (parsed.action === "used" || parsed.action === "dismissed")) {
        nextMessageSuggestions()?.feedback(parsed.id, parsed.action);
      }
    } else if (parsed.type === "set_permission_mode") {
      // The mode picker: the chat takes the mode now, a running turn included, rather than with
      // the next message. The user's own pick, so it needs no card, as a message carrying it
      // never did. A PPM Assistant chat runs under its own setting and ignores it.
      const mode = parsed.mode;
      if (typeof mode !== "string" || !VALID_PERMISSION_MODES.includes(mode as typeof VALID_PERMISSION_MODES[number])) return;
      // Only a person's tab picks a chat's mode; a script's loopback socket or a non-viewer cannot.
      if (!byPersonOnSocket(ws)) return;
      if (isAssistantSession(sessionId, entry.projectPath)) return;
      entry.permissionMode = mode;
      try { setSessionPermissionMode(sessionId, mode); } catch (e) {
        log.warn(`session=${sessionId} could not save permission mode: ${(e as Error).message}`);
        return;
      }
      // The chat's other devices take the pick over, so their next message does not undo it.
      const changed = JSON.stringify({ type: "permission_mode_changed", sessionId, mode });
      for (const client of entry.clients) {
        if (client === ws) continue;
        try { client.send(changed); } catch { evictClient(entry, client); }
      }
      const switched = await followModeOrRestart(sessionId, entry, mode);
      if (switched) log.info(`session=${sessionId} mode picked in the UI: ${mode} ${switched.ok ? `(${switched.takesEffect})` : `not live: ${switched.reason}`}`);
    } else if (parsed.type === "cancel") {
      // Fully teardown streaming session — user must resume to continue
      cancelTurnCore(sessionId, entry, "ws", ws.data.origin);
    } else if (parsed.type === "kill_background_shell") {
      // Kill via the AI: enqueue an instruction so the model calls KillShell.
      // Cross-platform and safe (no OS-PID guessing). Runs when the AI is idle
      // between turns, so the UI shows a "stopping" state until then.
      const shellId = parsed.shellId;
      const shell = backgroundShellRegistry.get(sessionId, shellId);
      // Ignore if unknown or already stopping/stopped (avoids duplicate KillShell turns).
      if (!shell || shell.status !== "running") return;
      backgroundShellRegistry.setStatus(sessionId, shellId, "stopping");
      broadcastBackgroundRegistry(sessionId);
      const provider = providerRegistry.get(providerId);
      const instruction = `Call the KillShell tool with task_id "${shellId}" to stop that background command, then reply with just "Stopped.".`;
      if (!entry.isStreamingActive || entry.phase === "idle") {
        entry.turnRequestedAt = { at: Date.now(), cold: !entry.isStreamingActive };
      }
      if (!entry.isStreamingActive) {
        if (provider && "resumeSession" in provider) {
          try {
            await (provider as any).resumeSession(sessionId);
          } catch (e) {
            log.error(`session=${sessionId} resume failed provider=${providerId} (kill_background_shell shellId=${shellId}):`, e);
            return;
          }
        }
        if (entry.projectPath && provider && "ensureProjectPath" in provider) {
          (provider as any).ensureProjectPath(sessionId, entry.projectPath);
        }
        entry.turnEvents = [];
        setPhase(sessionId, "initializing");
        const permMode = entry.permissionMode;
        const msgModel = entry.model;
        entry.streamPromise = new Promise<void>((resolve) => {
          setTimeout(() => {
            startSessionConsumer(sessionId, providerId, instruction, permMode, undefined, msgModel).then(resolve, resolve);
          }, 0);
        });
      } else if (provider && "pushMessage" in provider) {
        try {
          await chatService.pushMessage(providerId, sessionId, instruction, { priority: "next", origin: "ws" });
        } catch (e) {
          log.error(`session=${sessionId} follow-up failed provider=${providerId} (kill_background_shell shellId=${shellId}):`, e);
          return;
        }
        // The user's instruction is in: a session-tool wait the chat stands in ends, or it would
        // sit unread until the wait ran out.
        collabWaits.interruptWaiter(sessionId, { kind: "user" });
        // A waiting card stays: the instruction queues behind it, and the card is still answerable.
        entry.turnEvents = [];
        // The instruction answers no approval, so one on screen stays there: emptying the slot
        // would leave the provider waiting on a request no device can answer.
        setPhase(sessionId, "thinking");
      }
      log.info(`session=${sessionId} kill_background_shell requested shellId=${shellId}`);
    } else if (parsed.type === "approval_response") {
      const requestId = typeof parsed.requestId === "string" ? parsed.requestId : "";
      // PPM's own approvals (database changes, session tools' cards) are answered over HTTP,
      // never here: an older bundle's generic Allow carries no password and must not clear them.
      if (ppmApprovals.has(requestId)) return;
      const { data, answersById } = parsed as { data?: unknown; answersById?: unknown };
      const answer: ApprovalAnswer = {
        approved: parsed.approved === true,
        // "Approve this kind next time" counts only from a person's tab, never a script's loopback socket.
        ...(parsed.remember === true && byPersonOnSocket(ws) ? { remember: true } : {}),
        // Coerced against the card's own questions in answerApprovalCore; anything else is dropped there.
        ...(answersById && typeof answersById === "object" ? { answersById: answersById as Record<string, string[]> } : { answers: data }),
      };
      const outcome = answerApprovalCore(sessionId, entry, requestId, answer, "ws");
      // A person answering the chat's own card from this tab: a manager's `open_for_user` opens here.
      if (outcome === "answered") userDevices.fromChatSocket(sessionId, ws.data, Date.now());
      if (outcome === "stale") {
        const stale: ApprovalStaleMessage = { type: "approval_stale", requestId, message: APPROVAL_NO_LONGER_VALID_MESSAGE };
        try { ws.send(JSON.stringify(stale)); } catch { /* socket gone */ }
      }
    }
  },

  close(ws: ChatWsSocket) {
    const { sessionId } = ws.data;
    const entry = activeSessions.get(sessionId);
    if (!entry) return;

    // Remove from clients Set + clear per-client ping
    evictClient(entry, ws);
    log.debug(`session=${sessionId} FE disconnected (phase=${entry.phase}, clients=${entry.clients.size})`);

    if (entry.clients.size === 0) {
      // No clients listening anymore. The streaming query is NOT torn down here: a
      // disconnect is usually a refresh, a phone switching apps or a laptop sleeping,
      // and the client is back within seconds. Killing the subprocess on the spot forces
      // the next message down the resume path, which replays the whole transcript and
      // re-picks an account — on a large session that turns a cache read into a full
      // cache write. The cleanup timer does the teardown once the session is genuinely
      // abandoned (see startCleanupTimer), and enforceWarmIdleCap bounds how many
      // subprocesses may wait out that timer at once.
      entry.idleSince = Date.now();
      startCleanupTimer(sessionId);
      scheduleSubprocessRelease(sessionId);
      enforceWarmIdleCap();
    }
  },
};
