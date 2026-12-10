import type {
  AIProvider,
  Session,
  SessionConfig,
  SessionInfo,
  ChatEvent,
  ChatMessage,
  ModelOption,
  OneShotInput,
  OneShotResult,
  SendMessageOpts,
  UsageInfo,
  LiveModeSwitch,
} from "../provider.interface.ts";
import { stderrReason, type ProviderProbeResult } from "../provider-probe.ts";
import { configService } from "../../services/config.service.ts";
import { withSharedContext } from "../../shared/provider-context.ts";
import { setSessionMetadata, getSessionProjectPath, setSessionProvider, setSessionCodexAccount, getSessionCodexAccount, getSessionTitles, insertTurnUsage } from "../../services/db.service.ts";
import {
  resolveCodexAccountForSession,
  codexLoginForListing,
  type CodexListingLogin,
  getCodexAccount,
  listCodexAccounts,
  peekCodexAccount,
  selectCodexAccount,
  getAllCodexUsages,
  getCodexAccountUsage,
  codexUsageLevel,
  type CodexAccount,
  CodexDailyGuardError,
  CodexSignedOutError,
} from "../../services/codex-account.service.ts";
import { dailyGuardMessage, dailyGuardState } from "../../shared/codex-daily-guard.ts";
import { isCodexAccountUsageLimited, markCodexAccountUsageLimited } from "../../services/codex-account-cooldown.ts";
import { isCodexUsageLimit, codexErrorMessage, parseCodexUsageLimitReset } from "./codex-usage-limit.ts";
import { isCodexAuthFailure, codexErrorText, codexSignedOutMessage } from "./codex-auth-failure.ts";
import {
  isCodexAccountAuthFailed, markCodexAccountAuthFailed, clearCodexAccountAuthFailure,
} from "../../services/codex-account-auth-state.ts";
import { killProcessTree } from "../../services/windows-process-tree.ts";
import { holdTokens } from "../../services/mcp-session-tokens.ts";
import { homedir } from "node:os";
import { basename, join } from "node:path";
import { CodexJsonRpcClient, CHAT_INITIALIZE_TIMEOUT_MS, CONTROL_REQUEST_TIMEOUT_MS, codexCommand } from "./codex-jsonrpc-client.ts";
import { assistantTurnPolicy, isUncheckedBypass, permissionModeToCodex, type CodexPermission } from "./codex-permission-map.ts";
import { atSafePoint, codexTurnPolicy, needsRespawnForMode, type CodexTurnPolicy } from "./codex-mode-switch.ts";
import { hardLimitsInBypass } from "../../services/smart-approval/hard-limits-in-bypass.ts";
import { codexAssistantApprovalAnswer } from "./codex-assistant-command-unwrap.ts";
import { assistantMayActOnOwn, logAssistantDecision, recordAssistantAutoAllow } from "../../services/assistant/assistant-shell-decision.ts";
import { assistantWritableRoots } from "../../services/assistant/assistant-tool-policy.ts";
import {
  assistantMcpEnv, buildThreadParams, dbToolsMcpEnv, designMcpEnv, joinDeveloperInstructions, requestWithInstructionsFallback, RequiredInstructionsError,
  sessionCollabMcpEnv, tabToolsMcpEnv, type CodexAssistantSession, type CodexThreadParams,
} from "./codex-thread-params.ts";
import { planAssistantCodexMcp, readCodexMcpServerNames } from "./codex-assistant-mcp-guard.ts";
import { planAssistantCodexSkills } from "./codex-assistant-skills.ts";
import { assistantSpawnHome } from "./codex-assistant-home.ts";
import { codexMcpApproval, codexMcpApprovalResponse, type CodexMcpApproval } from "./codex-mcp-approval.ts";
import type { SessionCollabMcpAccess } from "../../services/session-collab/session-collab-tool.ts";
import type { DesignMcpAccess } from "../../services/design/mcp/design-mcp-tool.ts";
import type { TabToolsMcpAccess } from "../../services/tab-tools-mcp/tab-tools-mcp-tool.ts";
import type { DbToolsMcpAccess } from "../../services/db-ai-tools/db-ai-tools-tool.ts";
import { mapCodexEvent, newCodexTurnText, parseTokenUsage, type CodexTurnText } from "./codex-event-mapper.ts";
import { recordFileChangeBaselines } from "./codex-file-baselines.ts";
import { subagentCardId } from "./codex-subagent-thread.ts";
import { threadIdFromNotification } from "./codex-notification-thread.ts";
import { decisionFor, isApprovalMethod, type ApprovalMethod } from "./codex-approval-decision.ts";
import { parseModelList } from "./codex-model-parser.ts";
import { getOrFetchUsage, registerUsageSource } from "../../services/provider-usage/usage-registry.ts";
import { codexUsageSource } from "./codex-usage-source.ts";
import { AMBIENT_ACCOUNT_KEY } from "../../services/provider-usage/usage-source.ts";
import { redactFields, redactTruncate } from "./codex-redact.ts";
import { normalizeCodexQuestions } from "../../shared/approval-questions.ts";
import { buildUserInputResponse } from "./codex-user-input.ts";
import { assistantShellEnv } from "../../services/assistant/assistant-shell-env.ts";
import { approvalInput, approvalToolLabel } from "./codex-approval-input.ts";
import { localizeRollout } from "./codex-rollout-transfer.ts";
import { getRolloutMessagesAsync } from "./codex-history-async.ts";
import { codexCompleteOnce } from "./codex-complete-once.ts";
import { OneShotError } from "../one-shot-error.ts";
import { getPpmDir } from "../../services/ppm-dir.ts";
import { mkdirSync } from "node:fs";
import {
  listCodexRollouts,
  findRolloutByThreadId,
  getRolloutMessages,
} from "./codex-history.ts";
import type {
  ModelListResponse,
  ServerRequest,
  JsonRpcNotification,
  Thread,
  UserInput,
  CodexSkill,
} from "./codex-protocol.ts";
import { parseSkillList } from "./codex-skill-parser.ts";
import { createLogger } from "../../services/logger.ts";

const log = createLogger("codex");
const usageLog = createLogger("usage");

const CODEX_SESSIONS_DIR = join(homedir(), ".codex", "sessions");

/**
 * Every directory a codex rollout for this install could be in, most specific
 * first.
 *
 * `~/.codex/sessions` is only the ambient login's. PPM gives each managed
 * account its own CODEX_HOME, and the app-server writes that account's
 * transcripts under it — so a session bound to an account has its history
 * nowhere near the default directory. Reading only the default is why such a
 * conversation came back empty once it was no longer live in memory: it was
 * being served from the in-process transcript, and nothing on disk was ever
 * found for it.
 *
 * `sessionId` puts the bound account's directory FIRST, because a thread that
 * has been continued on that account has its newest rollout there. It no longer
 * restricts the search to it: an account switch — manual, or forced by a usage
 * limit — leaves the conversation's history in the home of whichever account
 * was serving when it was written. Searching the bound account alone is what
 * made a switched session come back empty and silently start over as a new
 * thread, since resume is only attempted when a rollout is found.
 */
export function codexSessionsDirs(sessionId?: string): string[] {
  const dirs: string[] = [];
  const boundId = sessionId ? getSessionCodexAccount(sessionId) : null;
  const accounts = listCodexAccounts();
  const ordered = boundId
    ? [...accounts.filter((a) => a.id === boundId), ...accounts.filter((a) => a.id !== boundId)]
    : accounts;
  for (const account of ordered) dirs.push(join(account.home, "sessions"));
  dirs.push(CODEX_SESSIONS_DIR);
  return dirs;
}

/** First non-empty result across the candidate directories. */
function fromCodexSessionsDirs<T>(sessionId: string | undefined, read: (dir: string) => T | null): T | null {
  for (const dir of codexSessionsDirs(sessionId)) {
    const found = read(dir);
    if (found != null) return found;
  }
  return null;
}

/**
 * The rollout for a thread AND the sessions directory it was found in.
 *
 * The directory is what a plain path cannot tell us, and resuming needs it: a rollout
 * belonging to another account has to be copied into the serving account's own home before
 * codex will resolve it, and the copy has to keep its position relative to that directory.
 */
function locateRollout(
  sessionId: string,
  cwd: string,
): { path: string; sessionsDir: string } | null {
  for (const dir of codexSessionsDirs(sessionId)) {
    const found = findRolloutByThreadId(dir, sessionId, cwd);
    if (found) return { path: found, sessionsDir: dir };
  }
  return null;
}

/** Where the app-server on this account writes and looks for rollouts. */
function sessionsDirForHome(codexHome?: string): string {
  return codexHome ? join(codexHome, "sessions") : CODEX_SESSIONS_DIR;
}
const CLIENT_INFO = { name: "ppm", title: "PPM", version: "0.0.0" };
const CAPABILITIES = { experimentalApi: true, requestAttestation: false, optOutNotificationMethods: null };
const MODELS_CACHE_TTL = 5 * 60 * 1000;
const SKILLS_CACHE_TTL = 60 * 1000;

interface PendingApproval {
  codexId: number | string;
  method: string;
  questions?: unknown;
  /** Set for an MCP tool approval of an Assistant session, which is answered allow or deny. */
  mcpApproval?: CodexMcpApproval;
  /** The tool call codex is waiting to have approved: it has not started (see `atSafePoint`). */
  itemId?: string;
}

interface LiveSession {
  client: CodexJsonRpcClient;
  threadId: string | null;
  cwd: string;
  channel: EventChannel;
  permission: CodexPermission;
  model?: string;
  /** Design instructions, resent on every thread/start and thread/resume — codex does not
   *  persist them, and the account-switch respawn has no send options to read them from. */
  developerInstructions?: string;
  /** The session may not run without `developerInstructions` (a PPM Assistant session): a
   *  codex that refuses the field fails the connect, and the account-switch respawn, with a
   *  clear error rather than retrying without them. Kept here because the respawn has no
   *  send options to tell it so. */
  requireInstructions?: boolean;
  /** A design session's `design_check` endpoint, kept for the same reason. */
  designMcp?: DesignMcpAccess;
  /** The tab tools' endpoint, when the user has them on; kept for the same reason. */
  tabToolsMcp?: TabToolsMcpAccess;
  /** The database tools' endpoint, while a connection is available to the AI chat; likewise. */
  dbToolsMcp?: DbToolsMcpAccess;
  /** The session tools' endpoint, while one of them is on; likewise. */
  sessionCollabMcp?: SessionCollabMcpAccess;
  /** Set for a PPM Assistant session (web search off, its own tools and servers, none of the
   *  user's); kept for the same reason. */
  assistant?: CodexAssistantSession;
  /** An ordinary session: the user's own MCP servers, set to ask so Smart approvals see each call. */
  promptUserServers?: string[];
  /** A design session: its acceptEdits maps to the design profile (`permissionModeToCodex`). */
  designSession?: boolean;
  /** The policy every later `turn/start` names, once the chat's mode changed live (`codex-mode-switch.ts`). */
  turnPolicy?: CodexTurnPolicy;
  /** The root turn's tool calls that started and have not finished, by item id. */
  runningTools?: Set<string>;
  /** A new mode waits for the running turn to reach a safe point; `sent` once it was interrupted. */
  modeStop?: { mode: string; sent: boolean };
  /** The new mode changes the thread's MCP setup: respawn before the chat goes on. */
  respawnForMode?: boolean;
  /** The permission the thread's MCP setup was made for (connect or the last respawn). */
  threadPermission?: CodexPermission;
  /** The permission the running (or last started) turn runs under. */
  turnPermission?: CodexPermission;
  /** An idle session's app-server is being replaced for a new mode: a message waits for it. */
  respawning?: boolean;
  /** Commands an Assistant session ran with no card because PPM showed they only read, by item
   *  id: their results carry the badge. */
  autoApprovedItems?: Set<string>;
  pendingApprovals: Map<string, PendingApproval>;
  answeredCodexIds: Set<number | string>;
  /** Rollout history snapshot at connect — lets live message ids continue the
   *  stable `rollout-N` numbering instead of ephemeral uuids, so fork anchors
   *  resolved against either the live view or the persisted file always match. */
  history: ChatMessage[];
  transcript: ChatMessage[];
  currentAssistant: string;
  currentEvents: ChatEvent[];
  /** Keeps the root thread's consecutive agent messages apart (see `CodexTurnText`). */
  turnText: CodexTurnText;
  compactRequested?: boolean;
  /** Token counts from the most recent usage notification, attached to `done`. */
  lastUsage?: import("../../shared/turn-usage.ts").TurnUsage;
  /** Spawned thread ids. Notifications from these threads belong inside their Agent card. */
  subagentThreadIds: Set<string>;
  /** A turn is running on the thread. Codex accepts exactly one at a time: a
   *  second `turn/start` resolves with the ALREADY-RUNNING turn (same id,
   *  status `inProgress`) and silently discards the new input — no error, so
   *  nothing downstream can notice. A `next` follow-up is therefore handed to the
   *  running turn with `turn/steer`; anything that cannot be steered waits in
   *  `pendingTurns` and is sent when the running turn reports `turn/completed`. */
  turnInFlight?: boolean;
  /** Follow-ups steered into the running turn. A rotation replays the turn on another
   *  account from `lastTurnInput`, which knows nothing of these, so they are steered
   *  into the replay again. Cleared when the turn ends. */
  steeredInputs?: QueuedTurn[];
  /** A daily-guard usage read is in progress before the next turn starts. */
  checkingDailyGuard?: boolean;
  /** Id of the running turn — `turn/interrupt` needs it, `threadId` alone is rejected. */
  activeTurnId?: string | null;
  /** Interrupt asked for before `turn/started` named the turn; fired on arrival. */
  interruptRequested?: boolean;
  /** Follow-ups waiting for the current turn, in the order they will be sent. */
  pendingTurns: QueuedTurn[];
  /**
   * The turn `startTurn` asked codex for and codex has not named yet: the browser's id for the
   * message it was sent for, and the transcript message it pushed (none for a replay). Taken by
   * the first `turn/started` after it, so a turn codex starts on its own binds nothing.
   */
  startingTurn?: { clientMessageId?: string; transcriptId?: string };
  /** The turn already announced with `turn_started`, so a second naming of it says nothing. */
  announcedTurnId?: string | null;
  /** A usage-limit rotation is underway: the old app-server is being torn down and
   *  replaced by one running on another account. Everything the dying subprocess still
   *  emits belongs to the turn being abandoned, so it is dropped rather than shown. */
  rotating?: boolean;
  /** The turn currently in flight, kept so a rotation can send it again on the new
   *  account. Cleared when the turn ends — there is then nothing to replay. */
  lastTurnInput?: { message: string; opts?: SendMessageOpts };
  /** The running turn has already been reported as failed (its account is signed out) and
   *  interrupted. Codex keeps narrating it — more retry notices, a final error, then
   *  `turn/completed` — none of which may reach the caller a second time. Cleared by that
   *  `turn/completed`, which is also when the queue may move on. */
  discardingTurn?: boolean;
}

/** Why a turn is being moved to another account. */
type RotationKind = "usage" | "auth";

/** A follow-up held back because a turn was already running. */
interface QueuedTurn {
  message: string;
  opts?: SendMessageOpts;
  /** `later` sinks to the end of the queue; `now`/`next` go in front of it. */
  priority: "now" | "next" | "later";
  /** Already in the transcript — being sent again on another account after a rotation. */
  replay?: boolean;
}

interface EventChannel {
  push(ev: ChatEvent): void;
  done(): void;
  iterator: AsyncGenerator<ChatEvent, void, undefined>;
}

/** Whether two permissions are the same policy. */
function samePermission(a: CodexPermission, b: CodexPermission | undefined): boolean {
  return !!b && a.sandbox === b.sandbox && a.approvalPolicy === b.approvalPolicy;
}

/** The tool call an approval request is about, when codex names it. */
function approvalItem(params: unknown): { itemId?: string } {
  const itemId = (params as { itemId?: unknown } | null)?.itemId;
  return typeof itemId === "string" && itemId ? { itemId } : {};
}

/** What a user message becomes on the wire, for `turn/start` and `turn/steer` alike.
 *  Codex takes an image as a path, never as a payload, so the uploaded copy is what it
 *  gets. Images lead: the text usually refers to them ("what is this?"). */
function turnInput(message: string, opts?: SendMessageOpts): UserInput[] {
  return [
    ...(opts?.imagePaths ?? []).map((path) => ({ type: "localImage" as const, path })),
    { type: "text" as const, text: withSharedContext(message, opts?.sharedContext), text_elements: [] },
  ];
}

/** Next stable `rollout-N` id for a live message. Counts existing rollout-prefixed
 *  entries (history + live transcript) so numbering continues the persisted file's
 *  sequence and stays aligned even when a non-rollout compact-summary entry is present. */
function nextRolloutId(live: LiveSession): string {
  const isRollout = (m: ChatMessage) => typeof m.id === "string" && m.id.startsWith("rollout-");
  const n = live.history.filter(isRollout).length + live.transcript.filter(isRollout).length;
  return `rollout-${n}`;
}

/** Unbounded async channel: producers push ChatEvents, the generator drains them. */
function createEventChannel(): EventChannel {
  const queue: ChatEvent[] = [];
  let resolve: ((ev: ChatEvent | null) => void) | null = null;
  let isDone = false;

  async function* gen(): AsyncGenerator<ChatEvent, void, undefined> {
    while (!isDone || queue.length > 0) {
      if (queue.length > 0) { yield queue.shift()!; continue; }
      const ev = await new Promise<ChatEvent | null>((r) => { resolve = r; });
      if (ev) yield ev;
    }
  }

  return {
    push(ev) {
      if (isDone) return;
      if (resolve) { const r = resolve; resolve = null; r(ev); }
      else queue.push(ev);
    },
    done() {
      isDone = true;
      if (resolve) { const r = resolve; resolve = null; r(null); }
    },
    iterator: gen(),
  };
}

export { threadIdFromNotification };

/**
 * Drop a model id that isn't a codex model. PPM's per-session model can fall back
 * to the global Claude default (e.g. `claude-opus-4-8`), which codex rejects
 * ("model is not supported when using Codex"). When unsure, send no model and let
 * codex pick its own default.
 */
function codexModel(model?: string): string | undefined {
  if (!model || /^claude/i.test(model)) return undefined;
  return model;
}

function extractThreadId(result: unknown): string | null {
  const r = result as { thread?: Thread; threadId?: string; id?: string } | undefined;
  return r?.thread?.id ?? r?.threadId ?? r?.id ?? null;
}

function missingRolloutError(sessionId: string): Error {
  return new Error(`Cannot resume Codex session ${sessionId}: its transcript was not found in the available account homes for this project. Restore the original account/transcript and retry, or explicitly open a new chat.`);
}

/** An error as a log line may show it. The signed-out message names account labels, which are often emails. */
function loggableError(err: unknown): string {
  if (err instanceof CodexSignedOutError) return "every enabled Codex account is signed out";
  return redactTruncate((err as Error)?.message ?? String(err), 200);
}

/**
 * The bearer tokens PPM's own MCP servers read from the app-server's environment: one place, so
 * the first connect and the account-switch respawn cannot hand codex different sets.
 */
function liveMcpEnv(live: LiveSession): Record<string, string> {
  return {
    ...designMcpEnv(live.designMcp), ...tabToolsMcpEnv(live.tabToolsMcp), ...dbToolsMcpEnv(live.dbToolsMcp),
    ...sessionCollabMcpEnv(live.sessionCollabMcp), ...assistantMcpEnv(live.assistant?.mcp),
  };
}

/**
 * Codex provider — implements AIProvider directly (mirrors claude-agent-sdk),
 * driving `codex app-server` over JSON-RPC. Per-session live subprocess map;
 * multi-turn via a single generator multiplexing sequential turns over one
 * notification stream. Token-by-token streaming is the load-bearing capability.
 */
export class CodexAppServerProvider implements AIProvider {
  readonly supportsSharedContext = true;
  readonly supportsDesignInstructions = true;
  readonly supportsAssistantSessions = true;
  readonly id = "codex";
  readonly name = "Codex";

  private sessions = new Map<string, Session>();
  /** Only IDs minted here may start a thread. Missing history is never proof of a new chat. */
  private unstartedSessions = new Set<string>();
  private live = new Map<string, LiveSession>();
  private modelsCache: { models: ModelOption[]; expiry: number } | null = null;
  private modelsPending: Promise<ModelOption[]> | null = null;
  /** Keyed by `cwd\0codexHome` — skills differ per workspace AND per account. */
  private skillsCache = new Map<string, { skills: CodexSkill[]; expiry: number }>();
  /** Same key, in-flight spawns only — a second caller within the same window joins this
   *  instead of starting its own app-server. Without it, `/chat/prepare`'s 400ms slash
   *  budget left a cold cache spawning one app-server per concurrent request. */
  private skillsPending = new Map<string, Promise<CodexSkill[]>>();
  /** model/list and skills/list fail again on every picker open, so each is a WARN once a minute. */
  private listFailureWarned = new Map<string, { at: number; suppressed: number }>();

  constructor() {
    // A running app-server keeps the MCP tokens it was spawned with for its whole life (they
    // are in its environment), so none of them may be evicted from their store while it runs.
    holdTokens((token) => this.holdsToken(token));
  }

  private get config() {
    try { return configService.get("ai").providers["codex"] ?? null; } catch { return null; }
  }

  // ── Session lifecycle ──
  async createSession(config: SessionConfig): Promise<Session> {
    const id = crypto.randomUUID();
    const session: Session = {
      id,
      providerId: this.id,
      title: config.title ?? "New Chat",
      projectName: config.projectName,
      projectPath: config.projectPath,
      createdAt: new Date().toISOString(),
    };
    this.sessions.set(id, session);
    this.unstartedSessions.add(id);
    if (config.projectPath) setSessionMetadata(id, config.projectName, config.projectPath);
    return session;
  }

  async resumeSession(sessionId: string): Promise<Session> {
    const existing = this.sessions.get(sessionId);
    if (existing) return existing;
    const session: Session = {
      id: sessionId,
      providerId: this.id,
      title: "Resumed Chat",
      projectPath: getSessionProjectPath(sessionId) ?? undefined,
      createdAt: new Date().toISOString(),
    };
    this.sessions.set(sessionId, session);
    return session;
  }

  async listSessions(): Promise<SessionInfo[]> {
    return Array.from(this.sessions.values()).map((s) => ({
      id: s.id, providerId: s.providerId, title: s.title,
      projectName: s.projectName, createdAt: s.createdAt,
    }));
  }

  async listSessionsByDir(dir: string, opts?: { limit?: number; offset?: number }): Promise<SessionInfo[]> {
    const seen = new Set<string>();
    const sessions: SessionInfo[] = [];
    for (const sessionsDir of codexSessionsDirs()) {
      for (const s of await listCodexRollouts(sessionsDir, dir, this.id, opts)) {
        if (seen.has(s.id)) continue;
        seen.add(s.id);
        sessions.push(s);
      }
    }
    // A title the user set by hand outranks the one derived from the opening
    // prompt, and it is the only place a renamed codex session is recorded.
    const customTitles = getSessionTitles(sessions.map((s) => s.id));
    for (const s of sessions) s.title = customTitles[s.id] ?? s.title;

    // Backfill provider ownership so reopening a pre-existing codex thread routes
    // to codex (not the default provider) even after a restart.
    //
    // The project path is recorded in the same pass, and it has to be: reading a
    // session is fail-closed on cwd, so a row registered here without one can
    // never be read back and the conversation opens blank. `dir` is exactly that
    // cwd — every rollout listed above matched it — so the attribution is the
    // one already proven, not a guess.
    for (const s of sessions) {
      try {
        setSessionProvider(s.id, this.id);
        setSessionMetadata(s.id, s.projectName, dir);
      } catch { /* non-fatal */ }
    }
    return sessions;
  }

  async deleteSession(sessionId: string): Promise<void> {
    this.abortQuery(sessionId, "delete");
    this.sessions.delete(sessionId);
    this.unstartedSessions.delete(sessionId);
  }

  // ── Streaming (multi-turn) ──
  async *sendMessage(sessionId: string, message: string, opts?: SendMessageOpts): AsyncIterable<ChatEvent> {
    let live = this.live.get(sessionId);
    if (!live) {
      try {
        live = await this.connect(sessionId, opts);
      } catch (err) {
        // Only a chat socket sees the error event below; every other origin needs this line.
        if (err instanceof CodexDailyGuardError) log.warn(`session=${sessionId} connect refused by daily guard`);
        else log.error(`session=${sessionId} connect failed: ${loggableError(err)}`);
        this.abortQuery(sessionId, "connect_failed");
        yield { type: "error", message: redactTruncate((err as Error)?.message ?? String(err), 512) };
        yield { type: "done", sessionId, resultSubtype: "error_during_execution" };
        return;
      }
    }
    void this.startTurn(live, message, opts);
    for await (const ev of live.channel.iterator) {
      yield ev;
    }
  }

  /**
   * Follow-up turn on the live session (turn 2+), fire-and-forget per WS contract. False when no
   * live session took it, so the caller starts a turn instead of reporting it delivered.
   */
  pushMessage(sessionId: string, content: string, opts?: SendMessageOpts): boolean {
    const live = this.live.get(sessionId);
    if (!live || live.client.isClosed) return false;
    void this.startTurn(live, content, opts);
    return true;
  }

  /** Return a refusal only when this session's managed account opted into pacing. */
  private async dailyGuardError(live: LiveSession): Promise<string | null> {
    const accountId = live.threadId ? getSessionCodexAccount(live.threadId) : null;
    const account = accountId ? getCodexAccount(accountId) : null;
    if (!account?.dailyGuardEnabled) return null;
    try {
      const usage = await getCodexAccountUsage(account.id);
      const state = usage.session == null ? dailyGuardState(usage.weekly) : null;
      return state?.blocked ? dailyGuardMessage(state) : null;
    } catch {
      // An unreadable quota cannot honestly be called spent. Keep the account usable and let
      // Codex's real quota refusal remain the authority until the next successful usage read.
      return null;
    }
  }

  /**
   * Send a turn on the live thread.
   *
   * `replay` marks the same turn being sent again on a different account after a usage
   * limit. It skips the transcript append only: the user typed the message once, and a
   * second entry would both show it twice and shift every later `rollout-N` id, which
   * fork anchors resolve against.
   */
  private async startTurn(live: LiveSession, message: string, opts?: SendMessageOpts, replay = false): Promise<void> {
    if (!live.threadId) return;
    // One turn at a time — a second `turn/start` would be dropped without a trace.
    // `next` joins the running turn the way a Claude follow-up does; `now` cuts it
    // short so this one answers next; `later` waits for it to finish.
    if (live.turnInFlight) {
      const priority = opts?.priority ?? "next";
      const item: QueuedTurn = { message, opts, priority, ...(replay ? { replay } : {}) };
      if (priority === "next" && this.canSteer(live)) { this.steerTurn(live, item); return; }
      this.enqueueTurn(live, item);
      if (priority === "now") this.interruptActiveTurn(live);
      return;
    }
    if (live.checkingDailyGuard || live.respawning) {
      this.enqueueTurn(live, { message, opts, priority: opts?.priority ?? "next" });
      return;
    }
    live.checkingDailyGuard = true;
    const guardError = await this.dailyGuardError(live);
    // An Assistant session names its policy on every turn: an override persists into later turns.
    // Acting on its own, it may write in the registered projects as they are this turn.
    const turnPolicy = live.assistant && !guardError
      ? assistantTurnPolicy((await assistantMayActOnOwn(this.sessionIdsOf(live)))
        ? assistantWritableRoots(configService.get("projects").map((p) => p.path))
        : null)
      : undefined;
    live.checkingDailyGuard = false;
    if (guardError) {
      log.warn(`session=${live.threadId} turn refused by daily guard account=${getSessionCodexAccount(live.threadId) ?? "ambient"}`);
      live.channel.push({ type: "error", message: guardError });
      live.channel.push({ type: "done", sessionId: live.threadId, resultSubtype: "error_during_execution" });
      this.endTurn(live);
      return;
    }
    live.turnInFlight = true;
    live.startingTurn = undefined;
    live.announcedTurnId = null;
    // `/compact` → trigger codex's real compaction (thread/compact/start), not a text turn.
    // Completion is surfaced on the `thread/compacted` notification (handleNotification).
    if (message.trim() === "/compact") {
      live.compactRequested = true;
      live.client.request("thread/compact/start", { threadId: live.threadId }).catch((err) => {
        live.compactRequested = false;
        if (!live.client.isClosed) live.channel.push({ type: "error", message: redactTruncate((err as Error)?.message ?? String(err), 256) });
        live.channel.push({ type: "done", sessionId: live.threadId ?? "", resultSubtype: "error_during_execution" });
        this.endTurn(live);
      });
      return;
    }
    const transcriptId = replay ? undefined : nextRolloutId(live);
    if (transcriptId) live.transcript.push({ id: transcriptId, role: "user", content: message, timestamp: new Date().toISOString() });
    live.startingTurn = { clientMessageId: opts?.clientMessageId, transcriptId };
    live.lastTurnInput = { message, opts };
    live.currentAssistant = "";
    live.currentEvents = [];
    live.turnText = newCodexTurnText();
    live.lastUsage = undefined;
    const input = turnInput(message, opts);
    // An Assistant turn names its own policy; any other runs under the chat's mode as it is now.
    if (!turnPolicy) live.turnPermission = live.permission;
    const turnModel = codexModel(opts?.model);
    const turnEffort = opts?.effort ?? this.config?.effort;
    const configuredThinking = this.config?.thinking_budget_tokens;
    // Codex does not accept a token budget. Its equivalent is an effort level,
    // while `summary` controls the safe thinking text the UI can show.
    const thinkingEnabled = (opts?.thinkingBudget ?? configuredThinking ?? -1) !== 0;
    live.client.request("turn/start", {
      threadId: live.threadId,
      input,
      ...(turnModel ? { model: turnModel } : {}),
      ...(turnEffort ? { effort: turnEffort } : {}),
      ...(turnPolicy ?? live.turnPolicy ?? {}),
      summary: thinkingEnabled ? "detailed" : "none",
    }).then((res) => {
      // Backup for the `turn/started` notification, which is what normally names
      // the turn — an interrupt arriving in between has nothing to address.
      const id = (res as { turn?: { id?: string } })?.turn?.id;
      if (id && !live.activeTurnId) this.setActiveTurn(live, id);
    }).catch((err) => {
      const reason = (err as Error)?.message ?? String(err);
      // A quota refusal can come back as the rejection of the request itself rather than
      // as an `error` notification, and it is the same situation either way — move the
      // turn to an account that still has room instead of showing the refusal.
      if (isCodexUsageLimit(reason) && this.beginRotation(live, reason, "usage")) return;
      if (isCodexAuthFailure(reason)) {
        this.markSessionAccountSignedOut(live, reason);
        if (this.beginRotation(live, reason, "auth")) return;
        live.channel.push({ type: "error", message: codexSignedOutMessage(this.sessionAccountLabel(live)) });
        live.channel.push({ type: "done", sessionId: live.threadId ?? "", resultSubtype: "error_during_execution" });
        this.endTurn(live);
        return;
      }
      if (!live.client.isClosed) live.channel.push({ type: "error", message: redactTruncate(reason, 256) });
      // No turn is running, so nothing will report `turn/completed` — release the
      // UI as well as the queue. The channel stays open for later turns, so an
      // error alone leaves the chat displaying Thinking indefinitely.
      live.channel.push({ type: "done", sessionId: live.threadId ?? "", resultSubtype: "error_during_execution" });
      this.endTurn(live);
    });
  }

  /** Insert a follow-up: `later` sinks behind everything, `now`/`next` queue ahead of it. */
  private enqueueTurn(live: LiveSession, item: QueuedTurn): void {
    if (item.priority === "later") {
      live.pendingTurns.push(item);
      return;
    }
    const firstLater = live.pendingTurns.findIndex((q) => q.priority === "later");
    if (firstLater === -1) live.pendingTurns.push(item);
    else live.pendingTurns.splice(firstLater, 0, item);
  }

  /** Cut the running turn short. Falls back to waiting it out when the interrupt
   *  cannot be sent — the follow-up stays queued either way, never dropped. */
  private interruptActiveTurn(live: LiveSession): void {
    if (!live.activeTurnId) { live.interruptRequested = true; return; }
    live.client.request("turn/interrupt", { threadId: live.threadId, turnId: live.activeTurnId })
      .catch(() => { /* turn already ending — the queue drains on turn/completed */ });
  }

  private setActiveTurn(live: LiveSession, turnId: string): void {
    live.activeTurnId = turnId;
    this.announceTurn(live, turnId);
    if (live.interruptRequested) {
      live.interruptRequested = false;
      this.interruptActiveTurn(live);
      return;
    }
    // Follow-ups that arrived before codex named the turn had nothing to steer into.
    while (live.pendingTurns[0]?.priority === "next" && this.canSteer(live)) {
      this.steerTurn(live, live.pendingTurns.shift()!);
    }
  }

  /**
   * Tell the browser which turn the message it sent opened, once codex names it. Bound to the
   * message `startTurn` was called for, never guessed from "the newest user message": a queued
   * follow-up opens its turn long after it was typed. A compaction is not a turn anyone sees, so
   * it is not announced.
   */
  private announceTurn(live: LiveSession, turnId: string): void {
    if (live.announcedTurnId === turnId || live.compactRequested) return;
    // Taken once: a later `turn/started` — codex starting a turn PPM did not ask for — must not
    // bind that turn to this message too.
    const starting = live.startingTurn;
    live.startingTurn = undefined;
    if (!starting) return;
    live.announcedTurnId = turnId;
    // Only the message `startTurn` pushed. An older one still untagged belongs to a turn whose
    // `turn/start` failed before codex named it, not to this one.
    if (starting.transcriptId) {
      for (let i = live.transcript.length - 1; i >= 0; i--) {
        const m = live.transcript[i]!;
        if (m.id !== starting.transcriptId) continue;
        if (!m.turnId) m.turnId = turnId;
        break;
      }
    }
    const { clientMessageId } = starting;
    live.channel.push({ type: "turn_started", turnId, ...(clientMessageId ? { clientMessageId } : {}) });
  }

  /**
   * Whether a follow-up may join the running turn. Not while the turn is unnamed
   * (`turn/steer` requires its id), being interrupted for a `now` message (the input
   * would land in a turn that is about to stop), being discarded or rotated away, or
   * compacting — codex refuses to steer a compaction, and the refusal would only
   * bounce the message back to the queue.
   */
  private canSteer(live: LiveSession): boolean {
    return !!live.activeTurnId && !live.interruptRequested && !live.discardingTurn
      && !live.rotating && !live.compactRequested
      && !live.pendingTurns.some((q) => q.priority === "now");
  }

  /**
   * Hand a follow-up to the running turn. `expectedTurnId` makes codex refuse it if that
   * turn has already ended, so a refusal never loses the message: it is sent as a turn
   * of its own instead, once whatever is running now finishes.
   */
  private steerTurn(live: LiveSession, item: QueuedTurn): void {
    const turnId = live.activeTurnId!;
    live.client.request("turn/steer", {
      threadId: live.threadId,
      expectedTurnId: turnId,
      input: turnInput(item.message, item.opts),
    }).then(() => {
      live.steeredInputs = [...(live.steeredInputs ?? []), item];
      if (item.replay) return;
      // The answer so far belongs above the message, as it does in the rollout, which
      // records the steered input as a user message between two agent messages.
      if (live.currentAssistant || live.currentEvents.length) {
        const events = live.currentEvents.length
          ? [...live.currentEvents, ...(live.currentAssistant ? [{ type: "text", content: live.currentAssistant } as ChatEvent] : [])]
          : undefined;
        live.transcript.push({
          id: nextRolloutId(live), role: "assistant", content: live.currentAssistant,
          ...(events ? { events } : {}), timestamp: new Date().toISOString(), turnId,
        });
        live.currentAssistant = "";
        live.currentEvents = [];
      }
      live.transcript.push({ id: nextRolloutId(live), role: "user", content: item.message, timestamp: new Date().toISOString(), turnId });
      // A steered message joins the running turn: it is that turn's message, not one of its own.
      live.channel.push({ type: "turn_started", turnId, ...(item.opts?.clientMessageId ? { clientMessageId: item.opts.clientMessageId } : {}) });
    }).catch((err) => {
      if (live.client.isClosed) return;
      log.warn(`session=${live.threadId} steer refused, sending as its own turn: ${redactTruncate((err as Error)?.message ?? String(err), 200)}`);
      const retry: QueuedTurn = { ...item, priority: "later" };
      // `later` so it is not steered straight back into a turn that just refused it; the
      // head of the queue because it was sent before anything waiting there.
      if (live.turnInFlight) live.pendingTurns.unshift(retry);
      else void this.startTurn(live, retry.message, retry.opts, retry.replay);
    });
  }

  /** Running turn is over: send the next follow-up, if one is waiting. */
  private endTurn(live: LiveSession): void {
    live.turnInFlight = false;
    // A turn that ends unnamed (its `turn/start` failed) leaves nothing a later turn may take.
    live.startingTurn = undefined;
    live.activeTurnId = null;
    live.interruptRequested = false;
    live.discardingTurn = false;
    live.lastTurnInput = undefined;
    live.steeredInputs = undefined;
    const next = live.pendingTurns.shift();
    if (next) void this.startTurn(live, next.message, next.opts, next.replay);
  }

  // ── Changing the mode of a live chat (`codex-mode-switch.ts`) ──

  /**
   * Put a new permission mode in force in the live app-server. Idle, the next turn starts in it.
   * Mid-turn, the turn is stopped at the first safe point (no tool call running) and the chat goes
   * on in the new mode (`continueInNewMode`). A PPM Assistant chat runs under its own policy.
   */
  async setLivePermissionMode(sessionId: string, mode: string): Promise<LiveModeSwitch> {
    const live = this.live.get(sessionId);
    if (!live || live.client.isClosed || !live.threadId) return { ok: false, reason: "no running app-server" };
    if (live.assistant) return { ok: false, reason: "a PPM Assistant chat runs under its own policy" };
    const permission = permissionModeToCodex(mode, { designSession: live.designSession, hardLimitsInBypass: hardLimitsInBypass() });
    // Against the setup the thread really has, not the last mode asked for: a change and its
    // reversal before the stop cancel out. A session made before these were kept starts from now.
    live.threadPermission ??= live.permission;
    live.turnPermission ??= live.permission;
    live.respawnForMode = needsRespawnForMode(live.threadPermission ?? live.permission, permission);
    live.permission = permission;
    live.turnPolicy = codexTurnPolicy(permission);
    if (!live.turnInFlight) {
      if (live.respawnForMode) {
        live.respawnForMode = false;
        live.respawning = true;
        try {
          await this.respawnForNewMode(live);
        } catch (e) {
          live.respawning = false;
          this.closeForFailedRespawn(live, e);
          return { ok: false, reason: "the app-server could not be restarted in the new mode" };
        }
        live.respawning = false;
        // A message that arrived meanwhile waited for the new app-server.
        if (!live.turnInFlight) {
          const next = live.pendingTurns.shift();
          if (next) void this.startTurn(live, next.message, next.opts, next.replay);
        }
      }
      log.info(`session=${live.threadId} permission mode is now ${mode}; the next turn starts in it`);
      return { ok: true, takesEffect: "next_turn" };
    }
    // Changed back to the policy the running turn already has, before it was stopped: nothing is
    // left to stop for, and the turn is already in the mode.
    if (!live.modeStop?.sent && !live.respawnForMode && samePermission(permission, live.turnPermission)) {
      live.modeStop = undefined;
      log.info(`session=${live.threadId} permission mode is back to ${mode}, the running turn's own; no stop`);
      return { ok: true, takesEffect: "next_tool_call" };
    }
    // The latest change wins: a stop already asked for goes on in this mode.
    live.modeStop = { mode, sent: live.modeStop?.sent ?? false };
    log.info(`session=${live.threadId} permission mode is now ${mode}; stopping the running turn at a safe point`);
    this.stopAtSafePoint(live);
    if (live.modeStop?.sent) return { ok: true, takesEffect: "safe_point" };
    // A spawned agent holds the safe point back for as long as it runs: interrupting the turn could
    // cut the agent's own command. Said as it is, to the caller and on the chat's status line.
    const agentRunning = [...(live.runningTools ?? [])].some((id) => id.startsWith("subagent-"));
    if (agentRunning) {
      live.channel.push({
        type: "status_update", phase: "switching",
        message: "The new mode applies once the running agent finishes; until then this turn keeps its old mode.",
      });
    }
    return { ok: true, takesEffect: "safe_point", ...(agentRunning ? { waitingFor: "agent" as const } : {}) };
  }

  /** Interrupt the running turn for a new mode once no tool call runs (`atSafePoint`). */
  private stopAtSafePoint(live: LiveSession): void {
    const stop = live.modeStop;
    if (!stop || stop.sent || !live.turnInFlight || live.rotating || live.discardingTurn) return;
    const waiting = new Set<string>();
    for (const pending of live.pendingApprovals.values()) if (pending.itemId) waiting.add(pending.itemId);
    if (!atSafePoint(live.runningTools ?? new Set(), waiting)) return;
    stop.sent = true;
    log.info(`session=${live.threadId} safe point reached: stopping the turn for mode ${stop.mode}`);
    // A call still waiting for its card is declined with the turn; the chat asks again in the new
    // mode, and takes the declined card away so the new one is not queued behind a dead one.
    const withdrawn = [...live.pendingApprovals.keys()];
    this.declinePending(live);
    for (const requestId of withdrawn) live.channel.push({ type: "approval_withdrawn", requestId });
    this.interruptActiveTurn(live);
  }

  /**
   * The turn a new mode waited for is over. When it was stopped for the mode, the chat goes on: a
   * message the user queued opens the next turn, and with none PPM sends its own continue
   * (`mode_continue`, after the turn's `done`). A turn that ended by itself first needs no continue.
   * Either way the app-server is respawned first when the MCP setup has to change.
   */
  private async continueInNewMode(live: LiveSession): Promise<void> {
    const stop = live.modeStop;
    live.modeStop = undefined;
    if (live.respawnForMode) {
      live.respawnForMode = false;
      try {
        await this.respawnForNewMode(live);
      } catch (e) {
        // The turn is over; nothing continues on an app-server still set up for the old mode.
        this.closeForFailedRespawn(live, e);
        return;
      }
    }
    const queued = live.pendingTurns.length > 0;
    this.endTurn(live);
    // The old policy is gone with the turn that kept it, whichever way that turn ended.
    if (stop) live.channel.push({ type: "mode_applied", mode: stop.mode });
    if (stop?.sent && !queued) live.channel.push({ type: "mode_continue", mode: stop.mode });
  }

  /**
   * The app-server could not be restarted in the new mode. Fail closed: the old one is still set up
   * for unchecked Bypass (the user's MCP servers ask nothing), so the session is closed and the next
   * message starts a fresh app-server in the mode the chat now has.
   */
  private closeForFailedRespawn(live: LiveSession, e: unknown): void {
    const threadId = live.threadId ?? "";
    log.error(`session=${threadId} respawn for the new mode failed, closing the session: ${redactTruncate((e as Error)?.message, 200)}`);
    live.channel.push({ type: "error", message: "Codex could not be restarted in the chat's new permission mode, so this chat stopped. Send a message to go on in the new mode." });
    if (live.turnInFlight) live.channel.push({ type: "done", sessionId: threadId, resultSubtype: "error_during_execution" });
    this.abortQuery(threadId);
  }

  /** Respawn the app-server on the session's own account so the thread is resumed in the new mode's MCP setup. */
  private async respawnForNewMode(live: LiveSession): Promise<void> {
    const threadId = live.threadId;
    if (!threadId) return;
    const accountId = getSessionCodexAccount(threadId);
    await this.respawnOn(live, threadId, accountId ? getCodexAccount(accountId) ?? null : null);
  }

  // ── Usage-limit rotation ──

  /**
   * Take over a turn Codex refused for an exhausted quota, if another account can serve it.
   *
   * Answers synchronously so the caller knows, before it decides what to show, whether the
   * refusal is being handled or has to be reported. The rotation itself is asynchronous —
   * it respawns a subprocess and resumes the thread — but whether one is possible is a
   * question about which accounts exist, which needs no I/O.
   *
   * Returns false when nothing else could serve the turn, and the refusal then reaches the
   * user untouched. That is the honest outcome: an error saying the quota is spent is worth
   * more than a silent retry on the account that just said so.
   */
  private beginRotation(live: LiveSession, reason: string, kind: RotationKind): boolean {
    const threadId = live.threadId;
    if (!threadId || live.rotating) return false;
    const currentId = getSessionCodexAccount(threadId);
    const candidates = listCodexAccounts().filter(
      (a) => a.status !== "disabled" && a.id !== currentId
        && !isCodexAccountUsageLimited(a.id) && !isCodexAccountAuthFailed(a.id),
    );
    if (candidates.length === 0) {
      log.error(`session=${threadId} turn failed: ${kind === "auth" ? "signed out" : "usage limit"} on account ${currentId ?? "ambient"}, nothing to rotate to`);
      return false;
    }
    live.rotating = true;
    void this.rotateAccount(live, threadId, currentId, reason, kind);
    return true;
  }

  /** Mark the account serving this session as signed out, if it is a managed one. */
  private markSessionAccountSignedOut(live: LiveSession, reason: string): void {
    const accountId = live.threadId ? getSessionCodexAccount(live.threadId) : null;
    if (accountId) markCodexAccountAuthFailed(accountId, redactTruncate(reason, 256));
  }

  private sessionAccountLabel(live: LiveSession): string | null {
    const accountId = live.threadId ? getSessionCodexAccount(live.threadId) : null;
    return accountId ? getCodexAccount(accountId)?.label ?? null : null;
  }

  /**
   * The running turn's account turned out to be signed out.
   *
   * Recognised on codex's FIRST retry notice rather than its final error: the notice already
   * names the 401, and waiting out the rest of the loop is ~24s of a subprocess and a request
   * held open for an answer that cannot come. Moves the turn to another account when one can
   * take it; otherwise reports it and interrupts the turn, discarding what codex still says
   * about it.
   */
  private handleAuthFailure(live: LiveSession, reason: string): void {
    this.markSessionAccountSignedOut(live, reason);
    if (this.beginRotation(live, reason, "auth")) return;
    live.discardingTurn = true;
    this.interruptActiveTurn(live);
    live.channel.push({ type: "error", message: codexSignedOutMessage(this.sessionAccountLabel(live)) });
    live.channel.push({ type: "done", sessionId: live.threadId ?? "", resultSubtype: "error_during_execution" });
  }

  /** Bench the refused account, move the session onto a fresh one, and send the turn again. */
  private async rotateAccount(
    live: LiveSession,
    threadId: string,
    currentId: string | null,
    reason: string,
    kind: RotationKind,
  ): Promise<void> {
    const pending = live.lastTurnInput;
    const reset = kind === "usage" ? parseCodexUsageLimitReset(reason) : null;
    // A signed-out account was already marked by the caller; only a quota refusal parks here.
    if (currentId && kind === "usage") markCodexAccountUsageLimited(currentId, reset?.atMs);
    const giveUp = (): void => this.abandonRotation(live, kind === "auth"
      ? codexSignedOutMessage(currentId ? getCodexAccount(currentId)?.label : null)
      : this.usageLimitMessage(reason, reset?.text));

    let next: CodexAccount | null = null;
    try {
      // Usage picks the emptiest of the remaining accounts rather than merely the next one,
      // so a rotation forced by a limit does not land on an account that is nearly at its own.
      const usages = await getAllCodexUsages();
      next = selectCodexAccount({
        usageOf: (id) => codexUsageLevel(usages[id]),
        ...(currentId ? { exclude: [currentId] } : {}),
      });
    } catch {
      next = selectCodexAccount(currentId ? { exclude: [currentId] } : undefined);
    }

    if (!next) {
      log.error(`session=${threadId} turn failed: ${kind === "auth" ? "signed out" : "usage limit"} on account ${currentId ?? "ambient"}, nothing to rotate to`);
      giveUp();
      return;
    }

    // By id only: a label defaults to the account's ChatGPT email.
    log.warn(`session=${threadId} ${kind === "auth" ? "account signed out" : "usage limit"} — switching to ${next.id}`);
    live.channel.push({
      type: "account_retry",
      reason: kind === "auth" ? "Account signed out — switching account" : "Usage limit reached — switching account",
      accountId: next.id,
      accountLabel: next.label,
    });

    try {
      await this.respawnOn(live, threadId, next);
    } catch (e) {
      log.error(`session=${threadId} rotation to ${next.id} failed: ${redactTruncate((e as Error)?.message, 200)}`);
      // The new account's codex cannot run this session at all: say that, not "usage limit".
      if (e instanceof RequiredInstructionsError) this.abandonRotation(live, e.message);
      else giveUp();
      return;
    }

    live.rotating = false;
    // The refused turn never reached `turn/completed`, so the flags it set are still on.
    live.turnInFlight = false;
    live.activeTurnId = null;
    live.interruptRequested = false;
    // What was steered into the refused turn is steered into its replay once that is named.
    const steered = (live.steeredInputs ?? []).map((q) => ({ ...q, priority: "next" as const, replay: true }));
    live.steeredInputs = undefined;
    live.pendingTurns.unshift(...steered);
    if (pending) void this.startTurn(live, pending.message, pending.opts, true);
    else this.endTurn(live);
  }

  private usageLimitMessage(reason: string, resetText?: string): string {
    const suffix = resetText ? ` Try again ${resetText}.` : "";
    return `${redactTruncate(reason, 512)}${suffix} Add another account in Settings → Accounts, or wait for the reset.`;
  }

  /** No account could take the turn — report the refusal and close the turn out. */
  private abandonRotation(live: LiveSession, message: string): void {
    live.rotating = false;
    live.channel.push({ type: "error", message });
    live.channel.push({ type: "done", sessionId: live.threadId ?? "", resultSubtype: "error_during_execution" });
    this.endTurn(live);
  }

  /**
   * Put this session's app-server on another account, keeping the session itself intact.
   *
   * The subprocess is replaced, not the `LiveSession`: the caller of `sendMessage` is
   * iterating this session's channel, and handing it a new one would end its stream mid-turn
   * and leave the rest of the answer with nobody listening. Transcript, history and pending
   * follow-ups all survive for the same reason.
   *
   * The outgoing client's handlers are cleared before it is closed. `close()` only asks the
   * process to exit, so its `close` event lands well after this returns — by which time
   * `rotating` is off again, and the inherited `onClose` would tear down the session that
   * had just been repaired.
   */
  private async respawnOn(live: LiveSession, threadId: string, account: CodexAccount | null): Promise<void> {
    // Validate before replacing the client or its account binding. A missing file
    // can mean inaccessible history, including on the first turn; it cannot justify
    // migrating an existing provider thread onto an empty conversation.
    const found = locateRollout(threadId, live.cwd);
    if (!found) throw missingRolloutError(threadId);
    const old = live.client;
    old.onNotification(() => {});
    old.onServerRequest(() => {});
    old.onClose(() => {});
    const pid = old.pid;
    const proc = old.process;
    old.close();
    if (process.platform === "win32" && pid) killProcessTree(pid);
    else if (proc) setTimeout(() => { try { proc.kill("SIGKILL"); } catch { /* dead */ } }, 2000).unref?.();

    // Locate history while the outgoing account is still bound, so its current
    // transcript wins. Then bind the account that will receive the localized copy.
    if (account) setSessionCodexAccount(threadId, account.id);

    const client = new CodexJsonRpcClient();
    client.onNotification((n) => this.handleNotification(live, n));
    client.onServerRequest((r) => this.handleServerRequest(live, r));
    client.onClose(() => this.handleClose(live));
    const codexHome = live.assistant ? assistantSpawnHome(account?.home) : account?.home;
    client.start({ cwd: live.cwd, codexHome, loginHome: account?.home ?? null, env: { ...liveMcpEnv(live), ...(live.assistant ? assistantShellEnv() : {}) }, purpose: "chat" });
    live.client = client;

    await client.request("initialize", { clientInfo: CLIENT_INFO, capabilities: CAPABILITIES }, CHAT_INITIALIZE_TIMEOUT_MS);
    client.notify("initialized");
    if (live.assistant) await this.planAssistantMcp(live, client);
    else await this.planSmartMcpPrompts(live, client);

    const resumeBase = buildThreadParams({
      cwd: live.cwd,
      permission: live.permission,
      model: live.model,
      configOverrides: this.contextConfigOverrides(),
      developerInstructions: live.developerInstructions,
      designMcp: live.designMcp,
      tabToolsMcp: live.tabToolsMcp,
      dbToolsMcp: live.dbToolsMcp,
      sessionCollabMcp: live.sessionCollabMcp,
      assistant: live.assistant,
      promptUserServers: live.promptUserServers,
    });
    await requestWithInstructionsFallback(resumeBase,
      (params) => this.resumeThread(client, threadId, found, codexHome, params), undefined, live.requireInstructions);
    live.threadPermission = live.permission;
  }

  /**
   * Resume a thread from the rollout file we located, wherever it lives.
   *
   * The `path` matters because a rollout is written inside the CODEX_HOME of whichever
   * account served the turn, and this app-server is running on the account serving the
   * session NOW. Asked by thread id alone, it searches only its own home and answers "no
   * rollout found for thread id …" for a conversation that plainly exists — which is how
   * an account switch used to lose the history and open a brand-new thread instead.
   *
   * The id-only form is kept as a fallback for a codex build that predates `path`: there
   * the argument is rejected outright, and a resume that can still work by id should not
   * be downgraded into a new thread over a field name.
   */
  private async resumeThread(
    client: CodexJsonRpcClient,
    threadId: string,
    found: { path: string; sessionsDir: string },
    codexHome: string | undefined,
    resumeBase: CodexThreadParams,
  ): Promise<unknown> {
    const target = sessionsDirForHome(codexHome);
    const path = localizeRollout(found.path, found.sessionsDir, target);
    if (path !== found.path) {
      // Also the normal case for an Assistant home, which reaches the same file through its link.
      log.info(`thread=${threadId} rollout resumed through the serving home's sessions folder (copied there if it was missing)`);
    }
    return client.request("thread/resume", { threadId, path, ...resumeBase });
  }

  /** Read on connect/resume only; changing settings never interrupts a live turn. */
  private contextConfigOverrides(): { config?: Record<string, number> } {
    const providerConfig = this.config;
    const config: Record<string, number> = {};
    for (const key of ["model_context_window", "model_auto_compact_token_limit"] as const) {
      const value = providerConfig?.[key];
      if (value != null) config[key] = value;
    }
    return Object.keys(config).length ? { config } : {};
  }

  private async connect(sessionId: string, opts?: SendMessageOpts): Promise<LiveSession> {
    const meta = this.sessions.get(sessionId);
    const cwd = meta?.projectPath || getSessionProjectPath(sessionId) || process.cwd();
    // An Assistant session's instructions and permission profile replace the design ones and
    // ignore the requested mode; they are fixed for the life of this app-server.
    const assistant = !!opts?.assistantSession;
    const permission = permissionModeToCodex(opts?.permissionMode ?? this.config?.permission_mode, {
      designSession: opts?.designSession, assistantSession: assistant, hardLimitsInBypass: hardLimitsInBypass(),
    });
    const model = codexModel(opts?.model ?? this.config?.model);

    // Only resume a rollout attributable to this project. An unknown/resumed ID
    // without one must not silently become a fresh thread with a different identity.
    // A session created here and never started has no rollout: codex names the thread with an
    // id of its own, so no file can match this one. Looking anyway reads the head of every
    // rollout on disk, synchronously, before the first turn can start.
    const unstarted = this.unstartedSessions.has(sessionId);
    const found = unstarted ? null : locateRollout(sessionId, cwd);
    if (!found && !unstarted) throw missingRolloutError(sessionId);

    const client = new CodexJsonRpcClient();
    const channel = createEventChannel();
    const live: LiveSession = {
      client, threadId: null, cwd, channel, permission, model,
      // The Assistant carries its own instructions only; any other session gets its design block
      // and the line naming extension CLI commands.
      developerInstructions: assistant ? opts?.assistantInstructions : joinDeveloperInstructions(opts?.designInstructions, opts?.extensionCliHint),
      requireInstructions: assistant,
      designMcp: opts?.designSession && !assistant ? opts.designMcp : undefined,
      // An Assistant session loads none of PPM's chat tool servers but the session tools: its own
      // server replaces the rest, and it opens and messages chats through `ppm_sessions`.
      tabToolsMcp: opts?.designSession || assistant ? undefined : opts?.tabToolsMcp,
      dbToolsMcp: opts?.designSession || assistant ? undefined : opts?.dbToolsMcp,
      sessionCollabMcp: opts?.designSession ? undefined : opts?.sessionCollabMcp,
      assistant: assistant ? { mcp: opts?.assistantMcp, servers: opts?.assistantMcpServers } : undefined,
      pendingApprovals: new Map(), answeredCodexIds: new Set(),
      history: [], transcript: [], currentAssistant: "", currentEvents: [], turnText: newCodexTurnText(),
      pendingTurns: [], subagentThreadIds: new Set(), runningTools: new Set(),
      designSession: !!opts?.designSession && !assistant,
      threadPermission: permission, turnPermission: permission,
    };
    this.live.set(sessionId, live);

    // Multi-account: resolve which codex account backs this session (sticky → strategy →
    // null = default ~/.codex). Spawn the app-server with that account's CODEX_HOME.
    const sticky = getSessionCodexAccount(sessionId); // only for the log line below
    const account = await resolveCodexAccountForSession(sessionId);

    client.onNotification((n) => this.handleNotification(live, n));
    client.onServerRequest((r) => this.handleServerRequest(live, r));
    client.onClose(() => this.handleClose(live));
    // An Assistant app-server runs on a home of its own that shares only the account's login and
    // sessions folder, so the user's AGENTS.md, config.toml and skills stay behind.
    const codexHome = live.assistant ? assistantSpawnHome(account?.home) : account?.home;
    client.start({ cwd, codexHome, loginHome: account?.home ?? null, env: { ...liveMcpEnv(live), ...(live.assistant ? assistantShellEnv() : {}) }, purpose: "chat" });

    // A cold first start can outlast a control call's bound; failing here would cost the user's turn.
    await client.request("initialize", { clientInfo: CLIENT_INFO, capabilities: CAPABILITIES }, CHAT_INITIALIZE_TIMEOUT_MS);
    client.notify("initialized");
    if (live.assistant) await this.planAssistantMcp(live, client);
    else await this.planSmartMcpPrompts(live, client);

    const resumeBase = buildThreadParams({
      cwd, permission, model,
      configOverrides: this.contextConfigOverrides(),
      developerInstructions: live.developerInstructions,
      designMcp: live.designMcp,
      tabToolsMcp: live.tabToolsMcp,
      dbToolsMcp: live.dbToolsMcp,
      sessionCollabMcp: live.sessionCollabMcp,
      assistant: live.assistant,
      promptUserServers: live.promptUserServers,
    });
    // Only treat as a resume when a rollout for this id is attributable to THIS
    // project (fail-closed cwd guard) — never resume another project's thread.
    const result = await requestWithInstructionsFallback(resumeBase, (params) => found
      ? this.resumeThread(client, sessionId, found, codexHome, params)
      : client.request("thread/start", params), undefined, live.requireInstructions);

    const threadId = extractThreadId(result) ?? (found ? sessionId : null);
    if (!threadId) throw new Error("codex thread/start returned no thread id");
    this.unstartedSessions.delete(sessionId);
    live.threadId = threadId;

    if (threadId !== sessionId) {
      // Both ids stay mapped. The caller still holds the id it created the
      // session with, and dropping it here meant a follow-up sendMessage missed
      // and spawned a second app-server, while abortQuery found nothing to kill
      // and leaked the first.
      this.live.set(threadId, live);
      if (meta) { this.sessions.delete(sessionId); meta.id = threadId; this.sessions.set(threadId, meta); }
      setSessionMetadata(threadId, meta?.projectName, cwd);
      setSessionProvider(threadId, this.id); // route follow-ups to codex after restart
      if (account) setSessionCodexAccount(threadId, account.id); // sticky account
      channel.push({ type: "session_migrated", oldSessionId: sessionId, newSessionId: threadId });
    } else {
      setSessionMetadata(threadId, meta?.projectName, cwd);
      setSessionProvider(threadId, this.id);
      if (account) setSessionCodexAccount(threadId, account.id);
    }
    // Snapshot persisted history so live message ids continue the rollout-N
    // numbering (empty for a brand-new thread; full prior transcript on resume). A new thread
    // has nothing to snapshot, and its rollout may not be on disk yet — searching for it would
    // fall back to reading the head of every other rollout.
    live.history = found ? fromCodexSessionsDirs(threadId, (d) => {
      const msgs = getRolloutMessages(d, threadId, cwd);
      return msgs.length > 0 ? msgs : null;
    }) ?? [] : [];
    const how = !account ? "" : account.id === sticky ? " (sticky)" : sticky ? ` (moved from ${sticky})` : " (picked)";
    log.info(`session=${sessionId} thread=${threadId} ${found ? "resumed" : "new"} account=${account?.id ?? "ambient"}${how} pid=${client.pid ?? "?"}`);
    return live;
  }

  private handleNotification(live: LiveSession, notif: JsonRpcNotification): void {
    // One app-server also streams spawned threads. Resolve ownership before any
    // turn/account state changes, even if the child's launch card has not arrived.
    const notificationThreadId = threadIdFromNotification(notif.params);
    const isChild = !!notificationThreadId && (live.threadId
      ? notificationThreadId !== live.threadId
      : live.subagentThreadIds.has(notificationThreadId));
    const parentToolUseId = isChild ? subagentCardId(notificationThreadId!) : undefined;
    // Ahead of the guards below: a patch codex finished is on disk whatever becomes of the
    // turn, and a spawned agent's patches belong to this session's review too.
    if (notif.method === "item/completed" && live.threadId) {
      void recordFileChangeBaselines(live.threadId, (notif.params as { item?: unknown } | undefined)?.item, live.cwd);
    }
    // A quota refusal is an ordinary `error` notification, so it has to be recognised
    // before the mapper turns it into a plain error card in front of the user.
    if (!isChild && notif.method === "error" && !live.rotating && !live.discardingTurn) {
      // Retry notices count too: the headline says only "Reconnecting... N/5", but their
      // details name the 401, and waiting for the final error costs the whole retry loop.
      const authText = codexErrorText(notif.params);
      if (isCodexAuthFailure(authText)) { this.handleAuthFailure(live, authText); return; }
      const reason = codexErrorMessage(notif.params);
      if (isCodexUsageLimit(reason) && this.beginRotation(live, reason, "usage")) return;
    }
    // Mid-rotation the subprocess behind this session is being replaced. Anything it still
    // emits describes the turn that was refused — including its `turn/completed`, which
    // would close the turn the caller is about to be given a second time.
    if (live.rotating) return;
    // A turn already reported as failed: swallow the rest of it, and let the queue move on
    // only once codex confirms it is over.
    if (live.discardingTurn) {
      if (!isChild && notif.method === "turn/completed") {
        live.discardingTurn = false;
        live.currentAssistant = "";
        live.currentEvents = [];
        live.turnText = newCodexTurnText();
        this.endTurn(live);
      }
      return;
    }
    if (!isChild && notif.method === "turn/completed"
        && (notif.params as { turn?: { status?: string } })?.turn?.status === "completed" && live.threadId) {
      // An answered turn is proof the login works, whatever was observed before.
      const accountId = getSessionCodexAccount(live.threadId);
      if (accountId) clearCodexAccountAuthFailure(accountId);
    }
    if (!isChild && notif.method === "thread/tokenUsage/updated") {
      const usage = parseTokenUsage(notif.params, live.model);
      if (usage) live.lastUsage = usage;
    }
    // Only the root thread's messages are kept apart: a child's text lands under its card.
    const events = mapCodexEvent(notif, live.threadId ?? "", isChild ? undefined : live.turnText);
    // The live transcript is built from the mapped text, not the raw deltas, so a reload
    // during the session shows the same break between agent messages as the stream did. A
    // break that would open a transcript message (the answer after a steered follow-up starts
    // a message of its own) is left out there; the stream still needs it.
    if (!isChild && notif.method === "item/agentMessage/delta") {
      for (const ev of events) {
        if (ev.type !== "text" || (!live.currentAssistant && ev.content === "\n\n")) continue;
        live.currentAssistant += ev.content;
      }
    }
    for (const ev of events) {
      // Child lifecycle notifications must never terminate or change the phase
      // of the root stream. Keep only content and diagnostics under its card.
      if (isChild && ev.type !== "text" && ev.type !== "thinking"
          && ev.type !== "tool_use" && ev.type !== "tool_result" && ev.type !== "error") continue;
      // The counts arrive on their own notification just before the turn ends,
      // so `done` is where they become visible to a consumer.
      if (ev.type === "done" && live.lastUsage) {
        ev.usage = live.lastUsage;
        this.recordTurnUsage(live, live.lastUsage);
      }
      let nested = parentToolUseId ? { ...ev, parentToolUseId } as ChatEvent : ev;
      if (nested.type === "tool_result" && nested.toolUseId && live.autoApprovedItems?.delete(nested.toolUseId)) {
        nested = { ...nested, autoApproved: "readonly" };
      }
      live.channel.push(nested);
      if (!isChild && nested.type === "tool_use" && typeof nested.toolUseId === "string") (live.runningTools ??= new Set()).add(nested.toolUseId);
      if (!isChild && nested.type === "tool_result" && typeof nested.toolUseId === "string") live.runningTools?.delete(nested.toolUseId);
      // Accumulate tool calls into the turn so getMessages (live) keeps them.
      if ((!isChild || live.turnInFlight) && (nested.type === "tool_use" || nested.type === "tool_result")) live.currentEvents.push(nested);
      if (nested.type === "tool_use" && nested.tool === "Agent" && typeof nested.toolUseId === "string"
          && nested.toolUseId.startsWith("subagent-")) {
        live.subagentThreadIds.add(nested.toolUseId.slice("subagent-".length));
      }
    }
    if (!isChild && notif.method === "turn/completed") {
      if (live.currentAssistant || live.currentEvents.length) {
        const turnEvents = live.currentEvents.length
          ? [...live.currentEvents, ...(live.currentAssistant ? [{ type: "text", content: live.currentAssistant } as ChatEvent] : [])]
          : undefined;
        live.transcript.push({
          id: nextRolloutId(live), role: "assistant", content: live.currentAssistant,
          ...(turnEvents ? { events: turnEvents } : {}), timestamp: new Date().toISOString(),
          ...(live.activeTurnId ? { turnId: live.activeTurnId } : {}),
        });
      }
      live.currentAssistant = "";
      live.currentEvents = [];
      live.runningTools?.clear();
      if (live.modeStop || live.respawnForMode) void this.continueInNewMode(live);
      else this.endTurn(live);
    }
    // A tool call that just finished may be the safe point a new mode waits for.
    if (!isChild && notif.method === "item/completed") this.stopAtSafePoint(live);
    if (!isChild && notif.method === "turn/started") {
      // Codex is the authority on whether the thread is busy — take the flag from
      // it rather than only from what this side believes it started.
      live.turnInFlight = true;
      const id = (notif.params as { turn?: { id?: string } })?.turn?.id;
      if (id) this.setActiveTurn(live, id);
    }
    // Manual /compact finished — codex signals via the contextCompaction item
    // (the thread/compacted notification is deprecated). Surface the compact-summary
    // marker inline so the chat UI offers "load previous conversation". The turn's
    // own turn/completed provides the `done`.
    if (!isChild && notif.method === "item/completed" && live.compactRequested
        && (notif.params as { item?: { type?: string } })?.item?.type === "contextCompaction") {
      live.compactRequested = false;
      const file = fromCodexSessionsDirs(live.threadId ?? undefined,
        (d) => findRolloutByThreadId(d, live.threadId ?? "", live.cwd));
      if (file) {
        const content = `_Conversation compacted to save context._\n\nread the full transcript at: ${file}`;
        live.channel.push({ type: "text", content });
        // Keep the live transcript consistent so getMessages (live reload) also shows it.
        live.transcript.push({ id: `codex-compact-${live.threadId}`, role: "assistant", content, timestamp: new Date().toISOString() });
      }
    }
  }

  /** Persist Codex's per-turn token and prompt-cache split for the debug panel. */
  private recordTurnUsage(live: LiveSession, usage: import("../../shared/turn-usage.ts").TurnUsage): void {
    const accountId = live.threadId ? getSessionCodexAccount(live.threadId) ?? undefined : undefined;
    const account = accountId ? getCodexAccount(accountId) : null;
    try {
      insertTurnUsage({
        sessionId: live.threadId ?? "",
        model: usage.model,
        inputTokens: usage.inputTokens,
        outputTokens: usage.outputTokens,
        cacheReadTokens: usage.cacheReadTokens,
        cacheWriteTokens: usage.cacheWriteTokens,
        contextWindow: usage.contextWindow,
        costUsd: usage.costUsd,
        // A cache miss alone does not prove a process restart: a first turn and
        // an evicted prompt cache look the same on the wire. Keep this false
        // until the provider has an explicit lifecycle reason to record.
        coldStart: false,
        ...(accountId ? { accountId } : {}),
        ...(account?.label ? { accountLabel: account.label } : {}),
      });
    } catch (err) {
      usageLog.warn(`failed to persist codex usage: ${(err as Error).message}`);
    }
  }

  /**
   * Which of the user's own codex MCP servers to switch off for an Assistant session on this
   * app-server, read from the config it loaded. Throws (and so refuses the session) on a name
   * clash or a config that cannot be read.
   */
  /**
   * An ordinary session's own codex MCP servers, read from the config this app-server loaded, each
   * set to ask before every call so the call reaches PPM's approval pipeline (Smart approvals: a
   * read-only tool runs, a hard limit asks, the rest per the chat's mode). A config that cannot be
   * read leaves the servers as the user set them, with a warning: the session still starts.
   */
  /**
   * Sets the user's own MCP servers to ask. A config Codex cannot report refuses the chat
   * (`CodexMcpConfigUnreadableError`), as an Assistant session is refused: starting anyway would
   * let those servers act unasked.
   */
  private async planSmartMcpPrompts(live: LiveSession, client: CodexJsonRpcClient): Promise<void> {
    // Bypass with the always-ask limits off asks for nothing, so nothing is set to ask.
    if (isUncheckedBypass(live.permission)) {
      live.promptUserServers = [];
      return;
    }
    try {
      live.promptUserServers = await readCodexMcpServerNames(client, live.cwd);
    } catch (e) {
      log.warn(`refusing a codex chat: ${redactTruncate((e as Error).message, 300)}`);
      throw e;
    }
  }

  private async planAssistantMcp(live: LiveSession, client: CodexJsonRpcClient): Promise<void> {
    const assistant = live.assistant!;
    assistant.disableUserServers = await planAssistantCodexMcp(client, live.cwd, {
      ownServer: !!assistant.mcp,
      sessionTools: !!live.sessionCollabMcp,
      privateNames: (assistant.servers ?? []).filter((s) => s.enabled).map((s) => s.name),
    });
    if (assistant.disableUserServers.length > 0) {
      log.info(`assistant session: switched off ${assistant.disableUserServers.length} of the user's codex MCP server(s)`);
    }
    try {
      assistant.disableSkills = await planAssistantCodexSkills(client, live.cwd);
    } catch (e) {
      // Their catalogue is already out of the prompt; only a skill named in a message gets through.
      assistant.disableSkills = [];
      log.warn(`assistant session: could not list codex skills to switch off: ${redactTruncate((e as Error).message, 200)}`);
    }
  }

  private handleServerRequest(live: LiveSession, req: ServerRequest): void {
    const method = req.method;
    // An Assistant session's MCP tools ask before every call: the question becomes an approval
    // card, answered allow or deny. Any other session declines MCP elicitations as before.
    // Every session's MCP tools ask now: an ordinary session's user servers are set to prompt
    // (`planSmartMcpPrompts`), and PPM's approval pipeline answers or shows each one.
    const mcpApproval = codexMcpApproval(method, req.params);
    if (mcpApproval) {
      const ppmReqId = crypto.randomUUID();
      live.pendingApprovals.set(ppmReqId, { codexId: req.id, method, mcpApproval, ...approvalItem(req.params) });
      live.channel.push({ type: "approval_request", requestId: ppmReqId, tool: mcpApproval.tool, input: redactFields(mcpApproval.input) });
      this.stopAtSafePoint(live);
      return;
    }
    if (live.assistant && isApprovalMethod(method)) {
      void this.answerAssistantApproval(live, req);
      return;
    }
    if (isApprovalMethod(method)) {
      const ppmReqId = crypto.randomUUID();
      live.pendingApprovals.set(ppmReqId, { codexId: req.id, method, ...approvalItem(req.params) });
      live.channel.push({ type: "approval_request", requestId: ppmReqId, tool: approvalToolLabel(method, req.params), input: approvalInput(method, req.params) });
      this.stopAtSafePoint(live);
      return;
    }
    if (method === "item/tool/requestUserInput") {
      const ppmReqId = crypto.randomUUID();
      const questions = (req.params as { questions?: unknown })?.questions;
      live.pendingApprovals.set(ppmReqId, { codexId: req.id, method, questions });
      // The card is read from the request as received, not from a capped string: its questions
      // and options are what the user answers, and answers come back keyed by the same ids.
      const normalized = normalizeCodexQuestions(req.params);
      live.channel.push({ type: "approval_request", requestId: ppmReqId, tool: "AskUserQuestion", input: { questions: normalized }, questions: normalized });
      return;
    }
    // permissions/* response is a granted-profile, not a decision → decline.
    // Any other server request → decline so codex never hangs waiting.
    this.respondOnce(live, req.id, null, "unsupported server request");
  }

  /**
   * An Assistant session's command or file-change approval: a command the read-only check passes
   * is accepted and a file change it may not make is declined, both without a card; anything else
   * becomes the card it always was.
   */
  private async answerAssistantApproval(live: LiveSession, req: ServerRequest): Promise<void> {
    const method = req.method as ApprovalMethod;
    const ids = this.sessionIdsOf(live);
    const sessionId = live.threadId ?? ids[0] ?? "?";
    const outcome = await codexAssistantApprovalAnswer(method, req.params, ids);
    if (live.client.isClosed || live.answeredCodexIds.has(req.id)) return;
    if (outcome.answer === "accept") {
      if (outcome.itemId) (live.autoApprovedItems ??= new Set()).add(outcome.itemId);
      this.respondOnce(live, req.id, decisionFor(method, true));
      recordAssistantAutoAllow(sessionId, this.id, approvalToolLabel(method, req.params), "readonly", outcome.reason, outcome.itemId);
      return;
    }
    logAssistantDecision(sessionId, approvalToolLabel(method, req.params), outcome.answer, outcome.reason);
    if (outcome.answer === "decline") {
      this.respondOnce(live, req.id, decisionFor(method, false));
      return;
    }
    const ppmReqId = crypto.randomUUID();
    live.pendingApprovals.set(ppmReqId, { codexId: req.id, method });
    live.channel.push({ type: "approval_request", requestId: ppmReqId, tool: approvalToolLabel(method, req.params), input: approvalInput(method, req.params) });
  }

  /** Every id the provider holds this session under: the one it was created with and Codex's thread id. */
  private sessionIdsOf(live: LiveSession): string[] {
    const ids: string[] = [];
    for (const [id, v] of this.live) if (v === live) ids.push(id);
    return ids;
  }

  resolveApproval(requestId: string, approved: boolean, data?: unknown): void {
    for (const live of this.live.values()) {
      const pending = live.pendingApprovals.get(requestId);
      if (!pending) continue;
      live.pendingApprovals.delete(requestId);
      if (pending.mcpApproval) {
        this.respondOnce(live, pending.codexId, codexMcpApprovalResponse(pending.mcpApproval, approved));
      } else if (pending.method === "item/tool/requestUserInput") {
        this.respondOnce(live, pending.codexId, buildUserInputResponse(pending.questions, approved ? data : undefined));
      } else if (isApprovalMethod(pending.method)) {
        this.respondOnce(live, pending.codexId, decisionFor(pending.method as ApprovalMethod, approved));
      }
      return;
    }
  }

  /** Idempotent + EPIPE-safe single response to a server request. */
  private respondOnce(live: LiveSession, codexId: number | string, result: unknown, errorMsg?: string): void {
    if (live.answeredCodexIds.has(codexId)) return;
    live.answeredCodexIds.add(codexId);
    if (errorMsg) live.client.respondError(codexId, errorMsg);
    else live.client.respond(codexId, result);
  }

  private declinePending(live: LiveSession): void {
    for (const [, pending] of live.pendingApprovals) {
      if (pending.mcpApproval) this.respondOnce(live, pending.codexId, codexMcpApprovalResponse(pending.mcpApproval, false, true));
      else if (pending.method === "item/tool/requestUserInput") this.respondOnce(live, pending.codexId, { answers: {} });
      else if (isApprovalMethod(pending.method)) this.respondOnce(live, pending.codexId, decisionFor(pending.method as ApprovalMethod, false, true));
      else this.respondOnce(live, pending.codexId, null, "session ended");
    }
    live.pendingApprovals.clear();
  }

  // ── Lifecycle ──
  abortQuery(sessionId: string, _source?: string): void {
    const live = this.live.get(sessionId);
    if (!live) return;
    this.declinePending(live);
    const proc = live.client.process;
    const pid = live.client.pid;
    live.client.close();
    if (process.platform === "win32" && pid) killProcessTree(pid);
    else if (proc) setTimeout(() => { try { proc.kill("SIGKILL"); } catch { /* dead */ } }, 2000).unref?.();
    // A migrated session is reachable under both its original id and its thread
    // id; leaving either behind would hand out a dead session later.
    for (const [k, v] of this.live) if (v === live) this.live.delete(k);
    live.channel.done();
  }

  /** Alias used by the WS consumer's teardown path (parity with Claude provider). */
  closeStreamingSession(sessionId: string): void {
    this.abortQuery(sessionId, "close_streaming");
  }

  private handleClose(live: LiveSession): void {
    // abortQuery forgets the session before it closes the client, so one still listed here
    // is an app-server that exited on its own.
    let unexpected = false;
    for (const [k, v] of this.live) if (v === live) { this.live.delete(k); unexpected = true; }
    if (unexpected) {
      log.error(`session=${live.threadId ?? "?"} app-server pid=${live.client.pid ?? "?"} exited unexpectedly turnInFlight=${!!live.turnInFlight}`);
    }
    live.channel.done();
  }

  /** Whether a running app-server was spawned with `token` in its environment. */
  private holdsToken(token: string): boolean {
    for (const live of this.live.values()) {
      if (live.client.isClosed) continue;
      if (live.assistant?.mcp?.token === token || live.tabToolsMcp?.token === token || live.designMcp?.token === token
        || live.dbToolsMcp?.token === token || live.sessionCollabMcp?.token === token) return true;
    }
    return false;
  }

  /**
   * What a `next` follow-up handed to {@link pushMessage} right now would do: join the running
   * turn (`inserted`, a steer), wait for it in the queue (`queued`), or open a turn (`started`).
   * Null with no live app-server. A steer codex later refuses falls back to the queue.
   */
  followUpDisposition(sessionId: string): "inserted" | "queued" | "started" | null {
    const live = this.live.get(sessionId);
    if (!live || live.client.isClosed) return null;
    if (live.checkingDailyGuard) return "queued";
    if (!live.turnInFlight) return "started";
    return this.canSteer(live) ? "inserted" : "queued";
  }

  hasStreamingSession(sessionId: string): boolean {
    const live = this.live.get(sessionId);
    return !!live && !live.client.isClosed;
  }

  /**
   * Still in the queue, or taken from it and not yet named by codex. While the daily guard is
   * being asked the message being started is in neither place, so that counts as still waiting.
   */
  isMessageQueued(sessionId: string, clientMessageId: string): boolean {
    const live = this.live.get(sessionId);
    if (!live || live.client.isClosed) return false;
    return live.checkingDailyGuard
      || live.startingTurn?.clientMessageId === clientMessageId
      || live.pendingTurns.some((q) => q.opts?.clientMessageId === clientMessageId);
  }

  /**
   * Names the session's thread in codex itself (`thread/name/set`), so codex's own thread list
   * shows the title PPM shows. Needs a live app-server that already has the thread; false when
   * there is none, or when the codex build does not know the method — PPM's title stands either way.
   */
  async setThreadName(sessionId: string, name: string): Promise<boolean> {
    const live = this.live.get(sessionId);
    if (!live || live.client.isClosed || !live.threadId) return false;
    try {
      await live.client.request("thread/name/set", { threadId: live.threadId, name }, CONTROL_REQUEST_TIMEOUT_MS);
      return true;
    } catch (e) {
      log.warn(`thread=${live.threadId} could not be named: ${redactTruncate((e as Error)?.message ?? String(e), 200)}`);
      return false;
    }
  }

  /** Kill all live subprocesses — wired into server shutdown. */
  cleanupAll(): void {
    for (const sessionId of [...this.live.keys()]) this.abortQuery(sessionId, "cleanup");
  }

  // ── History ──
  async getMessages(sessionId: string): Promise<ChatMessage[]> {
    const live = this.live.get(sessionId);
    if (live && !live.client.isClosed) {
      const inflight: ChatMessage[] = live.currentAssistant
        ? [{ id: "inflight", role: "assistant", content: live.currentAssistant, timestamp: new Date().toISOString(), ...(live.activeTurnId ? { turnId: live.activeTurnId } : {}) }]
        : [];
      return [...live.history, ...live.transcript, ...inflight];
    }
    // Fail-closed: only return rollout messages attributable to this project's cwd.
    const cwd = this.sessions.get(sessionId)?.projectPath || getSessionProjectPath(sessionId);
    if (!cwd) return [];
    for (const dir of codexSessionsDirs(sessionId)) {
      const messages = await getRolloutMessagesAsync(dir, sessionId, cwd);
      if (messages.length) return messages;
    }
    return [];
  }

  /**
   * Every message of the thread, the stretches before each compaction included — `getMessages`
   * starts over at the last one, the way codex resumes. Read from the rollout even while the
   * thread is live: the search index and the turn index want the record, not the live view.
   * The same fail-closed cwd guard as `getMessages`.
   */
  async getFullMessages(sessionId: string): Promise<ChatMessage[]> {
    const cwd = this.sessions.get(sessionId)?.projectPath || getSessionProjectPath(sessionId);
    if (!cwd) return [];
    for (const dir of codexSessionsDirs(sessionId)) {
      const messages = await getRolloutMessagesAsync(dir, sessionId, cwd, { full: true });
      if (messages.length) return messages.filter((m) => !m.synthetic);
    }
    return [];
  }

  /**
   * Fork/rewind at a message (edit-message + branch). Codex has no fork-up-to-id,
   * so we `thread/fork` (full copy) then `thread/rollback` to drop the turns after
   * the anchor. Returns the new thread id; the caller resends the edited message.
   */
  async forkAtMessage(sessionId: string, messageId: string, opts?: { title?: string; dir?: string }): Promise<{ sessionId: string }> {
    const cwd = this.sessions.get(sessionId)?.projectPath || getSessionProjectPath(sessionId) || opts?.dir || process.cwd();
    const msgs = await this.getMessages(sessionId);
    const idx = msgs.findIndex((m) => (m.sdkUuid ?? m.id) === messageId);
    if (idx < 0) throw new Error("fork anchor message not found in transcript");
    // One user message per codex turn — count those up to the anchor (robust when a
    // turn carries tool calls + a final answer = multiple assistant messages).
    const turnsToKeep = msgs.slice(0, idx + 1).filter((m) => m.role === "user").length;

    // Reuse the source session's already-running app-server when it's live (the
    // common edit case — the user was just chatting it). thread/fork copies a new
    // thread and thread/rollback targets that copy, so the source's live thread is
    // untouched. Avoids a ~10s cold `bun x @openai/codex app-server` spawn +
    // initialize handshake on every edit; only spawn a throwaway client as fallback.
    const liveSrc = this.live.get(sessionId);
    const reuse = !!liveSrc && !liveSrc.client.isClosed;
    const client = reuse ? liveSrc!.client : new CodexJsonRpcClient();
    try {
      if (!reuse) {
        client.start({ cwd });
        await client.request("initialize", { clientInfo: CLIENT_INFO, capabilities: CAPABILITIES }, CONTROL_REQUEST_TIMEOUT_MS);
        client.notify("initialized");
      }
      const forkRes = await client.request<{ thread?: { id?: string; turns?: unknown[] } }>("thread/fork", { threadId: sessionId, cwd });
      const forkId = extractThreadId(forkRes);
      if (!forkId) throw new Error("thread/fork returned no thread id");
      const totalTurns = Array.isArray(forkRes?.thread?.turns) ? forkRes.thread!.turns!.length : turnsToKeep;
      const drop = Math.max(0, totalTurns - turnsToKeep);
      if (drop > 0) await client.request("thread/rollback", { threadId: forkId, numTurns: drop });
      setSessionMetadata(forkId, undefined, cwd);
      setSessionProvider(forkId, this.id);
      return { sessionId: forkId };
    } finally {
      if (!reuse) client.close();
    }
  }

  // ── Capability probes ──
  /**
   * Whether `bun x @openai/codex` runs here, and when it does not, why.
   *
   * The reason is the point: a failure is rarely "codex is not installed" —
   * bun fetches the package on demand — it is usually the manifest refresh
   * failing on a host whose network is not up yet. `retryable` is what tells
   * the registry to ask again instead of hiding the provider until the next
   * restart; only a missing bun is hopeless, since nothing can run without it.
   */
  async probe(): Promise<ProviderProbeResult> {
    let cmd: string[];
    try {
      cmd = codexCommand("--version");
    } catch (e) {
      return { ok: false, reason: (e as Error).message, retryable: false };
    }
    try {
      const proc = Bun.spawn(cmd, {
        stdout: "pipe", stderr: "pipe",
      });
      // 30s: a cold `bun x` may download the package, and the probe runs during
      // heavy concurrent server startup where process spawn can be starved.
      let timedOut = false;
      const timeout = setTimeout(() => {
        timedOut = true;
        try { proc.kill(); } catch { /* ignore */ }
      }, 30_000);
      await proc.exited;
      clearTimeout(timeout);
      if (proc.exitCode === 0) return { ok: true };
      const stderr = timedOut ? "" : await new Response(proc.stderr).text();
      return {
        ok: false,
        retryable: true,
        reason: timedOut
          ? "`bun x @openai/codex --version` timed out after 30s"
          : redactTruncate(stderrReason(stderr), 200) || `\`bun x @openai/codex --version\` exited ${proc.exitCode}`,
      };
    } catch (e) {
      return { ok: false, reason: (e as Error).message, retryable: true };
    }
  }

  async isAvailable(): Promise<boolean> {
    return (await this.probe()).ok;
  }

  /**
   * One prompt, one answer on a short-lived app-server of its own, in `<ppm dir>/one-shot`,
   * on an ephemeral thread, so nothing reaches the chat list. Without `accountId` it runs on
   * the machine's own ~/.codex login; callers that rotate accounts name one.
   */
  async completeOnce(input: OneShotInput): Promise<OneShotResult> {
    const account = input.accountId ? getCodexAccount(input.accountId) : null;
    if (input.accountId && !account) throw new OneShotError("NO_ACCOUNT", "That Codex account no longer exists");
    const cwd = join(getPpmDir(), "one-shot");
    mkdirSync(cwd, { recursive: true });
    const result = await codexCompleteOnce(input, { cwd, ...(account ? { codexHome: account.home, accountId: account.id } : {}) });
    return account ? { ...result, accountId: account.id } : result;
  }

  async listModels(): Promise<ModelOption[]> {
    if (this.modelsCache && Date.now() < this.modelsCache.expiry) return this.modelsCache.models;
    if (!this.modelsPending) {
      this.modelsPending = this.loadModels().finally(() => { this.modelsPending = null; });
    }
    // A refresh must not block the picker once a successful list is available.
    if (this.modelsCache) return this.modelsCache.models;
    return this.modelsPending;
  }

  private async loadModels(): Promise<ModelOption[]> {
    // Read on the login a new chat would run on. Without a CODEX_HOME the app-server uses the
    // machine's own ~/.codex login, which is right only when a chat would too: on a machine
    // that manages accounts it is usually stale, and its failed refreshes filled the log.
    let login: CodexListingLogin;
    try {
      login = await codexLoginForListing();
    } catch (err) {
      this.warnListFailure("model/list", "unresolved", err);
      return this.modelsCache?.models ?? [];
    }
    if (login.kind === "none") {
      // A chat would be refused too, so there is nothing to read the list on. Keep what we had.
      log.debug(`model/list skipped: ${login.reason}`);
      return this.modelsCache?.models ?? [];
    }
    const account = login.kind === "account" ? login.account : null;
    const accountId = account ? account.id.slice(0, 8) : "ambient";
    const client = new CodexJsonRpcClient();
    try {
      client.start({ cwd: process.cwd(), ...(account ? { codexHome: account.home } : {}) });
      await client.request("initialize", { clientInfo: CLIENT_INFO, capabilities: CAPABILITIES }, CONTROL_REQUEST_TIMEOUT_MS);
      client.notify("initialized");
      const all: unknown[] = [];
      let cursor: string | null = null;
      do {
        const res: ModelListResponse = await client.request<ModelListResponse>("model/list", { cursor }, CONTROL_REQUEST_TIMEOUT_MS);
        if (Array.isArray(res?.data)) all.push(...res.data);
        cursor = res?.nextCursor ?? null;
      } while (cursor);
      const models = parseModelList(all);
      if (models.length > 0) this.modelsCache = { models, expiry: Date.now() + MODELS_CACHE_TTL };
      return models;
    } catch (err) {
      // The picker keeps what it had either way; this is the only record of why.
      this.warnListFailure("model/list", accountId, err);
      // A refused login benches the account now rather than at the next usage sweep.
      if (account && isCodexAuthFailure(codexErrorText(err))) {
        markCodexAccountAuthFailed(account.id, redactTruncate(codexErrorText(err), 256));
      }
      return this.modelsCache?.models ?? [];
    } finally {
      client.close();
    }
  }

  /**
   * The skills codex itself would resolve for `cwd`, asked of codex rather than
   * discovered from disk.
   *
   * Two reasons it has to come from the app-server. Codex's built-ins live under
   * `$CODEX_HOME/skills/.system/`, and PPM points CODEX_HOME at a per-account
   * directory — so scanning the ambient `~/.codex` reads a different, possibly
   * stale set than the session will actually run. And the app-server is the only
   * source of `enabled` and of the `interface` block (display name, icons) that
   * the picker shows.
   *
   * Cached briefly per (cwd, account): the list changes when the user installs a
   * skill, which should show up without a restart, but a picker keystroke must
   * not spawn an app-server.
   */
  invalidateSkillsCache(): void {
    this.skillsCache.clear();
  }

  async listSkills(sessionId?: string, cwdHint?: string): Promise<CodexSkill[]> {
    const cwd = (sessionId ? getSessionProjectPath(sessionId) : null) || cwdHint || process.cwd();
    // Reuse the account already bound to the session; resolving afresh here
    // would advance a round-robin strategy for a mere UI listing. A session with
    // no binding yet (its first turn is being prepared) lists with the account
    // that will certainly serve it, when that is knowable without choosing one:
    // the ambient home can hold a different set of skills.
    const accountId = sessionId ? getSessionCodexAccount(sessionId) : null;
    const home = (accountId ? getCodexAccount(accountId)?.home : peekCodexAccount()?.home) ?? undefined;

    const key = `${cwd}\0${home ?? ""}`;
    const hit = this.skillsCache.get(key);
    if (hit && Date.now() < hit.expiry) return hit.skills;

    const pending = this.skillsPending.get(key);
    if (pending) return pending;

    const request = this.fetchSkills(key, cwd, home);
    this.skillsPending.set(key, request);
    try {
      return await request;
    } finally {
      this.skillsPending.delete(key);
    }
  }

  private async fetchSkills(key: string, cwd: string, home: string | undefined): Promise<CodexSkill[]> {
    const client = new CodexJsonRpcClient();
    try {
      client.start({ cwd, codexHome: home });
      await client.request("initialize", { clientInfo: CLIENT_INFO, capabilities: CAPABILITIES }, CONTROL_REQUEST_TIMEOUT_MS);
      client.notify("initialized");
      const skills = parseSkillList(await client.request("skills/list", {}, CONTROL_REQUEST_TIMEOUT_MS));
      if (skills.length > 0) this.skillsCache.set(key, { skills, expiry: Date.now() + SKILLS_CACHE_TTL });
      return skills;
    } catch (err) {
      // CODEX_HOME is <ppm dir>/codex-accounts/<account id>.
      this.warnListFailure("skills/list", home ? basename(home) : "ambient", err);
      return [];
    } finally {
      client.close();
    }
  }

  private warnListFailure(method: string, account: string, err: unknown): void {
    const now = Date.now();
    const last = this.listFailureWarned.get(method);
    if (last && now - last.at < 60_000) { last.suppressed++; return; }
    this.listFailureWarned.set(method, { at: now, suppressed: 0 });
    const more = last?.suppressed ? ` (+${last.suppressed} more since the last warning)` : "";
    log.warn(`${method} failed account=${account}: ${loggableError(err)}${more}`);
  }

  /** Read the session's account without advancing the account-selection strategy. */
  async getUsage(sessionId?: string, pickedAccountId?: string): Promise<UsageInfo> {
    // Idempotent, and needed because a caller can reach the provider before the
    // server has started background polling — an unregistered source would make
    // the shared layer answer {} instead of reading codex.
    registerUsageSource(codexUsageSource);
    // An unopened chat has a claimed account but no session binding yet.
    // Read that exact account without advancing the selection strategy.
    const accountId = sessionId ? getSessionCodexAccount(sessionId) : pickedAccountId ?? null;
    const bound = accountId ? getCodexAccount(accountId) : null;
    if (bound) {
      // Through the shared layer, so this answers from the cache or the stored
      // snapshot and only reaches codex when nothing is known yet — the same
      // path Claude's usage takes. It used to spawn an app-server inline on
      // every miss, on the HTTP request's own thread of control.
      return {
        ...await getOrFetchUsage(this.id, bound.id),
        activeAccountId: bound.id,
        activeAccountLabel: bound.label,
      };
    }

    // No binding or explicit tab claim — a session binds on its first send. Name the account
    // that will serve it, but do NOT read its quota: that spawns an app-server
    // against a login which is not yet this session's, and which a round-robin
    // or lowest-usage pick may never hand it. So the toolbar can say WHO will
    // answer without PPM touching that account on a session's behalf before
    // the session owns it. Quota is read once a tab claims it or a session binds it.
    //
    // Skipped when the session names an account that no longer exists: naming
    // a different one there would be a lie about a binding that already failed.
    const pending = accountId ? null : peekCodexAccount();
    if (pending) return { activeAccountId: pending.id, activeAccountLabel: pending.label };

    // Managed accounts are assigned on first send; don't show an unrelated
    // ambient login while that assignment is pending or the binding is missing.
    //
    // Disabled ones do not count towards "managed accounts exist": with every one switched
    // off the selector returns null and chats really do run on the ambient ~/.codex login,
    // so that is the login whose usage belongs here.
    const selectable = listCodexAccounts().filter((a) => a.status !== "disabled");
    if (accountId || selectable.length > 0) return {};
    return getOrFetchUsage(this.id, AMBIENT_ACCOUNT_KEY);
  }
}
