import { decodeMessageBlocks } from "../shared/chat-message-blocks.ts";
import { isMinimalMode } from "../services/runtime-mode.ts";
import type { StripMode } from "../services/transcript-images.ts";
import {
  type Query,
  listSessions as sdkListSessions,
  getSessionInfo as sdkGetSessionInfo,
} from "@anthropic-ai/claude-agent-sdk";
import { readSessionMessages } from "./claude-transcript-tail.ts";
import { query } from "./claude-cli-process-group.ts";
import { claudeHardLimits } from "../services/smart-approval/smart-approval-context.ts";
import { hardLimitsInBypass } from "../services/smart-approval/hard-limits-in-bypass.ts";
import { allowedToolsFor, assistantDisallowedTools, assistantMcpServers, buildModelQueryOptions, CLAUDE_SETTING_SOURCES, buildSystemPromptOption, buildToolHooks, CLAUDE_DB_TOOLS, CLAUDE_SESSION_COLLAB_TOOLS, CLAUDE_TAB_TOOLS, dbToolsMcpServers, designMcpServers, extensionMcpServers, fileWriteTarget, moveMcpServersToConfigFile, preToolUseDecision, READ_ONLY_TOOLS, sessionCollabMcpServers, shellHookCall, tabToolsMcpServers, withSessionTokenMasked } from "./claude-agent-sdk-query-options.ts";
import { SESSION_COLLAB_MCP_PATH, sessionCollabMcpAccessFor } from "../services/session-collab/session-collab-tokens.ts";
import { localServerBaseUrl } from "../services/server-listen-address.ts";
import { TAB_TOOLS_MCP_PATH, tabToolsMcpAccessFor } from "../services/tab-tools-mcp/tab-tools-mcp-tokens.ts";
import { DB_TOOLS_MCP_PATH, dbToolsMcpAccessFor } from "../services/db-ai-tools/db-ai-tools-tokens.ts";
import { aiConnections } from "../services/db-ai-tools/db-ai-connections.ts";
import { extensionCliHint } from "../services/extension-cli-hint.ts";
import { DB_TOOLS } from "../shared/db-ai-tools.ts";
import { OPEN_PREVIEW_TOOL } from "../shared/tab-open-protocol.ts";
import { anyPpmToolOn, ppmToolOn, SESSION_TOOLS, TAB_TOOLS } from "../shared/ppm-tools.ts";
import { captureBaseline } from "../services/session-file-baselines/session-file-baselines.service.ts";
import { observeFile } from "../services/session-file-baselines/session-file-history.ts";
import { beginShellCommand, endShellCommand, noteFileToolWrite } from "../services/session-file-baselines/shell-change-tracker.ts";
import { WarmSpares, spawnFingerprint } from "./claude-warm-spare.ts";
import { LivePermissionMode, switchLivePermissionMode } from "./claude-live-permission-mode.ts";
import type { LiveModeSwitch } from "../types/chat.ts";
import { hiddenBuiltinCronTools } from "./claude-builtin-cron.ts";
import { ppmTasksAttachFor } from "../services/ppm-tasks/tools/ppm-task-tool-caller.ts";
import { isOrgEnabled } from "../services/org/org-settings.ts";
import { PromptTurnBinder } from "./claude-prompt-turn-binder.ts";
import { CONTINUE_NUDGE } from "../shared/user-prompt-kind.ts";
import { APPROVAL_WAKE, ApprovalQueue } from "./claude-approval-queue.ts";
import { EFFORT_ENV_VAR, effortStatusFromCli, estimateEffortStatus, userSettingsFile, type EffortSettingsQuery } from "./claude-effort-status.ts";
import type { EffortStatus } from "../shared/effort-status.ts";
import { withTimeout } from "../services/mcp-oauth/mcp-control-query.ts";
import { CLAUDE_DESIGN_CHECK_TOOL } from "../services/design/mcp/design-mcp-tool.ts";
import { designToolDecision } from "../services/design/design-tool-policy.ts";
import { assistantClaudeDecision, logAssistantDecision, recordAssistantAutoAllow, type AssistantDecision } from "../services/assistant/assistant-shell-decision.ts";
import { assistantPolicySwitches } from "../services/assistant/assistant-settings.service.ts";
import { assistantShellEnv } from "../services/assistant/assistant-shell-env.ts";
import { clampBoundPermissionMode, extensionToolDecision } from "./extension-tool-policy.ts";
import { CLAUDE_MODELS } from "../types/claude-models.ts";
import { isImageLimitRejection } from "./image-limit-detection.ts";
import { claudeCompleteOnce } from "./claude-complete-once.ts";
import { parseUsageLimitReset } from "./claude-usage-limit-reset.ts";
import type {
  AIProvider,
  OneShotInput,
  OneShotResult,
  PrewarmInput,
  Session,
  SessionConfig,
  SessionInfo,
  ChatEvent,
  ChatMessage,
  ModelOption,
} from "./provider.interface.ts";
import { configService } from "../services/config.service.ts";
import { resolveSuggestionSettings } from "../shared/next-message-suggestions.ts";
import { withSharedContext, stripSharedContext, withAddedSharedContext } from "../shared/provider-context.ts";
import { cliSignedOutMessage, isCliSignInRequest, isEchoOfResultError, isSessionMissingResult, resultErrorText, resumeRecoveryOn, SESSION_MISSING_SUBTYPE, sessionMissingMessage } from "./claude-session-missing.ts";
import { buildResumeHandoff, type ResumeHandoff } from "../services/session-trace/resume-handoff.ts";
import { mcpConfigService } from "../services/mcp-config.service.ts";
import { listInheritedClaudeMcpServers } from "../services/claude-code-mcp.service.ts";
import { updateFromSdkEvent } from "../services/claude-usage.service.ts";
import { getSessionProjectPath, setSessionMetadata, getSessionTitle, setSessionTitle, getSessionTitles, insertTurnUsage, getSessionAccount } from "../services/db.service.ts";
import { SUBSCRIPTION_PROMPT_CACHE_TTL_MS, API_KEY_PROMPT_CACHE_TTL_MS } from "../services/subprocess-retention.ts";
import { buildTurnUsage, formatTurnUsageLog, messageContextTokens, messageCacheTtl, contextWindowOf } from "../shared/turn-usage.ts";
import { accountSelector } from "../services/account-selector.service.ts";
import { accountService, type AccountWithTokens } from "../services/account.service.ts";
import { parseSessionMessage, mergeToolResultMessages, nestChildEventsAcrossMessages, parseJsonlTranscript, fullParseWindow } from "../services/jsonl-transcript-parser.ts";
import { applyBackgroundAgentStatus } from "../shared/background-agent-status.ts";
import { mergeSubagentChildren, resolveSessionDir } from "../services/subagent-transcript-merger.ts";
import { claudeProjectsRoot } from "../services/agent-transcript/claude-projects-root.ts";
import { readCompactions, applyCompactions } from "../services/compaction-savings.ts";
import { stringifyToolResultContent } from "../shared/tool-result-content.ts";
import { isCompiledBinary } from "../services/autostart-generator.ts";
import { resolveClaudeCliPath } from "../services/claude-cli-resolver.ts";
import { resolve, dirname } from "node:path";
import { existsSync, mkdirSync, readdirSync, unlinkSync, readFileSync, statSync } from "node:fs";
import { homedir, totalmem } from "node:os";
import { AI_CHAT_MARK } from "../services/ai-chat-env.ts";
import { ppmInstanceEnv } from "../services/ppm-instance-env.ts";
import { getPpmDir } from "../services/ppm-dir.ts";
import { createLogger } from "../services/logger.ts";
import { sentFileGrants } from "../services/assistant/assistant-sent-file-grants.ts";

const log = createLogger("sdk");
const usageLog = createLogger("usage");
const mcpControlLog = createLogger("mcp-control");

/** Where the CLI PPM spawns writes transcripts: `CLAUDE_CONFIG_DIR`-aware, read per call. */
const claudeProjectsDir = (): string => resolve(claudeProjectsRoot());
/** A running CLI answers `get_settings` in a few ms; this only bounds one that never does. */
const EFFORT_READ_TIMEOUT_MS = 5_000;

/**
 * Resolve the Claude CLI the SDK should spawn.
 *
 * Source (bun/npm) installs: return undefined — the SDK finds its own CLI in
 * node_modules (leaving behavior untouched). Compiled binaries have no
 * node_modules, so we point the SDK at a resolved CLI (system claude, or the
 * `cli/` shipped beside the binary). Returns undefined + logs a clear error when
 * nothing is found, so the user sees an actionable message rather than the raw
 * SDK "native CLI not found".
 */
/** Whether new Claude chat subprocesses start with Claude's own next-message suggestions on. */
function claudeNativeSuggestionsOn(): boolean {
  const s = resolveSuggestionSettings((configService.get("ai") as { next_message_suggestions?: unknown } | undefined)?.next_message_suggestions);
  return s.enabled && s.claude_native;
}

export function resolveCliExecutablePath(
  cliCommandOverride?: string,
  compiled: boolean = isCompiledBinary(),
): string | undefined {
  if (!compiled) return undefined;

  const override = process.env.PPM_CLAUDE_CLI || cliCommandOverride || undefined;
  const cliPath = resolveClaudeCliPath({
    platform: process.platform,
    execDir: dirname(process.execPath),
    pathEnv: process.env.PATH,
    homeDir: homedir(),
    overridePath: override,
    fsExists: (p) => {
      try { return existsSync(p) && statSync(p).isFile(); } catch { return false; }
    },
  });

  if (!cliPath) {
    log.error(
      "No Claude CLI found. This PPM binary needs a 'claude' executable. " +
        "Install Claude Code (https://claude.ai/code), set PPM_CLAUDE_CLI=/path/to/claude, " +
        "or reinstall the PPM release archive (should contain cli/claude). " +
        "Searched: PATH, ~/.claude/local, ~/.local/bin, /usr/local/bin, /opt/homebrew/bin, <binary>/cli.",
    );
    return undefined;
  }
  return cliPath;
}

/** Whether the SDK must run the CLI under `node` (a .js entry) vs spawn it
 *  directly (a native exe / cmd shim). Preserves the prior win32 default when
 *  no explicit CLI path is resolved (source mode). */
export function needsNodeInterpreter(platform: string, cliPath: string | undefined): boolean {
  if (platform !== "win32") return false;
  return cliPath == null || /\.(c|m)?js$/i.test(cliPath);
}

/**
 * Every CLI this provider starts goes through here, so no MCP server — and no token in one —
 * reaches the CLI's command line (`moveMcpServersToConfigFile`). The config file is deleted once
 * the CLI answers its initialize request, which it can only do after reading its arguments.
 */
function startQuery(params: Parameters<typeof query>[0]): Query {
  const { params: handed, release } = moveMcpServersToConfigFile(params);
  let q: Query;
  try {
    q = query(handed);
  } catch (e) {
    release();
    throw e;
  }
  const initialized = (q as Partial<Query>).initializationResult;
  if (typeof initialized === "function") initialized.call(q).then(release, release);
  return q;
}

// ── Streaming Input: message channel for persistent query ──

interface MessageController {
  push(msg: any): void;
  done(): void;
}

function createMessageChannel(): {
  generator: AsyncGenerator<any, void, undefined>;
  controller: MessageController;
} {
  const queue: any[] = [];
  let resolve: ((msg: any) => void) | null = null;
  let isDone = false;

  async function* gen(): AsyncGenerator<any, void, undefined> {
    while (!isDone) {
      if (queue.length > 0) {
        yield queue.shift()!;
      } else {
        const msg = await new Promise<any>((r) => { resolve = r; });
        if (!isDone) yield msg;
      }
    }
  }

  return {
    generator: gen(),
    controller: {
      push(msg: any) {
        if (isDone) return;
        if (resolve) {
          const r = resolve;
          resolve = null;
          r(msg);
        } else {
          queue.push(msg);
        }
      },
      done() {
        isDone = true;
        if (resolve) {
          const r = resolve;
          resolve = null;
          r(null); // Unblock pending promise; isDone prevents yield
        }
      },
    },
  };
}

/** Build a MessageParam with optional image content blocks */
export function buildMessageParam(
  text: string,
  images?: Array<{ data: string; mediaType: string }>,
): { role: 'user'; content: string | any[] } {
  if (!images || images.length === 0) {
    return { role: 'user' as const, content: text };
  }
  const blocks: any[] = [];
  for (const img of images) {
    blocks.push({
      type: 'image',
      source: { type: 'base64', media_type: img.mediaType, data: img.data },
    });
  }
  if (text.trim()) {
    blocks.push({ type: 'text', text });
  }
  return { role: 'user' as const, content: blocks };
}

interface StreamingSession {
  meta: Session;
  query: any;
  controller: MessageController;
  /** Latest user message content — updated on follow-ups for accurate retry */
  lastUserContent: string;
  /** Latest user message images — updated on follow-ups for accurate retry */
  lastUserImages?: Array<{ data: string; mediaType: string }>;
  /** The browser's id for the latest user message, so a re-sent prompt is still bound to it. */
  lastClientMessageId?: string;
  /**
   * A user message has been pushed whose turn has not finished.
   *
   * A crash retry may only re-send a prompt while this is true. Without it the retry re-sent
   * whatever content it could find into a session that was simply idle, and an instruction the
   * user gave hours earlier ran a second time as a real turn.
   */
  awaitingReply?: boolean;
  /**
   * Turns the CLI is running: prompts it submitted (its `UserPromptSubmit` hook ran) whose result
   * has not arrived, oldest first. Unlike `awaitingReply` this covers turns the CLI opens by
   * itself, for a task notification, which PPM sent nothing for and which show no phase change
   * in the chat until their first content arrives (`isTurnInFlight`). A list rather than a flag:
   * the hook for the next prompt can run before the loop reads the previous turn's result.
   */
  openTurns?: Array<{ promptId: string; notification: boolean }>;
  /** A retry pushed a prompt into this subprocess that its CLI has not submitted yet. */
  submitPending?: boolean;
  /** The sign-in this subprocess was started with — see `SubprocessCredential`. */
  credential: SubprocessCredential;
  /** When the query options (MCP servers included) were built; a rebuilt query keeps them. */
  startedAt: number;
}

/** Whether the session's CLI is running a turn, or is about to run one a retry pushed. */
function cliTurnRunning(ss: StreamingSession): boolean {
  return ss.submitPending === true || (ss.openTurns?.length ?? 0) > 0;
}

/** The CLI submitted a prompt: a turn opens, whoever sent it. A prompt id seen already is the same turn. */
function noteTurnOpened(ss: StreamingSession, promptId: unknown, prompt: unknown): void {
  ss.submitPending = false;
  const list = ss.openTurns ??= [];
  const id = typeof promptId === "string" && promptId ? promptId : `unnamed-${Date.now()}-${list.length}`;
  if (list.some((t) => t.promptId === id)) return;
  list.push({ promptId: id, notification: typeof prompt === "string" && prompt.trimStart().startsWith("<task-notification>") });
}

/** A turn's result arrived: the oldest open turn is over (one with no hook seen ends the pending push). */
function noteTurnEnded(ss: StreamingSession): void {
  if (ss.openTurns?.length) ss.openTurns.shift();
  else ss.submitPending = false;
}

/**
 * The OAuth token a CLI subprocess holds, fixed for its whole life.
 *
 * The CLI cannot renew a token handed to it in `CLAUDE_CODE_OAUTH_TOKEN`: it carries no
 * refresh token, and the CLI's own 401 recovery deliberately keeps a user-supplied token
 * rather than adopting one from disk. Its only other renewal paths — the SDK's
 * `getOAuthToken` callback and the rotated-token file — are enabled for Anthropic's own
 * clients alone (the callback is gated on `CLAUDE_CODE_ENTRYPOINT` being Desktop, Cowork or
 * VS Code). So when PPM renews an account's token, which revokes the previous one, every
 * subprocess still holding it fails its next request. Recording the token per subprocess is
 * what lets the chat layer renew while an account is quiet and restart idle subprocesses
 * onto the new token between turns (`src/server/ws/chat-token-rotation.ts`).
 */
export interface SubprocessCredential {
  accountId: string | null;
  oauthToken: string;
}

function credentialOf(env: Record<string, string | undefined>, accountId: string | undefined): SubprocessCredential {
  return { accountId: accountId ?? null, oauthToken: env.CLAUDE_CODE_OAUTH_TOKEN ?? "" };
}

/**
 * The environment Claude's CLI starts from, and so what every shell command its Bash tool runs
 * inherits, before the account and settings overrides `buildQueryEnv` adds. Exported so a test
 * can run an approved `ppm …` command with exactly what the model's shell would have.
 */
export function claudeChildBaseEnv(opts?: { assistantSession?: boolean }): Record<string, string | undefined> {
  // Terminal `/resume` and the IDE session pickers list with includeProgrammatic: false,
  // which drops every transcript whose entrypoint is sdk-cli/sdk-ts/sdk-py — and sdk-ts is
  // what the SDK stamps when the environment names no entrypoint. That is why sessions
  // started here were invisible to the CLI and the VS Code extension even in the same
  // project. The value reaches the transcript verbatim; telemetry maps unknown ones to
  // "other", so naming ourselves beats borrowing another client's label.
  // AI_CHAT_MARK: `ppm db` run by the model then keeps to the connections available to the AI chat.
  // ppmInstanceEnv: a `ppm …` command the model runs reaches this PPM's database and server.
  const base: Record<string, string | undefined> = { ...process.env, CLAUDE_CODE_ENTRYPOINT: "ppm", ...AI_CHAT_MARK, ...ppmInstanceEnv() };
  // With this variable set, the CLI (2.1.322) removes its Grep and Glob tools and points the
  // model at `grep`/`find` in Bash instead. Listing both tools in `allowedTools` keeps them, but
  // the Assistant and design chats list neither (their policy hooks decide each search), so
  // they alone would lose both. No chat should, so no chat's CLI is handed the variable.
  delete base.EMBEDDED_SEARCH_TOOLS;
  // The CLI's embedded ripgrep (Glob, Grep) reads a config file named by this variable, and
  // one holding `--follow` makes both tools walk through links out of a project. The
  // Assistant's read policy allows a search by the folder it names, so its CLI must never
  // be handed such a file; ordinary chats keep the user's ripgrep setup.
  if (opts?.assistantSession) {
    delete base.RIPGREP_CONFIG_PATH;
    // A `ppm …` command the user approves must reach this instance, not the default folder.
    Object.assign(base, assistantShellEnv());
  }
  return base;
}

/**
 * Pending approval: canUseTool callback creates a promise,
 * yields an approval_request event, then awaits resolution from FE.
 */
interface PendingApproval {
  resolve: (result: { approved: boolean; data?: unknown }) => void;
  sessionId: string;
}

/**
 * AI provider using @anthropic-ai/claude-agent-sdk.
 * Sessions are persisted by Claude Code itself (~/.claude/projects/).
 * Uses canUseTool callback for tool approvals and AskUserQuestion.
 */
export class ClaudeAgentSdkProvider implements AIProvider {
  readonly supportsSharedContext = true;
  readonly supportsDesignInstructions = true;
  readonly supportsAssistantSessions = true;
  readonly supportsExtensionBinding = true;
  id = "claude";
  name = "Claude";

  private activeSessions = new Map<string, Session>();
  private messageCount = new Map<string, number>();
  /**
   * Sessions PPM knew whose transcript Claude Code no longer has, found when they were reopened
   * after a restart (`resumeSession`). Their first message goes through the same recovery as a
   * live "No conversation found" instead of quietly starting a session with no history.
   */
  private missingTranscript = new Set<string>();
  /** Pending approval promises keyed by requestId */
  private pendingApprovals = new Map<string, PendingApproval>();
  /** Active query objects for abort support */
  private activeQueries = new Map<string, { close: () => void }>();
  /** The mode each running CLI is in, as its hooks read it (`setLivePermissionMode`). */
  private livePermission = new Map<string, LivePermissionMode>();
  /** Fork source: ppmSessionId → sourceSessionId (used on first message to fork) */
  private forkSources = new Map<string, string>();
  /** Streaming sessions: persistent query + message channel per session */
  private streamingSessions = new Map<string, StreamingSession>();
  /**
   * Why a session's subprocess was last torn down, kept until the next turn reports its
   * token split. A turn that resumes onto a fresh subprocess re-sends the whole transcript,
   * and this is the only place that knows what made it do so.
   */
  private teardownReasons = new Map<string, string>();
  /** The `--effort` each session's CLI was started with, to set beside what it reports sending. */
  private startedEffort = new Map<string, string | null>();
  /** The API's last rate-limit status per account and limit, so only a change is logged. */
  private rateLimitStatus = new Map<string, string>();
  /** CLIs started for chats that do not exist yet — see `prewarm`. */
  private readonly warmSpares = new WarmSpares<Query>();
  /** Which browser message each prompt the CLI submits was pushed for (`turn_started`). */
  private readonly turnBinder = new PromptTurnBinder();
  /** Hosts with less RAM keep no warm CLI: each one holds ~500 MB while it waits. */
  private minWarmSpareHostMemory = 8 * 1024 ** 3;

  /** Auth-related env keys for diagnostic logging */
  private readonly AUTH_ENV_KEYS = ["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"];

  /**
   * Build env for SDK query.
   * Priority: PPM settings (accounts + base_url) > shell env > "" (block project .env).
   * Auth env vars are ALWAYS explicitly set so the SDK subprocess never falls back
   * to reading the project's .env file (which may contain unrelated API keys).
   */
  /**
   * Recover from a 401/auth error. Strategy:
   *   Attempt 1 (authRetryCount === 0): refresh current account's OAuth token.
   *   Attempt 2+ (authRetryCount >= 1): switch to a different active account.
   * Yields account_retry events so the FE can update streaming state.
   * Returns the new account + incremented retry count, or null if no recovery path remains.
   * Caller is responsible for rebuilding the SDK query with the returned account.
   */
  private async *recoverFromAuthError(opts: {
    sessionId: string;
    account: AccountWithTokens;
    authRetryCount: number;
    maxRetries: number;
    context: string;
  }): AsyncGenerator<ChatEvent, { account: AccountWithTokens; newRetryCount: number } | null, void> {
    const { sessionId, account, authRetryCount, maxRetries, context } = opts;

    // Attempt 1: recover the current account's token.
    if (authRetryCount === 0) {
      // Another session/instance sharing this account may have already refreshed the
      // token since our subprocess launched. Anthropic revokes the previous access
      // token on refresh, so a long-lived subprocess ends up holding a dead token even
      // though its expiry timestamp is still in the future. If the DB already has a
      // newer, unexpired token, ADOPT it instead of forcing another refresh — a
      // redundant refresh would revoke the just-issued token and bounce the 401 back to
      // the other sessions, cascading endless "Token refreshed" retries.
      const nowS = Math.floor(Date.now() / 1000);
      const current = accountService.getWithTokens(account.id);
      if (
        current &&
        current.accessToken !== account.accessToken &&
        (!current.expiresAt || current.expiresAt - nowS > 60)
      ) {
        const label = current.label ?? current.email ?? "Unknown";
        log.warn(`session=${sessionId} (${context}) auth recovery: adopting a token refreshed elsewhere account=${account.id}`);
        yield { type: "account_retry" as const, reason: "Token refreshed", accountId: current.id, accountLabel: label };
        return { account: current, newRetryCount: 1 };
      }
      // DB token matches the one we already tried (genuinely revoked despite a future
      // expiry) — force an actual OAuth refresh.
      try {
        await accountService.refreshAccessToken(account.id, false, true);
        const refreshed = accountService.getWithTokens(account.id);
        if (refreshed) {
          const label = refreshed.label ?? refreshed.email ?? "Unknown";
          log.warn(`session=${sessionId} (${context}) auth recovery: OAuth token refreshed, retrying account=${account.id}`);
          yield { type: "account_retry" as const, reason: "Token refreshed", accountId: refreshed.id, accountLabel: label };
          return { account: refreshed, newRetryCount: 1 };
        }
      } catch (err) {
        log.warn(`session=${sessionId} (${context}) auth recovery: OAuth refresh failed account=${account.id}: ${(err as Error).message}`);
      }
      // Refresh failed — fall through to account switch
    }

    // Attempt 2+: switch to a different active account
    if (authRetryCount < maxRetries) {
      accountSelector.onAuthError(account.id);
      const nextAcc = accountSelector.next();
      if (nextAcc && nextAcc.id !== account.id) {
        const label = nextAcc.label ?? nextAcc.email ?? "Unknown";
        log.warn(`session=${sessionId} (${context}) auth recovery: switching account=${nextAcc.id} from=${account.id}`);
        // The old binding cannot authenticate — move the session so later turns start here.
        accountSelector.bindSession(sessionId, nextAcc.id);
        yield { type: "account_retry" as const, reason: "Switching account", accountId: nextAcc.id, accountLabel: label };
        return { account: nextAcc, newRetryCount: authRetryCount + 1 };
      }
      log.warn(`session=${sessionId} (${context}) no alternate account available for switch`);
    } else {
      log.warn(`session=${sessionId} (${context}) auth retry budget exhausted (${authRetryCount}/${maxRetries})`);
    }
    return null;
  }

  /**
   * Pick an account NOT already rate-limited this turn so a rate-limit retry moves to a
   * genuinely different account instead of re-hammering the exhausted one.
   * Yields an account_retry event on success. Returns the new account, or null if none.
   */
  private async *switchOnRateLimit(
    sessionId: string,
    current: AccountWithTokens | null,
    excludeIds: Set<string>,
  ): AsyncGenerator<ChatEvent, AccountWithTokens | null, void> {
    const nextAcc = accountSelector.next(excludeIds);
    if (nextAcc && nextAcc.id !== current?.id) {
      const label = nextAcc.label ?? nextAcc.email ?? "Unknown";
      log.warn(`session=${sessionId} rate limited — switching to account ${nextAcc.id}`);
      // The bound account is rate limited — move the session rather than bounce back to it.
      accountSelector.bindSession(sessionId, nextAcc.id);
      yield { type: "account_retry" as const, reason: `Rate limited — switching account`, accountId: nextAcc.id, accountLabel: label };
      return nextAcc;
    }
    return null;
  }

  /**
   * Remove the image payloads the API is refusing from a session's transcript.
   *
   * Called mid-turn, with the CLI subprocess for this session already torn down by the retry
   * path, so nothing is appending while the file is rewritten. The transcript is the only
   * place these images live, and the CLI replays it verbatim, so editing the file is the only
   * way to stop them being re-sent.
   *
   * `includeAttachments` reaches the images the user attached, which are normally left alone;
   * `mode` decides whether only images at or over the API's dimension cap go, or all of them.
   * Both widen what is removed, and the caller escalates through them in order — once images
   * are what fails every turn, keeping them costs the whole session.
   */
  private async stripSessionImages(
    sessionId: string,
    mode: StripMode,
    includeAttachments: boolean,
  ): Promise<{ removed: number; bytesFreed: number; reason: string; failed: boolean }> {
    const dir = claudeProjectsDir();
    if (!existsSync(dir)) return { removed: 0, bytesFreed: 0, reason: "no transcript directory", failed: true };
    let jsonlPath = "";
    for (const sub of readdirSync(dir)) {
      const candidate = resolve(dir, sub, `${sessionId}.jsonl`);
      if (existsSync(candidate)) { jsonlPath = candidate; break; }
    }
    if (!jsonlPath) return { removed: 0, bytesFreed: 0, reason: "transcript not found", failed: true };

    try {
      const { stripTranscriptImagesFile } = await import("../services/transcript-images-file.ts");
      const r = await stripTranscriptImagesFile(jsonlPath, mode, { includeAttachments });
      if (r.removed > 0) return { removed: r.removed, bytesFreed: r.bytesFreed, reason: "", failed: false };
      return {
        removed: 0,
        bytesFreed: 0,
        reason: mode === "all"
          ? "no images left in the transcript"
          : includeAttachments
            ? "no image measures over the dimension cap"
            : "no oversized images found",
        failed: false,
      };
    } catch (e) {
      // A throw means the rewrite was refused, most often because the transcript grew while it
      // was being read. That says nothing about whether images are there to remove, so the
      // caller must not read it as "nothing found" and escalate to the lossy pass.
      return { removed: 0, bytesFreed: 0, reason: (e as Error).message, failed: true };
    }
  }

  private buildQueryEnv(
    _projectPath: string | undefined,
    account: { id: string; accessToken: string } | null,
    opts?: { assistantSession?: boolean },
  ): Record<string, string | undefined> {
    const base = claudeChildBaseEnv(opts);

    // Settings base_url has highest priority
    const providerConfig = this.getProviderConfig();

    // Priority: settings api_key > account token > shell env > "" (blocks project .env)
    const settingsApiKey = providerConfig.api_key?.trim() || "";

    let resolvedApiKey: string;
    let resolvedOAuth: string;

    if (settingsApiKey) {
      // Settings api_key overrides everything — treat as direct API key
      resolvedApiKey = settingsApiKey;
      resolvedOAuth = "";
    } else if (account) {
      resolvedApiKey = account.accessToken.startsWith("sk-ant-oat") ? "" : account.accessToken;
      resolvedOAuth = account.accessToken.startsWith("sk-ant-oat") ? account.accessToken : "";
    } else {
      resolvedApiKey = process.env.ANTHROPIC_API_KEY ?? "";
      resolvedOAuth = process.env.CLAUDE_CODE_OAUTH_TOKEN ?? "";
    }

    // Detect self-referencing proxy: if shell env has ANTHROPIC_BASE_URL pointing to
    // PPM's own /proxy endpoint (e.g. from `export` in the same shell), the SDK subprocess
    // would call PPM's proxy instead of the real Anthropic API → infinite 401 loop.
    const shellBaseUrl = process.env.ANTHROPIC_BASE_URL ?? "";
    const isSelfProxy = shellBaseUrl.includes("/proxy");
    if (isSelfProxy && shellBaseUrl) {
      log.warn(`Ignoring self-referencing ANTHROPIC_BASE_URL from shell: ${shellBaseUrl}`);
    }
    const resolvedBaseUrl = providerConfig.base_url
      || (isSelfProxy ? "" : shellBaseUrl)
      || "";
    // Also clear API key from shell if it was paired with the self-referencing proxy URL
    // (it's likely a PPM proxy token, not a real Anthropic key)
    if (isSelfProxy && !settingsApiKey && !account && process.env.ANTHROPIC_API_KEY) {
      resolvedApiKey = "";
      resolvedOAuth = "";
      log.warn(`Clearing shell ANTHROPIC_API_KEY (paired with self-referencing proxy)`);
    }
    const resolvedAuthToken = process.env.ANTHROPIC_AUTH_TOKEN ?? "";

    // Log resolved sources
    if (settingsApiKey) {
      log.debug(`Auth from settings api_key (length=${settingsApiKey.length})`);
    } else if (account) {
      log.debug(`Auth from PPM account (${account.accessToken.startsWith("sk-ant-oat") ? "OAuth" : "API key"})`);
    } else if (process.env.ANTHROPIC_API_KEY && !isSelfProxy) {
      log.debug(`ANTHROPIC_API_KEY from shell env (length=${process.env.ANTHROPIC_API_KEY.length})`);
    }
    if (providerConfig.base_url) {
      log.debug(`ANTHROPIC_BASE_URL from settings: ${providerConfig.base_url}`);
    } else if (shellBaseUrl && !isSelfProxy) {
      log.debug(`ANTHROPIC_BASE_URL from shell env: ${shellBaseUrl}`);
    }

    // Enable experimental agent teams if toggled on in provider settings
    const agentTeamsEnv = providerConfig.agent_teams
      ? { CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS: "1", CLAUDE_CODE_ENABLE_TASKS: "1" }
      : {};

    // PPM's `open_preview` replaces the claude.ai Artifact tools (`Artifact`, `ArtifactComments`,
    // `ArtifactData`), whose pages live on claude.ai rather than in PPM.
    const artifactEnv = !isMinimalMode() && ppmToolOn(configService.get("ai"), OPEN_PREVIEW_TOOL) ? { CLAUDE_CODE_DISABLE_ARTIFACT: "1" } : {};

    return {
      ...base,
      ANTHROPIC_API_KEY: resolvedApiKey,
      CLAUDE_CODE_OAUTH_TOKEN: resolvedOAuth,
      ANTHROPIC_BASE_URL: resolvedBaseUrl,
      ANTHROPIC_AUTH_TOKEN: resolvedAuthToken,
      ...agentTeamsEnv,
      ...artifactEnv,
    };
  }

  /**
   * Parse SDK result event to detect 429 or 401.
   * Only detects pre-stream errors (result event on first response).
   */
  private detectResultErrorCode(event: unknown): 429 | 401 | null {
    if (!event || typeof event !== "object") return null;
    const e = event as Record<string, unknown>;
    if (e.type === "result" && e.subtype === "error_during_execution") {
      // SDK uses `errors: string[]` array for error details
      const errorsArr = Array.isArray(e.errors) ? (e.errors as string[]).join(" ") : "";
      const msg = errorsArr || String(e.error ?? "");
      if (msg.includes("429") || msg.toLowerCase().includes("rate limit") || msg.toLowerCase().includes("overloaded") || /hit your (?:[\w-]+\s+)*limit/i.test(msg)) return 429;
      if (msg.includes("401") || msg.toLowerCase().includes("unauthorized") || msg.toLowerCase().includes("invalid api key")) return 401;
    }
    return null;
  }

  /** Extract text content from an SDK assistant message */
  private extractAssistantText(msg: unknown): string {
    const content = (msg as any)?.message?.content;
    if (!Array.isArray(content)) return "";
    return content
      .filter((b: any) => b.type === "text" && typeof b.text === "string")
      .map((b: any) => b.text)
      .join("");
  }

  /** Read current provider config from yaml (fresh each call) */
  private getProviderConfig(): Partial<import("../types/config.ts").AIProviderConfig> {
    const ai = configService.get("ai");
    const providerId = ai.default_provider ?? "claude";
    return ai.providers[providerId] ?? {};
  }

  async createSession(config: SessionConfig): Promise<Session> {
    const id = (config.adoptWarmSpare && config.projectPath && this.warmSpares.claim(config.projectPath)) || crypto.randomUUID();
    const meta: Session = {
      id,
      providerId: this.id,
      title: config.title ?? "New Chat",
      projectName: config.projectName,
      projectPath: config.projectPath,
      createdAt: new Date().toISOString(),
    };
    this.activeSessions.set(id, meta);
    this.messageCount.set(id, 0);
    // Persist project metadata so project_path survives server restarts
    setSessionMetadata(id, config.projectName, config.projectPath);
    return meta;
  }

  async resumeSession(sessionId: string): Promise<Session> {
    const existing = this.activeSessions.get(sessionId);
    if (existing) return existing;

    // Restore project_path from DB so resumed sessions can find JSONL
    const dbProjectPath = getSessionProjectPath(sessionId) ?? undefined;

    // Try targeted lookup first (searches all project dirs)
    try {
      const info = await sdkGetSessionInfo(sessionId, { dir: dbProjectPath });
      if (info) {
        const meta: Session = {
          id: sessionId,
          providerId: this.id,
          title: info.customTitle ?? info.summary ?? "Resumed Chat",
          projectPath: dbProjectPath,
          createdAt: new Date(info.lastModified).toISOString(),
        };
        this.activeSessions.set(sessionId, meta);
        this.messageCount.set(sessionId, 1);
        return meta;
      }
    } catch {
      // SDK not available
    }

    // Session not found in SDK list — it may still have a JSONL on disk, and then
    // sendMessage must resume (passing sessionId for an id whose JSONL exists crashes).
    // With no JSONL anywhere the CLI never wrote this conversation — its first turn
    // failed before the CLI started (no usable account, say) — and resuming it fails
    // with "No conversation found" on every later turn, so it starts fresh under its id.
    const hasTranscript = resolveSessionDir(sessionId, dbProjectPath) !== null;
    const meta: Session = {
      id: sessionId,
      providerId: this.id,
      title: "Resumed Chat",
      projectPath: dbProjectPath,
      createdAt: new Date().toISOString(),
    };
    this.activeSessions.set(sessionId, meta);
    this.messageCount.set(sessionId, hasTranscript ? 1 : 0);
    // Whether PPM kept any history for it is decided at the first message, when it is needed.
    if (!hasTranscript) this.missingTranscript.add(sessionId);
    return meta;
  }

  async listSessions(): Promise<SessionInfo[]> {
    return this.listSessionsByDir();
  }

  async listSessionsByDir(dir?: string, opts?: { limit?: number; offset?: number }): Promise<SessionInfo[]> {
    try {
      const offset = opts?.offset ?? 0;
      // A dir-scoped call with no explicit limit means "every session in this
      // project" — chat search and the search-index backfill both ask that way.
      // It has to be answered by paging the SDK, not by taking its first page:
      // everything past that page fell through to the recovery scan below,
      // which can only reconstruct a title from the transcript's first 512
      // bytes. So 165 of 228 sessions here were listed under their opening
      // prompt ("/recap") instead of the name they had been given, and no
      // search for that name could match them.
      const sdkSessions = dir !== undefined && opts?.limit === undefined
        ? await listAllSdkSessions(dir)
        : await sdkListSessions({ dir, limit: opts?.limit ?? 50, offset });
      // Overlay DB titles (user-set) over SDK titles
      const ids = sdkSessions.map((s) => s.sessionId);
      const dbTitles = getSessionTitles(ids);
      const sessions: SessionInfo[] = sdkSessions.map((s) => ({
        id: s.sessionId,
        providerId: this.id,
        title: dbTitles[s.sessionId] ?? s.customTitle ?? s.summary ?? (decodeMessageBlocks(stripSharedContext(s.firstPrompt ?? "")).content || "Chat"),
        createdAt: new Date(s.lastModified).toISOString(),
        updatedAt: new Date(s.lastModified).toISOString(),
      }));

      // SDK's listSessions drops sessions whose first user message exceeds its
      // 64KB head buffer (e.g. large pasted docs). Scan JSONL dir to recover them.
      // Cached with TTL to avoid thousands of sync FS reads per request.
      if (dir && offset === 0) {
        const knownIds = new Set(sessions.map((s) => s.id));
        const cached = missingSessionsCache.get(dir);
        const missing = (cached && Date.now() - cached.ts < MISSING_SESSIONS_TTL_MS)
          ? cached.sessions.filter((s) => !knownIds.has(s.id))
          : (() => {
              const result = findMissingSessions(dir, knownIds, this.id);
              missingSessionsCache.set(dir, { sessions: result, ts: Date.now() });
              return result;
            })();
        if (missing.length > 0) {
          const missingIds = missing.map((s) => s.id);
          const missingDbTitles = getSessionTitles(missingIds);
          for (const s of missing) {
            s.title = missingDbTitles[s.id] ?? s.title;
          }
          sessions.push(...missing);
        }
      }

      listFailureWarned.delete(dir);
      return sessions;
    } catch (e) {
      // The sidebar loses every on-disk session until this recovers, and asks again on every
      // refresh: the same failure is WARNed once per directory.
      const msg = (e as Error).message;
      const line = `listSessions failed dir=${dir ?? "(all)"} (returning ${this.activeSessions.size} live sessions): ${msg}`;
      if (listFailureWarned.get(dir) === msg) log.debug(line);
      else { listFailureWarned.set(dir, msg); log.warn(line); }
      return Array.from(this.activeSessions.values()).map((s) => ({
        id: s.id,
        providerId: s.providerId,
        title: s.title,
        projectName: s.projectName,
        createdAt: s.createdAt,
      }));
    }
  }

  async getSessionInfoById(sessionId: string, dir?: string): Promise<SessionInfo | null> {
    try {
      const info = await sdkGetSessionInfo(sessionId, { dir });
      if (info) {
        const dbTitles = getSessionTitles([info.sessionId]);
        return {
          id: info.sessionId,
          providerId: this.id,
          title: dbTitles[info.sessionId] ?? info.customTitle ?? info.summary ?? (decodeMessageBlocks(stripSharedContext(info.firstPrompt ?? "")).content || "Chat"),
          createdAt: new Date(info.lastModified).toISOString(),
          updatedAt: new Date(info.lastModified).toISOString(),
        };
      }
      // SDK can't find the session (large first message, active session, etc.)
      // — try direct JSONL lookup
      if (dir) {
        const missing = findMissingSessions(dir, new Set(), this.id);
        const match = missing.find((s) => s.id === sessionId);
        if (match) {
          const dbTitles = getSessionTitles([sessionId]);
          match.title = dbTitles[sessionId] ?? match.title;
          return match;
        }
      }
      return null;
    } catch {
      return null;
    }
  }

  async deleteSession(sessionId: string): Promise<void> {
    this.closeStreamingSession(sessionId);
    this.activeSessions.delete(sessionId);
    this.messageCount.delete(sessionId);
    this.missingTranscript.delete(sessionId);
    // Resolve and clean up all pending approvals for this session
    for (const [reqId, pending] of this.pendingApprovals) {
      if (pending.sessionId === sessionId) {
        pending.resolve({ approved: false });
        this.pendingApprovals.delete(reqId);
      }
    }
    this.forkSources.delete(sessionId);
    this.startedEffort.delete(sessionId);

    // Best-effort: delete JSONL from ~/.claude/projects/
    try {
      if (existsSync(claudeProjectsDir())) {
        const projectDirs = readdirSync(claudeProjectsDir());
        for (const dir of projectDirs) {
          if (dir.includes("..") || dir.includes("/")) continue; // safety
          const jsonlPath = resolve(claudeProjectsDir(), dir, `${sessionId}.jsonl`);
          if (existsSync(jsonlPath)) { unlinkSync(jsonlPath); break; }
        }
      }
    } catch { /* best-effort */ }
  }

  /**
   * Ensure a session has projectPath set (for skills/settings support).
   * Called by WS handler to backfill projectPath on resumed sessions.
   */
  ensureProjectPath(sessionId: string, projectPath: string): void {
    const meta = this.activeSessions.get(sessionId);
    if (meta && !meta.projectPath) {
      meta.projectPath = projectPath;
    }
  }

  /** Register a fork source — when this session sends its first message, it will fork from sourceId */
  setForkSource(sessionId: string, sourceSessionId: string): void {
    this.forkSources.set(sessionId, sourceSessionId);
  }

  /** Fork a session at a specific message using SDK forkSession() */
  async forkAtMessage(
    sessionId: string,
    messageId: string,
    opts?: { title?: string; dir?: string },
  ): Promise<{ sessionId: string }> {
    // Dynamic import: Bun's ESM linker fails to resolve forkSession as a static named export
    // in certain test configurations. Lazy import avoids the module linking issue.
    const { forkSession } = await import("@anthropic-ai/claude-agent-sdk");
    const result = await forkSession(sessionId, {
      upToMessageId: messageId,
      title: opts?.title,
      dir: opts?.dir,
    });
    return { sessionId: result.sessionId };
  }

  /** Mark session as resumed so next sendMessage uses resume path */
  markAsResumed(sessionId: string): void {
    this.messageCount.set(sessionId, 1);
  }

  async listModels(): Promise<ModelOption[]> {
    return CLAUDE_MODELS.map(({ value, label, supportedEfforts }) => ({
      value,
      label,
      ...(supportedEfforts ? { supportedEfforts: [...supportedEfforts] } : {}),
    }));
  }

  /**
   * Resolve a pending approval from FE (tool approval or AskUserQuestion answer).
   * Called by WS handler when client sends approval_response.
   */
  resolveApproval(requestId: string, approved: boolean, data?: unknown): void {
    const pending = this.pendingApprovals.get(requestId);
    if (pending) {
      pending.resolve({ approved, data });
      this.pendingApprovals.delete(requestId);
    }
  }

  /**
   * Push a follow-up message into an existing streaming session's generator.
   * Called by WS handler for follow-up messages. False when there is no stream to take it: the
   * message never reached the model, and the caller has to start a turn instead.
   */
  pushMessage(sessionId: string, content: string, opts?: import("./provider.interface.ts").SendMessageOpts): boolean {
    const ss = this.streamingSessions.get(sessionId);
    if (!ss) {
      log.error(`session=${sessionId} follow-up not pushed: no streaming session`);
      return false;
    }
    const modelInput = withSharedContext(content, opts?.sharedContext);
    const msgContent = buildMessageParam(modelInput, opts?.images);
    ss.controller.push({
      type: 'user',
      message: msgContent,
      parent_tool_use_id: null,
      session_id: sessionId,
      priority: opts?.priority ?? 'next',
    });
    this.turnBinder.register(sessionId, modelInput, opts?.clientMessageId);
    // Track latest message for retry paths (fixes stale firstMsg bug)
    ss.lastUserContent = modelInput;
    ss.lastUserImages = opts?.images;
    ss.lastClientMessageId = opts?.clientMessageId;
    ss.awaitingReply = true;
    log.debug(`pushMessage: session=${sessionId} priority=${opts?.priority ?? 'next'}`);
    return true;
  }

  /** Close a streaming session — generator + query cleanup */
  closeStreamingSession(sessionId: string): void {
    // Pushes the closed CLI never submitted will not open a turn (see `abortQuery`).
    this.turnBinder.forget(sessionId);
    const ss = this.streamingSessions.get(sessionId);
    if (ss) {
      ss.controller.done();
      ss.query.close();
      this.streamingSessions.delete(sessionId);
      this.teardownReasons.set(sessionId, "stream_ended");
      log.info(`closeStreamingSession: session=${sessionId}`);
    }
  }

  /**
   * Put a new permission mode in force in the session's running CLI, the turn in progress
   * included: the CLI takes it at once (`Query.setPermissionMode`) and PPM's hooks read it on the
   * next tool call. `ok: false` when there is nothing to switch or the CLI refused — a policy
   * session, a CLI with no such request — and the caller then restarts the CLI at its next idle
   * moment instead.
   */
  async setLivePermissionMode(sessionId: string, mode: string): Promise<LiveModeSwitch> {
    const live = this.livePermission.get(sessionId);
    const result = await switchLivePermissionMode(live, this.streamingSessions.get(sessionId)?.query, mode);
    if (result.ok) log.info(`session=${sessionId} permission mode is now ${mode} in the running CLI`);
    else log.warn(`session=${sessionId} could not switch the running CLI to ${mode}: ${result.reason}`);
    return result;
  }

  /** Check if a streaming session is active for a given session ID */
  hasStreamingSession(sessionId: string): boolean {
    return this.streamingSessions.has(sessionId);
  }

  /** Whether the session's CLI is running a turn right now, including one it opened by itself. */
  isTurnInFlight(sessionId: string): boolean {
    const ss = this.streamingSessions.get(sessionId);
    return !!ss && cliTurnRunning(ss);
  }

  /**
   * A push stays with the turn binder until the CLI submits it (`UserPromptSubmit`), and the
   * binder forgets a session's pushes when its CLI is stopped with them still queued.
   */
  isMessageQueued(sessionId: string, clientMessageId: string): boolean {
    return this.streamingSessions.has(sessionId) && this.turnBinder.has(sessionId, clientMessageId);
  }

  /**
   * When the session's live subprocess started, or null with none. Its MCP servers were fixed
   * then, so a role given to the chat afterwards (a manager's tools) reaches it only at the next start.
   */
  liveStreamStartedAt(sessionId: string): number | null {
    return this.streamingSessions.get(sessionId)?.startedAt ?? null;
  }

  /** Every session with a live subprocess, with the sign-in that subprocess holds. */
  liveSubprocessCredentials(): Array<{ sessionId: string; credential: SubprocessCredential }> {
    return [...this.streamingSessions].map(([sessionId, ss]) => ({ sessionId, credential: ss.credential }));
  }

  /**
   * How long this session's prompt cache is worth holding a subprocess for.
   *
   * The hour only applies to a Claude subscription; an API key — settings `api_key`, a shell
   * key, or anything behind a custom `base_url` — gets five minutes. Mirrors
   * `buildQueryEnv`'s precedence, since that is what actually decides how the subprocess
   * authenticates: settings api_key first, then the session's account, then the shell.
   */
  promptCacheTtlMs(sessionId: string): number {
    const cfg = this.getProviderConfig();
    // A custom endpoint is not Anthropic's subscription API whatever the credential is.
    const shellBaseUrl = process.env.ANTHROPIC_BASE_URL ?? "";
    if (cfg.base_url || (shellBaseUrl && !shellBaseUrl.includes("/proxy"))) {
      return API_KEY_PROMPT_CACHE_TTL_MS;
    }
    if (cfg.api_key?.trim()) return API_KEY_PROMPT_CACHE_TTL_MS;

    const accountId = getSessionAccount(sessionId);
    const token = accountId ? accountService.getWithTokens(accountId)?.accessToken : undefined;
    if (token) return token.startsWith("sk-ant-oat") ? SUBSCRIPTION_PROMPT_CACHE_TTL_MS : API_KEY_PROMPT_CACHE_TTL_MS;

    // No account recorded yet: the shell's own credentials decide, and an OAuth token there
    // is still a subscription. Nothing at all means the CLI's own auth, which we cannot
    // classify — take the short window rather than hold memory on a guess.
    return process.env.CLAUDE_CODE_OAUTH_TOKEN ? SUBSCRIPTION_PROMPT_CACHE_TTL_MS : API_KEY_PROMPT_CACHE_TTL_MS;
  }

  /**
   * What a turn spawns the CLI with. `sendMessage` and `prewarm` both build it here, so a
   * warm spare is only ever taken over by a turn that would have started that same process
   * (`spawnFingerprint` compares the two).
   */
  private buildQueryOptions(p: {
    sessionId?: string;
    resume?: string;
    forkSession?: boolean;
    cwd: string;
    systemPrompt: ReturnType<typeof buildSystemPromptOption>;
    env: Record<string, string | undefined>;
    allowedTools: string[];
    /** Built-in tools the chat is spawned without (`claude-builtin-cron.ts`). */
    disallowedTools?: string[];
    mcpServers: Record<string, unknown>;
    /** Load only `mcpServers`, ignoring every MCP config the CLI would find on its own. */
    strictMcpConfig?: boolean;
    /**
     * Load no settings file at all — no user or project settings, hooks, plugins, skills or
     * CLAUDE.md — the way `completeOnce` runs. Authentication is unaffected: it comes from
     * `env` (`buildQueryEnv`) and the CLI's credential store, neither of which is a setting.
     */
    isolated?: boolean;
    permissionMode: string;
    /**
     * The session's mode may change while its CLI runs (`setLivePermissionMode`). The CLI refuses
     * `set_permission_mode` to bypass unless it was started allowing it ("Cannot set permission mode
     * to bypassPermissions because the session was not launched with --dangerously-skip-permissions",
     * measured), so such a CLI is started with the allowance: it permits the switch, never makes it.
     */
    modeSwitchable?: boolean;
    opts?: Pick<import("./provider.interface.ts").SendMessageOpts, "model" | "oneMContext" | "effort" | "thinkingBudget" | "maxTurns">;
    providerConfig: Partial<import("../types/config.ts").AIProviderConfig>;
    stderr: (chunk: string) => void;
  }): Record<string, any> {
    // 1M context (GA): the CLI enables a 1M window when the model name carries a
    // [1m] suffix. The suffix is stripped before the API call. Requires an entitled
    // account (Max/Team/Enterprise) and a supported model; otherwise the API errors.
    // Per-call overrides win over provider config (lightweight calls can opt out of 1M;
    // the chat input picker sets per-session model/effort/thinking). Effort enum is
    // guarded inside the helper — "extra" would crash the CLI subprocess.
    const mqo = buildModelQueryOptions(
      {
        model: p.opts?.model,
        oneMContext: p.opts?.oneMContext,
        effort: p.opts?.effort,
        thinkingBudget: p.opts?.thinkingBudget,
      },
      p.providerConfig,
    );

    // Compiled binaries have no node_modules → resolve a Claude CLI explicitly
    // (system claude or the one shipped in cli/). Source installs → undefined
    // (SDK self-resolves from node_modules, unchanged).
    const cliExecutablePath = resolveCliExecutablePath(
      (p.providerConfig as { cli_command?: string }).cli_command,
    );
    // 0 = no limit: the CLI is then given no --max-turns at all.
    const maxTurns = p.opts?.maxTurns ?? p.providerConfig.max_turns ?? 1000;

    return {
      // Run the CLI under node only for a .js entry (or the win32 source-mode
      // default). A native claude(.exe) must be spawned directly.
      ...(needsNodeInterpreter(process.platform, cliExecutablePath) && { executable: "node" }),
      ...(cliExecutablePath && { pathToClaudeCodeExecutable: cliExecutablePath }),
      sessionId: p.sessionId,
      resume: p.resume,
      ...(p.forkSession && { forkSession: true }),
      cwd: p.cwd,
      systemPrompt: p.systemPrompt,
      settingSources: p.isolated ? [] : [...CLAUDE_SETTING_SOURCES],
      env: p.env,
      settings: { permissions: { allow: [], deny: [] } },
      allowedTools: p.allowedTools,
      ...(p.disallowedTools?.length ? { disallowedTools: p.disallowedTools } : {}),
      ...(Object.keys(p.mcpServers).length > 0 && { mcpServers: p.mcpServers }),
      ...(p.strictMcpConfig && { strictMcpConfig: true }),
      permissionMode: p.permissionMode,
      allowDangerouslySkipPermissions: p.permissionMode === "bypassPermissions" || p.modeSwitchable === true,
      ...(mqo.model && { model: mqo.model }),
      ...(mqo.effort && { effort: mqo.effort }),
      ...(maxTurns > 0 && { maxTurns }),
      ...(p.providerConfig.max_budget_usd && { maxBudgetUsd: p.providerConfig.max_budget_usd }),
      ...(mqo.thinking && { thinking: mqo.thinking }),
      // Beta headers are honored only for API-key auth; OAuth/subscription sessions
      // reject them ("Custom betas are only available for API key users") and crash the
      // subprocess. Entitled OAuth accounts still get 1M context via the [1m] model suffix.
      ...(mqo.use1m && !!p.env.ANTHROPIC_API_KEY && { betas: ["context-1m-2025-08-07"] }),
      includePartialMessages: true,
      // Claude's own next-message suggestions, opt-in. Read when the CLI starts and never again:
      // once on, every turn of this subprocess pays for one (see `next-message-suggestions.ts`).
      ...(claudeNativeSuggestionsOn() && { promptSuggestions: true }),
      stderr: p.stderr,
    };
  }

  /**
   * One prompt, one answer: no session on disk, no project. For PPM's own small jobs (sorting
   * the log's errors, drafting a bug report) and extensions' one-shot calls, not for chats.
   * Without `accountId` it runs on the account the router would pick next; with one, on that
   * account and the rotation is left alone. The body lives in `claude-complete-once.ts`.
   */
  async completeOnce(input: OneShotInput): Promise<OneShotResult> {
    return claudeCompleteOnce(input, this.oneShotContext());
  }

  private oneShotContext() {
    const providerConfig = this.getProviderConfig();
    const cliExecutablePath = resolveCliExecutablePath((providerConfig as { cli_command?: string }).cli_command);
    return {
      buildEnv: (account: AccountWithTokens | null) => this.buildQueryEnv(undefined, account),
      cliExecutablePath,
      useNode: needsNodeInterpreter(process.platform, cliExecutablePath),
    };
  }

  /** The warm one-shot a call with the same model and system prompt can take (`claude-one-shot-spare.ts`). */
  private oneShotSpare: import("./claude-one-shot-spare.ts").OneShotSpare | null = null;

  /**
   * `completeOnce` for a caller that asks often with the same options (Smart approvals' judge):
   * it takes the warm spare when one is ready, and starts the next spare as it goes, so the call
   * after it does not wait for a CLI to boot. A spare that fails to answer falls back to a cold run.
   */
  async completeOnceWarm(input: OneShotInput): Promise<OneShotResult> {
    const { spareKey, startOneShotSpare } = await import("./claude-one-shot-spare.ts");
    const key = spareKey(input);
    const spare = this.oneShotSpare;
    this.oneShotSpare = null;
    const ctx = this.oneShotContext();
    const { prompt: _prompt, signal: _signal, ...template } = input;
    // The next call's spare starts now, beside this one, so a burst of calls stays warm.
    startOneShotSpare(template, ctx).then((next) => {
      if (this.oneShotSpare) this.oneShotSpare.dispose();
      this.oneShotSpare = next;
    }).catch((e) => log.warn(`could not start a warm Claude one-shot: ${(e as Error).message}`));
    if (spare && spare.key === key && spare.usable()) {
      try {
        return await spare.take(input.prompt, input.timeoutMs ?? 90_000);
      } catch (e) {
        if ((e as { code?: string }).code === "TIMEOUT") throw e;
        log.warn(`warm Claude one-shot failed, running cold: ${(e as Error).message}`);
      }
    } else {
      spare?.dispose();
    }
    return claudeCompleteOnce(input, ctx);
  }

  /**
   * Start the CLI the next chat created in `projectPath` will run on, so that chat's first
   * message does not wait ~1.4 s for it to boot (`claude-warm-spare.ts` has the numbers).
   * Given the settings the message will carry, the options are built exactly as
   * `sendMessage` builds them; anything this cannot foresee only makes that turn start cold.
   */
  async prewarm(input: PrewarmInput): Promise<void> {
    const { projectPath, accountId, opts } = input;
    if (!existsSync(projectPath) || totalmem() < this.minWarmSpareHostMemory) return;
    const providerConfig = this.getProviderConfig();
    const permissionMode = opts?.permissionMode || providerConfig.permission_mode || "bypassPermissions";
    const isBypass = permissionMode === "bypassPermissions";

    let account: AccountWithTokens | null = null;
    if (accountSelector.isEnabled()) {
      // The session will be bound to the account its tab claimed, and its turn runs on that
      // one. Without a claim the turn's own pick cannot be foreseen, so nothing is started.
      if (!accountId || !accountSelector.canServe(accountId)) return;
      account = await accountService.ensureFreshToken(accountId);
      if (!account) return;
      // What `sendMessage` does too: a background refresh may have rotated the token.
      account = accountService.getWithTokens(accountId) ?? account;
    }

    // The chat's turns will carry the tab tools too (`chatService.prepareSendOptions`); their
    // token is minted below, once the spare has the session id it will be taken over with.
    const ai = configService.get("ai");
    const base = !isMinimalMode() && anyPpmToolOn(ai, TAB_TOOLS) ? localServerBaseUrl() : null;
    const tabTools = base ? { url: `${base}${TAB_TOOLS_MCP_PATH}`, token: "" } : null;
    // Likewise the database tools, while a saved connection is available to the AI chat.
    const dbBase = !isMinimalMode() && anyPpmToolOn(ai, DB_TOOLS) && aiConnections().length > 0 ? localServerBaseUrl() : null;
    const dbTools = dbBase ? { url: `${dbBase}${DB_TOOLS_MCP_PATH}`, token: "" } : null;
    // And the session tools: a spare is never a design session, which is the only chat without
    // them besides minimal mode, which runs no PPM tools at all.
    // The task store's tools put the same server on a chat of a project with Tasks on.
    const sessionBase = !isMinimalMode() && (anyPpmToolOn(ai, SESSION_TOOLS) || ppmTasksAttachFor(projectPath, ai) || isOrgEnabled()) ? localServerBaseUrl() : null;
    const sessionTools = sessionBase ? { url: `${sessionBase}${SESSION_COLLAB_MCP_PATH}`, token: "" } : null;
    const options = this.buildQueryOptions({
      cwd: projectPath,
      // The same hint the session's first turn will carry (`prepareSendOptions`): a prompt that
      // differed would make the turn refuse this spare and boot a cold process instead.
      systemPrompt: buildSystemPromptOption(providerConfig.system_prompt, undefined, undefined, extensionCliHint()),
      env: this.buildQueryEnv(projectPath, account),
      allowedTools: allowedToolsFor({ isBypass, agentTeams: providerConfig.agent_teams }),
      disallowedTools: hiddenBuiltinCronTools(ai, !!sessionTools),
      // The same as the ordinary chat's turn passes, or the fingerprints never match.
      modeSwitchable: true,
      mcpServers: {
        ...this.resolveMcpServers(projectPath), ...tabToolsMcpServers(tabTools), ...dbToolsMcpServers(dbTools),
        ...sessionCollabMcpServers(sessionTools),
      },
      permissionMode,
      opts,
      providerConfig,
      stderr: () => {},
    });
    this.warmSpares.offer(projectPath, spawnFingerprint(withSessionTokenMasked(options)), (sessionId, callbacks) => {
      const { generator, controller } = createMessageChannel();
      const access = tabTools ? tabToolsMcpAccessFor(sessionId) : null;
      const dbAccess = dbTools ? dbToolsMcpAccessFor(sessionId) : null;
      const sessionAccess = sessionTools ? sessionCollabMcpAccessFor(sessionId) : null;
      const q = startQuery({
        prompt: generator,
        options: {
          ...options,
          ...((access || dbAccess || sessionAccess) && {
            mcpServers: {
              ...options.mcpServers, ...tabToolsMcpServers(access), ...dbToolsMcpServers(dbAccess), ...sessionCollabMcpServers(sessionAccess),
            },
          }),
          sessionId,
          stderr: callbacks.stderr,
          hooks: buildToolHooks({
            bypass: callbacks.bypass, preToolUse: callbacks.preToolUse, fileWrite: callbacks.fileWrite, shellCommand: callbacks.shellCommand,
            userPromptSubmit: callbacks.userPromptSubmit, heavyGate: callbacks.heavyGate, hardLimit: callbacks.hardLimit,
          }),
          canUseTool: callbacks.canUseTool,
        } as any,
      });
      log.info(`session=${sessionId} warm CLI started for ${projectPath}`);
      return { query: q, controller };
    });
  }

  async *sendMessage(
    _sessionId: string,
    message: string,
    opts?: import("./provider.interface.ts").SendMessageOpts & { forkSession?: boolean; priority?: 'now' | 'next' | 'later'; images?: Array<{ data: string; mediaType: string }> },
  ): AsyncIterable<ChatEvent> {
    let modelInput = withSharedContext(message, opts?.sharedContext);
    // SDK requires valid UUID session IDs. Short/random IDs can leak from
    // tab derivation or URL parsing — migrate to a real UUID early.
    const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
    let sessionId = _sessionId;
    if (!UUID_RE.test(sessionId)) {
      const newId = crypto.randomUUID();
      log.warn(`session=${sessionId} is not a valid UUID — migrating to ${newId}`);
      // Migrate internal maps
      const oldMeta = this.activeSessions.get(sessionId);
      if (oldMeta) {
        this.activeSessions.delete(sessionId);
        oldMeta.id = newId;
        this.activeSessions.set(newId, oldMeta);
      }
      const oldCount = this.messageCount.get(sessionId);
      if (oldCount != null) { this.messageCount.set(newId, oldCount); this.messageCount.delete(sessionId); }
      const oldStream = this.streamingSessions.get(sessionId);
      if (oldStream) { this.streamingSessions.set(newId, oldStream); this.streamingSessions.delete(sessionId); }
      // The account binding lives in the database under the old id, and the lookup below
      // runs after this block — so without moving it, a session that migrates silently
      // loses whichever account was chosen for it and gets re-routed to another one. That
      // costs a full prompt-cache write, and when the choice was the user's it also
      // quietly overrides them.
      const boundAccount = getSessionAccount(sessionId);
      if (boundAccount) accountSelector.bindSession(newId, boundAccount);
      yield { type: "session_migrated" as const, oldSessionId: sessionId, newSessionId: newId };
      sessionId = newId;
    }

    // Follow-up: push into existing streaming session, yield nothing
    const existingStream = this.streamingSessions.get(sessionId);
    if (existingStream) {
      const msgContent = buildMessageParam(modelInput, opts?.images);
      existingStream.controller.push({
        type: 'user',
        message: msgContent,
        parent_tool_use_id: null,
        session_id: sessionId,
        priority: opts?.priority ?? 'next',
      });
      this.turnBinder.register(sessionId, modelInput, opts?.clientMessageId);
      // Track latest message for retry paths (fixes stale firstMsg bug)
      existingStream.lastUserContent = modelInput;
      existingStream.lastUserImages = opts?.images;
      existingStream.lastClientMessageId = opts?.clientMessageId;
      existingStream.awaitingReply = true;
      log.debug(`sendMessage follow-up: session=${sessionId} pushed to generator`);
      return; // Events flow through first-message's consumer loop
    }

    if (!this.activeSessions.has(sessionId)) {
      await this.resumeSession(sessionId);
    }
    const meta = this.activeSessions.get(sessionId)!;

    if (meta.title === "New Chat") {
      const body = decodeMessageBlocks(message).content;
      meta.title = body.slice(0, 50) + (body.length > 50 ? "..." : "");
    }

    const count = this.messageCount.get(sessionId) ?? 0;
    const isFirstMessage = count === 0;
    this.messageCount.set(sessionId, count + 1);
    // Native firstPrompt may truncate before the shared-context block ends.
    // Keep the opening user title available after restart without replacing a rename.
    if (isFirstMessage && opts?.sharedContext && getSessionTitle(sessionId) === null) {
      setSessionTitle(sessionId, meta.title);
    }

    // Check if this session should fork from another
    const forkSourceId = this.forkSources.get(sessionId);
    const shouldFork = !!forkSourceId && isFirstMessage;
    if (forkSourceId) this.forkSources.delete(sessionId);

    // Reopened after a restart with no transcript: a chat whose history only PPM still has.
    // With nothing kept (its first turn never got an answer) it simply starts, as it always did.
    let recoveredFrom: ResumeHandoff | null = null;
    if (isFirstMessage && !shouldFork && this.missingTranscript.delete(sessionId)) {
      const handoff = buildResumeHandoff(sessionId);
      if (handoff && resumeRecoveryOn(configService.get("ai"))) {
        recoveredFrom = handoff;
        modelInput = withAddedSharedContext(modelInput, handoff.text);
        log.warn(`session=${sessionId} Claude Code has no transcript for this session — starting a new one with ${handoff.turns} kept turn(s)`);
      } else if (handoff) {
        // Off: say so instead of answering as if the chat were remembered. The next message starts.
        log.warn(`session=${sessionId} Claude Code has no transcript for this session and recovery is off — stopping the turn`);
        this.messageCount.set(sessionId, 0);
        yield { type: "error", message: sessionMissingMessage("off") };
        yield { type: "done", sessionId, resultSubtype: SESSION_MISSING_SUBTYPE };
        return;
      }
    }

    // Resolve permission mode early — canUseTool needs isBypass
    const providerConfig = this.getProviderConfig();
    // An Assistant session runs under its own policy whatever mode was asked for. Forced to
    // `default` here as well as in the chat service, because the policy lives in the
    // permission hook and bypass mode never installs that hook.
    const assistantPolicy = !!opts?.assistantSession;
    // A session an extension bound with a tool policy: the policy decides every tool, so the
    // session never runs in bypass, where the permission hook is not even installed. The chat
    // service clamps the mode already; this holds for any caller that reaches the provider.
    // An Assistant session is never bound: its own policy is the only one.
    const extensionPolicy = assistantPolicy ? undefined : opts?.extensionToolPolicy;
    const permissionMode = assistantPolicy
      ? "default"
      : extensionPolicy
        ? clampBoundPermissionMode(opts?.permissionMode)
        : opts?.permissionMode || providerConfig.permission_mode || "bypassPermissions";
    const isBypass = permissionMode === "bypassPermissions";
    /**
     * The mode the hooks and `canUseTool` read on every call: a chat's mode can change while its CLI
     * runs (`setLivePermissionMode`). A policy session's mode is its policy's and never changes.
     */
    const live = new LivePermissionMode(permissionMode, !assistantPolicy && !extensionPolicy);
    // The provider's "Additional Instructions" belong to ordinary chats: an Assistant session
    // carries its own instructions, the user's part included, and nothing else.
    const systemPromptOpt = assistantPolicy
      ? buildSystemPromptOption(undefined, opts?.assistantInstructions)
      : buildSystemPromptOption(providerConfig.system_prompt, opts?.designInstructions, opts?.extensionInstructions, opts?.extensionCliHint);
    // Relative tool paths resolve against the directory the CLI runs in.
    const policyCwd = meta.projectPath && existsSync(meta.projectPath) ? meta.projectPath : homedir();
    // A design session in acceptEdits auto-approves file tools only while they target the
    // project, and asks for everything else. Any other mode the user picks for a design
    // session behaves exactly as that mode does in an ordinary chat.
    const designCapable = !assistantPolicy && !extensionPolicy && !!opts?.designSession;
    const designPolicy = designCapable && permissionMode === "acceptEdits";
    /** The design policy as of this call: it follows the mode. */
    const designPolicyNow = (): boolean => designCapable && live.mode === "acceptEdits";
    // No project root means nothing can be proven inside it, so every file tool asks.
    const designRoot = designCapable && meta.projectPath && existsSync(meta.projectPath) ? meta.projectPath : undefined;
    /**
     * The environment the CLI was last started with. Every spawn of this turn — the first one
     * and each account or image retry — goes through `queryEnvFor`, so the Assistant policy
     * judges the variables the CLI really has rather than PPM's own.
     */
    let cliEnv: Record<string, string | undefined> | undefined;
    const queryEnvFor = (acc: { id: string; accessToken: string } | null) =>
      (cliEnv = this.buildQueryEnv(meta.projectPath, acc, { assistantSession: assistantPolicy }));
    /** Read per call: a project registered mid-session is readable from the next tool call on. */
    const assistantContext = (cwd?: unknown) => ({
      cwd: typeof cwd === "string" && cwd ? cwd : meta.projectPath,
      projectRoots: configService.get("projects").map((p) => p.path),
      // Before the first spawn there is nothing to judge but PPM's own environment, which only
      // makes the policy stricter.
      env: cliEnv,
      // Files the user sent this session from Telegram, readable unasked; read per call.
      grantedFiles: sentFileGrants.forSessions([sessionId]),
    });

    // `design_check` only reads the canvas, so a design session never asks before it runs.
    const designCheckTool = !assistantPolicy && !extensionPolicy && opts?.designSession && opts.designMcp ? CLAUDE_DESIGN_CHECK_TOOL : null;
    // An Assistant session loads none of PPM's chat tool servers but the session tools: its own
    // server replaces the rest, and it opens and messages chats through `ppm-sessions`. A policy
    // session gets no tool its policy did not decide: no tab, database or session tools.
    const tabToolsMcp = opts?.designSession || assistantPolicy || extensionPolicy ? undefined : opts?.tabToolsMcp;
    const dbToolsMcp = opts?.designSession || assistantPolicy || extensionPolicy ? undefined : opts?.dbToolsMcp;
    const sessionCollabMcp = opts?.designSession || extensionPolicy ? undefined : opts?.sessionCollabMcp;
    const allowedTools = allowedToolsFor({
      isBypass, agentTeams: providerConfig.agent_teams, designPolicy, designCheckTool, assistantPolicy, extensionPolicy: !!extensionPolicy,
    });
    // An Assistant session has the session tools' server but never PPM's schedule tools, and is
    // offered no file edits unless the user lets it act on its own. Fixed for the life of the CLI,
    // so the permission hook still asks for an edit in a session started while it was allowed.
    const disallowedTools = [
      ...hiddenBuiltinCronTools(configService.get("ai"), !!sessionCollabMcp && !assistantPolicy),
      ...(assistantPolicy ? assistantDisallowedTools(assistantPolicySwitches()) : []),
    ];

    /** Calls the Assistant ran with no card because PPM showed they only read; their results are badged. */
    const autoApprovedCalls = new Set<string>();
    const autoApprovedMark = (toolUseId: unknown): { autoApproved?: "readonly" } => {
      if (typeof toolUseId !== "string" || !autoApprovedCalls.delete(toolUseId)) return {};
      return { autoApproved: "readonly" };
    };
    /**
     * The Assistant policy's answer for one call: the path rules, then the read-only command check
     * and "act on its own". Every call it lets through without a card is recorded in the trace.
     */
    const assistantDecide = async (toolName: string, input: unknown, cwd: unknown, toolUseId: unknown): Promise<AssistantDecision> => {
      let decision: AssistantDecision;
      try {
        decision = await assistantClaudeDecision(sessionId, toolName, input, assistantContext(cwd));
      } catch (err) {
        decision = { decision: "ask", reason: `the policy failed: ${(err as Error)?.message ?? String(err)}` };
      }
      const callId = typeof toolUseId === "string" ? toolUseId : undefined;
      if (decision.decision === "ask") logAssistantDecision(sessionId, toolName, "ask", decision.reason);
      else if (decision.via !== "policy") {
        if (decision.via === "readonly" && callId) autoApprovedCalls.add(callId);
        recordAssistantAutoAllow(sessionId, this.id, toolName, decision.via, decision.reason, callId);
      }
      return decision;
    };

    /** Approval requests from canUseTool and the PreToolUse hook, handed out by the main loop. */
    const approvals = new ApprovalQueue<ChatEvent>();

    /**
     * Helper: send approval request to FE and wait for response.
     */
    const waitForApproval = (toolName: string, input: unknown): Promise<{ approved: boolean; data?: unknown }> => {
      const requestId = crypto.randomUUID();
      // No timeout — approval waits indefinitely until user responds or session cleanup resolves it.
      const promise = new Promise<{ approved: boolean; data?: unknown }>((resolve) => {
        this.pendingApprovals.set(requestId, { resolve, sessionId });
      });
      approvals.push({ type: "approval_request", requestId, tool: toolName, input });
      return promise;
    };

    /**
     * canUseTool: handles AskUserQuestion (always surfaces to FE regardless of mode).
     * Tool permission for Write/Edit/Bash is handled by the PreToolUse hook below.
     */
    const canUseTool = async (toolName: string, input: unknown) => {
      log.debug(`canUseTool called: tool=${toolName} permissionMode=${live.mode}`);
      // Ahead of the question branch: a bound session's policy denies questions too, because
      // nobody may be there to answer one.
      if (extensionPolicy) {
        const verdict = extensionToolDecision(toolName, input, extensionPolicy, policyCwd);
        return verdict.decision === "allow"
          ? { behavior: "allow" as const, updatedInput: input }
          : { behavior: "deny" as const, message: verdict.reason };
      }
      if (toolName === "AskUserQuestion") {
        const result = await waitForApproval(toolName, input);
        if (result.approved && result.data) {
          return {
            behavior: "allow" as const,
            updatedInput: { ...(input as Record<string, unknown>), answers: result.data },
          };
        }
        return { behavior: "deny" as const, message: "User skipped the question" };
      }
      // The PreToolUse hook normally settles design-policy tools before this runs; this is
      // the fail-closed backstop for any path that reaches the callback without it.
      if (designPolicyNow() && toolName !== designCheckTool && designToolDecision(toolName, input, designRoot) !== "allow") {
        const result = await waitForApproval(toolName, input);
        if (!result.approved) return { behavior: "deny" as const, message: "User denied tool execution" };
      }
      // The same backstop for the Assistant policy.
      if (assistantPolicy && (await assistantDecide(toolName, input, undefined, undefined)).decision !== "allow") {
        const result = await waitForApproval(toolName, input);
        if (!result.approved) return { behavior: "deny" as const, message: "User denied tool execution" };
      }
      return { behavior: "allow" as const, updatedInput: input };
    };

    /**
     * PreToolUse hook: runs FIRST in SDK evaluation order (Hooks → Deny → PermMode → Allow → canUseTool).
     * User settings hooks (scout-block, etc.) return exit 0 → SDK treats as "allow", preventing canUseTool.
     * This in-process hook handles permission mode decisions before external hooks auto-approve.
     */
    const preToolUseHook = async (hookInput: any) => {
      const toolName = hookInput?.tool_name as string | undefined;
      if (!toolName) return {};
      const isBypassNow = live.isBypass();
      log.debug(`preToolUseHook: tool=${toolName} permissionMode=${live.mode} isBypass=${isBypassNow}`);

      // A bound session's policy is exhaustive: an explicit verdict for every tool, before
      // the question pass-through and the tab/database allows below, so neither an approval
      // card nor acceptEdits' own auto-approvals ever get a say.
      if (extensionPolicy) {
        const verdict = extensionToolDecision(toolName, hookInput?.tool_input, extensionPolicy, policyCwd);
        return verdict.decision === "allow" ? preToolUseDecision("allow") : preToolUseDecision("deny", verdict.reason);
      }

      // Bypass mode: allow everything
      if (isBypassNow) return {};

      // AskUserQuestion: handled by canUseTool callback
      if (toolName === "AskUserQuestion") return {};

      if (designCheckTool && toolName === designCheckTool) return preToolUseDecision("allow");
      if (tabToolsMcp && CLAUDE_TAB_TOOLS.includes(toolName)) return preToolUseDecision("allow");
      if (dbToolsMcp && CLAUDE_DB_TOOLS.includes(toolName)) return preToolUseDecision("allow");
      if (sessionCollabMcp && CLAUDE_SESSION_COLLAB_TOOLS.includes(toolName)) return preToolUseDecision("allow");

      // Design policy: project-scoped file tools pass, everything else falls through to
      // the approval prompt below. The decision is explicit so the SDK's own acceptEdits
      // auto-approvals (which include some shell commands) never get a say.
      // Assistant policy: reads inside registered projects and the Assistant's own tools pass;
      // everything else — the web tools from READ_ONLY_TOOLS included — asks. Relative paths
      // are judged against the cwd the CLI reports, which is the one it resolves them against.
      if (assistantPolicy) {
        const decision = await assistantDecide(toolName, hookInput?.tool_input, hookInput?.cwd, hookInput?.tool_use_id);
        if (decision.decision === "allow") return preToolUseDecision("allow");
      } else if (designPolicyNow()) {
        if (designToolDecision(toolName, hookInput?.tool_input, designRoot) === "allow") {
          return preToolUseDecision("allow");
        }
      } else if (READ_ONLY_TOOLS.includes(toolName) && claudeHardLimits(toolName, hookInput?.tool_input, meta.projectPath, hookInput?.cwd).length === 0) {
        // Read-only tools: always allow, unless what they read is a hard limit (a credential file).
        return {};
      }

      // Everything else goes to PPM's approval pipeline (`ws/chat.ts`), which runs what Smart
      // approvals allow for the chat's mode — read-only calls, edits inside the project, the
      // judge's verdict, a remembered rule — and shows a card for the rest.
      const result = await waitForApproval(toolName, hookInput?.tool_input);
      if (result.approved) return preToolUseDecision("allow");
      return preToolUseDecision("deny", "User denied tool execution");
    };

    /**
     * The project the session's review answers for (`chat-file-changes.ts` refuses a session of
     * another), recorded once PPM is about to keep a write of it: a session started outside PPM
     * and resumed here has no record of its own.
     */
    let projectRecorded = false;
    const recordProject = () => {
      if (projectRecorded || !meta.projectPath) return;
      projectRecorded = true;
      if (!getSessionProjectPath(sessionId)) setSessionMetadata(sessionId, undefined, meta.projectPath);
    };

    /**
     * Keeps the file as it was before this session first wrote it, for the session's review, and
     * the states each call finds it in and leaves it in, which say what turn wrote what.
     */
    const fileWriteHook = async (hookInput: any) => {
      const target = fileWriteTarget(hookInput?.tool_name, hookInput?.tool_input, hookInput?.cwd);
      if (!target) return {};
      const call = typeof hookInput?.tool_use_id === "string" ? hookInput.tool_use_id : "";
      const event = hookInput?.hook_event_name;
      if (event === "PostToolUse" || event === "PostToolUseFailure") {
        if (call) await observeFile(sessionId, target, call, "after");
        return {};
      }
      recordProject();
      noteFileToolWrite(sessionId, target);
      await captureBaseline(sessionId, target);
      if (call) await observeFile(sessionId, target, call, "before");
      return {};
    };

    /** The same for the files a shell command changes, found by `git status` before and after it. */
    /**
     * Holds back a heavy shell command (tests, type checks, builds, e2e) while the machine is low
     * on memory or another heavy job runs (`memory-guard/heavy-command-gate.ts`). A refusal goes
     * back to the model as the reason, so it can wait or run less at once.
     */
    const heavyCommandGateHook = async (hookInput: any, _toolUseId?: unknown, hookOptions?: { signal?: AbortSignal }) => {
      const call = shellHookCall(hookInput);
      if (call?.phase !== "begin" || !call.command) return {};
      try {
        const { heavyCommandGate } = await import("../services/memory-guard/heavy-command-gate.ts");
        const reason = await (await heavyCommandGate()).check(call.command, { signal: hookOptions?.signal });
        if (reason) {
          log.warn(`session=${sessionId} held a heavy command: ${reason.slice(0, 160)}`);
          return preToolUseDecision("deny", reason);
        }
      } catch (e) {
        log.warn(`session=${sessionId} heavy-command gate failed, letting the command run: ${(e as Error).message}`);
      }
      return {};
    };

    const shellCommandHook = async (hookInput: any) => {
      const call = shellHookCall(hookInput);
      if (call?.phase === "begin") {
        recordProject();
        await beginShellCommand({ sessionId, ...call });
      } else if (call?.phase === "end") await endShellCommand({ sessionId, toolUseId: call.toolUseId });
      return {};
    };

    /**
     * The CLI is starting a turn for a prompt: name it to the browser that sent the prompt. Its
     * `prompt_id` is the `promptId` the transcript records on that prompt, i.e. the turn id.
     */
    const userPromptSubmitHook = async (hookInput: any) => {
      // Any prompt opens a turn, a task notification the CLI submits by itself included.
      const live = this.streamingSessions.get(sessionId);
      if (live) noteTurnOpened(live, hookInput?.prompt_id, hookInput?.prompt);
      const bound = this.turnBinder.bind(sessionId, hookInput?.prompt_id, hookInput?.prompt);
      if (bound) approvals.push({ type: "turn_started", ...bound });
      return {};
    };

    /**
     * Bypass mode's one check, only while the user has "Always-ask limits also in Bypass" on: a
     * call that hits a hard limit asks (through the same pipeline, where a remembered waiver may
     * still allow it); everything else runs as Bypass always has. With the switch off (the default)
     * it stands aside and Bypass asks for nothing. Read per call, like the mode it applies in.
     * An extension's or the Assistant's policy never runs in Bypass, so neither reaches here.
     */
    const hardLimitHook = async (hookInput: any) => {
      const toolName = hookInput?.tool_name as string | undefined;
      if (!toolName || toolName === "AskUserQuestion" || !hardLimitsInBypass()) return {};
      if (claudeHardLimits(toolName, hookInput?.tool_input, meta.projectPath, hookInput?.cwd).length === 0) return {};
      const result = await waitForApproval(toolName, hookInput?.tool_input);
      return result.approved ? preToolUseDecision("allow") : preToolUseDecision("deny", "User denied tool execution");
    };
    const bypassNow = (): boolean => live.isBypass();
    const queryHooks = buildToolHooks({
      bypass: bypassNow, preToolUse: preToolUseHook, fileWrite: fileWriteHook, shellCommand: shellCommandHook,
      userPromptSubmit: userPromptSubmitHook, heavyGate: heavyCommandGateHook, hardLimit: hardLimitHook,
    });

    let assistantContent = "";
    let resultSubtype: string | undefined;
    /**
     * The turn was ended by an API error PPM already surfaced (authentication, billing, a
     * refusal, an exhausted retry budget). The CLI closes such a turn with a result whose
     * subtype is still "success" — the API error is an assistant message, not an execution
     * fault — so without this the `done` would call a turn that produced nothing a success,
     * and notifications, schedules and the Assistant's Telegram bridge would all read it that way.
     */
    let turnEndedInError = false;
    let resultNumTurns: number | undefined;
    let resultContextWindowPct: number | undefined;
    let resultCostUsd: number | undefined;
    let lastAssistantUuid: string | undefined;
    /**
     * Context held by the turn's most recent top-level API call.
     *
     * Subagent frames are excluded by `parent_tool_use_id`: an agent runs its own
     * conversation against its own prefix, so folding its usage in here would report a
     * context this session does not have. Last rather than first, because a turn that ran
     * tools grew between its calls and the next message replays the grown transcript.
     */
    let lastContextTokens: number | undefined;
    /** The model of the last top-level API call, to pick its window out of `modelUsage`. */
    let lastContextModel: string | undefined;
    /**
     * Cache window the API reported, rather than the one `promptCacheTtlMs` infers from the
     * credential. Sticky across turns for the same reason as `lastContextTokens`: a turn that
     * only reads the cache names no window, and that is silence rather than a change.
     */
    let lastCacheTtlMs: number | undefined;
    /**
     * When this session was compacted, while that still invalidates the cache.
     *
     * Set at the boundary and cleared by the next top-level API call, which caches the new
     * prefix — so an auto-compact mid-turn clears itself before the turn even ends, and only
     * a compaction nothing followed (an explicit `/compact`) survives to be reported. That
     * is Claude Code's own rule: it drops the flag on the first message to arrive after the
     * boundary.
     */
    let compactedAt: number | undefined;
    let yieldedDone = false;
    /**
     * Only the first turn of this query resumes onto a fresh subprocess and replays the
     * transcript uncached, so the teardown reason is consumed once and later turns in the
     * same query report warm. A brand-new session has no transcript to replay.
     */
    let coldReasonForNextResult: string | undefined =
      isFirstMessage && !shouldFork ? undefined : (this.teardownReasons.get(sessionId) ?? "resume");
    this.teardownReasons.delete(sessionId);
    try {
      // Session ID is the canonical ID for both PPM and SDK (no dual-ID mapping).
      // First message creates a new session; subsequent messages resume.
      // Fallback cwd: SDK needs a valid working directory even when no project is selected.
      // On Windows daemons, undefined cwd can cause the subprocess to fail silently.
      // Resolve path and validate existence — invalid cwd causes spawn to hang on Windows.
      const rawCwd = meta.projectPath || homedir();
      const effectiveCwd = existsSync(rawCwd) ? rawCwd : homedir();

      // Account-based auth injection (multi-account mode)
      // Fallback to existing env (ANTHROPIC_API_KEY) when no accounts configured.
      const accountsEnabled = accountSelector.isEnabled();
      let account: AccountWithTokens | null = null;

      if (accountsEnabled) {
        const excludeIds = new Set<string>();

        // Pre-flight loop: select account → refresh token → retry with next if refresh fails
        while (true) {
          yield { type: "status_update" as const, phase: "routing" as const, message: "Selecting account..." };
          // Sticky: reuse the account this session is bound to so the transcript keeps
          // hitting that account's prompt cache. Only an unusable binding — or one whose
          // cache has already lapsed, where staying saves nothing — falls through to a
          // strategy pick, which then becomes the new binding.
          account = accountSelector.forSession(sessionId, excludeIds, { cacheTtlMs: this.promptCacheTtlMs(sessionId) });

          if (!account) {
            const reason = accountSelector.lastFailReason;
            let hint: string;
            if (reason === "all_decrypt_failed") {
              hint = "Account tokens were encrypted with a different machine key. Re-add your accounts in Settings, or copy ~/.ppm/account.key from the original machine.";
            } else if (reason === "all_excluded") {
              hint = "All accounts failed token refresh. Check Settings → Accounts.";
            } else {
              hint = "All accounts are disabled or in cooldown. Check Settings → Accounts.";
            }
            log.error(`session=${sessionId} account auth failed (${reason}): ${hint}`);
            // The CLI never ran, so it wrote no conversation: the next turn must start it
            // rather than resume one that does not exist.
            if (isFirstMessage) this.messageCount.set(sessionId, 0);
            yield { type: "error" as const, message: `Authentication failed: ${hint}` };
            yield { type: "done" as const, sessionId, resultSubtype: "error_auth" };
            return;
          }

          const accountLabel = account.label ?? account.email ?? "Unknown";
          const nowS = Math.floor(Date.now() / 1000);
          const expiresIn = account.expiresAt ? account.expiresAt - nowS : null;
          log.info(`session=${sessionId} using account=${account.id} token_expires_in=${expiresIn}s`);

          // ensureFreshToken re-reads DB (picks up concurrent refreshes) and
          // only refreshes if truly needed — safe to call unconditionally.
          yield { type: "status_update" as const, phase: "refreshing" as const, message: `Checking token for ${accountLabel}...`, accountLabel };
          const fresh = await accountService.ensureFreshToken(account.id);

          if (fresh) {
            account = fresh;
            const freshLabel = account.label ?? account.email ?? "Unknown";
            yield { type: "account_info" as const, accountId: account.id, accountLabel: freshLabel };
            break;
          }

          // Refresh failed — cooldown this account, try next
          log.warn(`session=${sessionId} pre-flight refresh failed for ${account.id} — trying next account`);
          yield { type: "status_update" as const, phase: "switching" as const, message: `Token expired for ${accountLabel}, trying next account...`, accountLabel };
          accountSelector.onPreflightFail(account.id);
          excludeIds.add(account.id);
          // continue loop → pick next account
        }
      }
      // Re-read from DB right before launch — a background timer may have rotated the
      // token between ensureFreshToken and now.
      if (account) {
        const latest = accountService.getWithTokens(account.id);
        if (latest) account = latest;
      }
      const queryEnv = queryEnvFor(account);
      const queryCredential = credentialOf(queryEnv, account?.id);

      // Pre-flight: warn if no credentials at all (avoids 2-minute silent timeout)
      if (!account) {
        const hasApiKey = !!(queryEnv.ANTHROPIC_API_KEY || queryEnv.CLAUDE_CODE_OAUTH_TOKEN);
        if (!hasApiKey) {
          log.warn(`session=${sessionId} no account and no API key in env — Claude CLI will use its own auth (if any)`);
        }
      }
      // An Assistant session runs with the servers of Settings → PPM Assistant and its own, and
      // none of the user's other servers: the query runs with `strictMcpConfig` and no setting
      // sources (below), so the CLI loads no server PPM did not pass — not from `.mcp.json`,
      // user settings or a plugin. The Assistant policy allows `mcp__ppm-assistant__*` unasked,
      // and PPM's own entry is written last, so nothing else can answer to that name.
      // A policy session inherits none of the user's MCP servers either (PPM's or Claude Code's):
      // their tools would be denied anyway, and their mere presence is reach the policy did not
      // grant. Its own extension's toolsets (`ppm-ext`) are the one server it does get.
      const extensionMcp = extensionMcpServers(opts?.extensionMcp);
      const mcpServers = assistantPolicy
        ? assistantMcpServers(opts?.assistantMcp, opts?.assistantMcpServers, sessionCollabMcp)
        : extensionPolicy
          ? extensionMcp
          : {
            ...this.resolveMcpServers(effectiveCwd),
            ...designMcpServers(opts?.designSession ? opts.designMcp : undefined),
            ...tabToolsMcpServers(tabToolsMcp),
            ...dbToolsMcpServers(dbToolsMcp),
            ...sessionCollabMcpServers(sessionCollabMcp),
            ...extensionMcp,
          };

      // Buffer subprocess stderr for crash diagnostics + log in real-time
      let stderrBuffer = "";
      const stderrCallback = (chunk: string) => {
        stderrBuffer += chunk;
        if (stderrBuffer.length > 2048) stderrBuffer = stderrBuffer.slice(-2048);
        // Per chunk, so DEBUG: a crash line carries the tail.
        const trimmed = chunk.trim();
        if (trimmed) log.debug(`session=${sessionId} stderr: ${trimmed.slice(0, 500)}`);
      };

      const queryOptions = this.buildQueryOptions({
        // First message: create session with this ID. Subsequent: resume by same ID.
        sessionId: isFirstMessage && !shouldFork ? sessionId : undefined,
        resume: (isFirstMessage && !shouldFork) ? undefined : (shouldFork ? forkSourceId : sessionId),
        forkSession: shouldFork,
        cwd: effectiveCwd,
        systemPrompt: systemPromptOpt,
        env: queryEnv,
        allowedTools,
        disallowedTools,
        mcpServers,
        strictMcpConfig: assistantPolicy || !!extensionPolicy,
        isolated: assistantPolicy,
        permissionMode,
        modeSwitchable: live.switchable,
        opts,
        providerConfig,
        stderr: stderrCallback,
      });
      // A mode changed while the CLI runs is the mode a CLI restarted for a retry starts in.
      live.onChange = (mode) => { queryOptions.permissionMode = mode; };
      this.livePermission.set(sessionId, live);
      // Every retry below restarts the CLI with these same options.
      this.startedEffort.set(sessionId, (queryOptions.effort as string | undefined) ?? null);

      // Crash retry: if subprocess exits with non-zero code before producing events,
      // clean up and retry once with a fresh query before surfacing the error.
      const MAX_CRASH_RETRIES = 1;
      let crashRetryCount = 0;

      /**
       * What the crashed subprocess was doing, read off its session entry before that entry is
       * deleted. Undefined until a crash. `awaiting` false means no message of PPM's was waiting
       * for a reply; `turnOpen` that the CLI was running a turn anyway, one it opened by itself (a
       * task notification), which the retry resumes with the nudge. With neither, a retry must push
       * nothing at all: the session is only being rebuilt so the next real message has somewhere
       * to go.
       */
      let crashed: { content: string; images?: Array<{ data: string; mediaType: string }>; clientMessageId?: string; awaiting: boolean; turnOpen: boolean } | undefined;

      // Once the turn has produced output (top-level assistant text/tool_use), the user
      // message + any tool_results are persisted to JSONL. Mid-turn retries must resume and
      // continue — NOT re-push the original message, which restarts the turn and re-displays
      // an already-answered AskUserQuestion.
      //
      // Declared outside `crashRetryLoop` on purpose: inside it, a crash re-entered the loop
      // body and cleared the very flag that keeps the retry from re-sending the prompt. It is
      // reset at the end of each turn instead.
      let turnProgressed = false;
      /** The last result error shown this turn, so the SDK's echo of it on exit is not shown again. */
      let lastResultErrorDetail: string | undefined;
      /** A new session already carries the kept history: never start a second one in this turn. */
      let recoveredThisTurn = recoveredFrom !== null;
      if (recoveredFrom) {
        yield { type: "session_recovered", turns: recoveredFrom.turns, omittedTurns: recoveredFrom.omittedTurns, entries: recoveredFrom.entries };
      }

      crashRetryLoop: for (;;) {
      try {
      // Streaming input: create message channel and persistent query.
      // The images ride on this first message too: a session's opening turn is the common
      // case for attaching one (new tab, paste, send), and leaving them off here sent the
      // model a bare path instead — the round trip the caller passed them in to avoid.
      const firstMsg = {
        type: 'user' as const,
        message: buildMessageParam(modelInput, opts?.images),
        parent_tool_use_id: null,
        session_id: sessionId,
      };


      // Build a retry message for token-refresh / transient-error retries.
      // Pre-turn (nothing persisted yet): re-push the LATEST user content so the SDK has a
      //   prompt (follow-ups via pushMessage keep lastUserContent current).
      // Mid-turn (turnProgressed): the SDK's resume loads the pending tool_result and marks
      //   the turn `interrupted_turn`; we push a continuation nudge to drive the generator so
      //   it picks up where it stopped instead of duplicating the turn.
      // Also returns the raw content/images for re-populating the new streaming session.
      const buildRetryMsg = () => {
        const ss = this.streamingSessions.get(sessionId);
        // `crashed` is the only source once the entry is gone: `?? modelInput` would otherwise
        // reach past every follow-up to the message that opened the stream, hours earlier.
        const content = ss?.lastUserContent ?? crashed?.content ?? modelInput;
        const images = ss?.lastUserImages ?? crashed?.images;
        const clientMessageId = ss ? ss.lastClientMessageId ?? opts?.clientMessageId : crashed?.clientMessageId ?? opts?.clientMessageId;
        const awaitingReply = ss ? ss.awaitingReply === true : crashed?.awaiting === true;
        const turnRunning = ss ? cliTurnRunning(ss) : crashed?.turnOpen === true;
        // With no turn running at all (a background agent's request failed after the turn ended)
        // a rebuild resumes nothing: a nudge would open a turn nobody asked for.
        const send = awaitingReply || turnRunning || turnProgressed;
        // With no message of PPM's waiting for a reply, the turn being retried is one the CLI
        // opened by itself (a task notification). Its prompt is already in the transcript the
        // resume loads, so the nudge is what gets it answered; `content` is an older message whose
        // turn ended long ago, and sending it again runs a stale instruction as a new one.
        const nudge = turnProgressed || !awaitingReply;
        const retryContent = nudge ? CONTINUE_NUDGE : content;
        // A retry runs in a new subprocess, and only what is sent here reaches it: anything the
        // old one still had queued will never open a turn, so its pending pushes go. The prompt
        // sent again opens the turn the browser is waiting on; the nudge opens none.
        this.turnBinder.forget(sessionId);
        if (send && !nudge) this.turnBinder.register(sessionId, content, clientMessageId);
        return {
          /** Null when no turn was running: the rebuilt subprocess waits for the next real message. */
          msg: send ? {
            type: 'user' as const,
            message: buildMessageParam(retryContent, nudge ? undefined : images),
            parent_tool_use_id: null,
            session_id: sessionId,
          } : null,
          nudge,
          lastUserContent: content,
          lastUserImages: images,
          lastClientMessageId: clientMessageId,
          /** What a rebuilt stream carries over: the message it answers, and that a turn runs in it. */
          state: { lastUserContent: content, lastUserImages: images, lastClientMessageId: clientMessageId, awaitingReply, openTurns: [], submitPending: send },
        };
      };

      // A new session's first attempt takes over the CLI `prewarm` started for it, if that
      // is exactly the process it would have spawned; otherwise it spawns one as always.
      // Never for an Assistant session: a spare was started for an ordinary chat.
      const spare = crashRetryCount === 0 && isFirstMessage && !shouldFork && !assistantPolicy
        ? this.warmSpares.adopt(sessionId, spawnFingerprint(withSessionTokenMasked(queryOptions)), { canUseTool, preToolUse: preToolUseHook, fileWrite: fileWriteHook, shellCommand: shellCommandHook, heavyGate: heavyCommandGateHook, hardLimit: hardLimitHook, userPromptSubmit: userPromptSubmitHook, bypass: bypassNow, stderr: stderrCallback })
        : undefined;
      const channel = spare ? undefined : createMessageChannel();
      const initialCtrl = spare?.controller ?? channel!.controller;
      // On crash retry, use buildRetryMsg to get the latest user message (not the stale firstMsg).
      // A crash with no turn in flight pushes NOTHING: the subprocess is replaced so the next real
      // message has somewhere to go, and re-sending a finished instruction runs it a second time.
      const initRetry = crashRetryCount > 0 ? buildRetryMsg() : null;
      // A turn the CLI opened by itself gets the nudge (`buildRetryMsg`), never PPM's older message.
      const resendOnCrash = crashRetryCount > 0 && (crashed?.awaiting === true || crashed?.turnOpen === true);
      if (crashRetryCount === 0) {
        this.turnBinder.register(sessionId, modelInput, opts?.clientMessageId);
        initialCtrl.push(firstMsg);
      }
      else if (resendOnCrash && initRetry?.msg) initialCtrl.push(initRetry.msg);
      else {
        // `buildRetryMsg` registered a prompt this branch does not send; nothing will submit it.
        this.turnBinder.forget(sessionId);
        log.info(`session=${sessionId} crash retry rebuilt the subprocess with no turn to resume — nothing re-sent`);
      }
      const initContent = initRetry?.lastUserContent ?? modelInput;
      const initImages = initRetry?.lastUserImages ?? opts?.images;

      // A crash retry of a new chat's first stream: once the dead CLI has written the transcript,
      // starting again under its id is refused ("Session ID … is already in use", measured with
      // the real CLI), so the retry resumes it. With no transcript yet it starts again, as the
      // transient-error retry below does.
      const crashResume = crashRetryCount > 0 && isFirstMessage && !shouldFork && resolveSessionDir(sessionId, meta.projectPath) !== null;
      const initialQuery = spare?.query ?? startQuery({
        prompt: channel!.generator,
        options: {
          ...queryOptions,
          ...(crashResume ? { sessionId: undefined, resume: sessionId } : {}),
          hooks: queryHooks,
          canUseTool,
        } as any,
      });
      // The query's one start line: a warm CLI and the MCP servers belong to it.
      log.info(`query: session=${sessionId} isFirst=${isFirstMessage} fork=${shouldFork} cwd=${effectiveCwd} platform=${process.platform} accountMode=${!!account} permissionMode=${live.mode} isBypass=${live.isBypass()}`
        + ` cli=${spare ? `warm ageMs=${spare.ageMs}` : "cold"}${crashRetryCount > 0 ? ` crashRetry=${crashRetryCount}` : ""} mcp=${Object.keys(mcpServers).join(",") || "none"}`);
      const streamStartedAt = Date.now();
      this.streamingSessions.set(sessionId, { meta, query: initialQuery, controller: initialCtrl, lastUserContent: initContent, lastUserImages: initImages, lastClientMessageId: initRetry ? initRetry.lastClientMessageId : opts?.clientMessageId, awaitingReply: crashRetryCount === 0 || crashed?.awaiting === true, openTurns: [], submitPending: crashRetryCount === 0 || resendOnCrash, credential: queryCredential, startedAt: streamStartedAt });
      this.activeQueries.set(sessionId, initialQuery);
      let eventSource: AsyncIterable<any> = initialQuery;
      log.debug(`session=${sessionId} query() created, waiting for first SDK event...`);

      // Helper: close the CURRENT streaming session (not stale closure refs).
      // All retry paths must use this instead of closing captured variables directly.
      const closeCurrentStream = () => {
        const ss = this.streamingSessions.get(sessionId);
        if (ss) {
          ss.controller.done();
          ss.query.close();
        }
      };

      // Tear down the current SDK stream and recreate one bound to `acc`'s env,
      // resuming the same session so context is preserved. Returns the new query.
      const rebuildQuery = (acc: AccountWithTokens | null) => {
        const retry = buildRetryMsg();
        closeCurrentStream();
        const env = queryEnvFor(acc);
        const { generator, controller } = createMessageChannel();
        if (retry.msg) controller.push(retry.msg);
        const opts = { ...queryOptions, sessionId: undefined, resume: sessionId, env };
        const rq = startQuery({
          prompt: generator,
          options: { ...opts, hooks: queryHooks, canUseTool } as any,
        });
        this.streamingSessions.set(sessionId, { meta, query: rq, controller, ...retry.state, credential: credentialOf(env, acc?.id), startedAt: streamStartedAt });
        this.activeQueries.set(sessionId, rq);
        return rq;
      };

      let lastPartialText = "";
      /** Number of tool_use blocks pending results (top-level tools only, not subagent children) */
      let pendingToolCount = 0;
      /** The API response those tool_use blocks came in: only a later one means the tools ran. */
      let pendingToolsMessageId: string | undefined;
      /** A transcript that cannot be read fails every flush: WARNed once, DEBUG after. */
      let toolResultFlushWarned = false;

      // Retry logic: if SDK returns error_during_execution with 0 turns on first event,
      // it's a transient subprocess failure — retry once before surfacing the error.
      // Also handles authentication_failed by refreshing OAuth token and retrying.
      const MAX_RETRIES = 1;
      const MAX_RATE_LIMIT_RETRIES = 3;
      const RATE_LIMIT_BACKOFF_MS = [15_000, 30_000, 60_000]; // 15s, 30s, 60s
      // Allow 2 refresh attempts per turn (token can rotate mid-conversation).
      // Counter resets on successful turn (see result handler) so next turn gets a fresh budget.
      const MAX_AUTH_RETRIES = 2;
      // Ordered strip passes, each lossier than the last, tried in turn until one actually
      // removes something. The final pass takes in-range images too, which the previous two
      // could not: an attachment is downscaled below the API's cap before it is sent, so the
      // "oversized" passes never match one, and a refusal that is not about dimensions had
      // nowhere left to go. Removing them is recoverable — a tool result can be produced
      // again by re-reading its file, and an attachment this composer sent keeps an uploaded
      // copy with its path still in the message text.
      const STRIP_PASSES: Array<{ mode: StripMode; includeAttachments: boolean; label: string }> = [
        { mode: "oversized", includeAttachments: false, label: "Removing oversized images..." },
        { mode: "oversized", includeAttachments: true, label: "Removing attached images..." },
        { mode: "all", includeAttachments: true, label: "Removing all images..." },
      ];
      let retryCount = 0;
      let rateLimitRetryCount = 0;
      let stripPass = 0;
      let authRetryCount = 0;
      let hadAnyEvents = false;
      // Accounts that hit a hard usage/session limit this turn — never retried again here.
      const usageLimitedAccounts = new Set<string>();
      // Accounts that hit a rate limit this turn — used to switch to a genuinely
      // different account instead of futilely re-hammering the same exhausted one.
      const rateLimitedAccounts = new Set<string>();
      retryLoop: while (true) {
      // Reset streaming state on retry — clears stale content from failed attempts
      // (e.g. "Failed to authenticate. API Error: 401..." text that was already streamed)
      lastPartialText = "";
      assistantContent = "";
      pendingToolCount = 0;
      let sdkEventCount = 0;
      for await (const msg of approvals.alongside(eventSource)) {
        // An approval goes out now: the CLI sends nothing more until it is answered.
        if (msg === APPROVAL_WAKE) {
          yield* approvals.drain();
          continue;
        }
        sdkEventCount++;
        hadAnyEvents = true;
        if (sdkEventCount === 1) {
          log.debug(`session=${sessionId} first event received: type=${(msg as any).type} subtype=${(msg as any).subtype ?? "none"}`);
          // Claude Code no longer has the transcript. Resuming again can never work, so this is
          // not the transient failure below: carry the kept history into a new session under the
          // same id, or stop the turn and let the next message start one.
          if (!shouldFork && isSessionMissingResult(msg)) {
            const recoveryOn = resumeRecoveryOn(configService.get("ai"));
            const handoff = recoveryOn && !recoveredThisTurn ? buildResumeHandoff(sessionId) : null;
            if (handoff) {
              recoveredThisTurn = true;
              log.warn(`session=${sessionId} Claude Code has no transcript for this session — starting a new one with ${handoff.turns} kept turn(s)`);
              const retryM = buildRetryMsg();
              const content = withAddedSharedContext(retryM.nudge ? CONTINUE_NUDGE : retryM.lastUserContent, handoff.text);
              closeCurrentStream();
              const recoverEnv = queryEnvFor(account);
              const { generator: recoverGen, controller: recoverCtrl } = createMessageChannel();
              recoverCtrl.push({
                type: 'user' as const,
                message: buildMessageParam(content, retryM.nudge ? undefined : retryM.lastUserImages),
                parent_tool_use_id: null,
                session_id: sessionId,
              });
              const rq = startQuery({
                prompt: recoverGen,
                // `sessionId`, not `resume`: there is no transcript under this id for the CLI to load.
                options: { ...queryOptions, sessionId, resume: undefined, forkSession: undefined, env: recoverEnv, hooks: queryHooks, canUseTool } as any,
              });
              this.streamingSessions.set(sessionId, { meta, query: rq, controller: recoverCtrl, ...retryM.state, submitPending: true, ...(retryM.nudge ? {} : { lastUserContent: content }), credential: credentialOf(recoverEnv, account?.id), startedAt: streamStartedAt });
              this.activeQueries.set(sessionId, rq);
              eventSource = rq;
              yield { type: "session_recovered", turns: handoff.turns, omittedTurns: handoff.omittedTurns, entries: handoff.entries };
              continue retryLoop;
            }
            log.warn(`session=${sessionId} Claude Code has no transcript for this session (${recoveryOn ? "PPM kept no history" : "recovery is off"}) — stopping the turn`);
            // The next message starts a new session instead of resuming one that is not there.
            this.messageCount.set(sessionId, 0);
            turnEndedInError = true;
            resultSubtype = SESSION_MISSING_SUBTYPE;
            yield { type: "error", message: sessionMissingMessage(recoveryOn ? "no-history" : "off") };
            break;
          }
          // Detect immediate failure: first event is a result with error + 0 turns
          if ((msg as any).type === "result" && (msg as any).subtype === "error_during_execution" && ((msg as any).num_turns ?? 0) === 0 && retryCount < MAX_RETRIES) {
            retryCount++;
            log.warn(`transient error on first event — retrying (attempt ${retryCount}/${MAX_RETRIES})`);
            // Close current streaming session (uses streamingSessions, not stale closure refs)
            const retry1 = buildRetryMsg();
            closeCurrentStream();
            const { generator: retryGen, controller: retryCtrl } = createMessageChannel();
            if (retry1.msg) retryCtrl.push(retry1.msg);
            // Resume only a conversation that exists: resuming an id with no transcript fails with
            // "No conversation found", which would hide the real error behind that one. A first
            // message the CLI never wrote is started again under its id instead.
            const startAgain = isFirstMessage && !shouldFork && resolveSessionDir(sessionId, meta.projectPath) === null;
            const retryOpts = startAgain
              ? { ...queryOptions, sessionId, resume: undefined }
              : { ...queryOptions, sessionId: undefined, resume: sessionId };
            const rq = startQuery({
              prompt: retryGen,
              options: { ...retryOpts, hooks: queryHooks, canUseTool } as any,
            });
            this.streamingSessions.set(sessionId, { meta, query: rq, controller: retryCtrl, ...retry1.state, credential: queryCredential, startedAt: streamStartedAt });
            this.activeQueries.set(sessionId, rq);
            eventSource = rq;
            continue retryLoop;
          }
        }
        // Extract parent_tool_use_id from SDK message (present on subagent-scoped messages)
        const parentId = (msg as any).parent_tool_use_id as string | undefined;

        // Yield any queued approval events
        yield* approvals.drain();

        // Claude's own next-message suggestion (opt-in): after `result`, outside the turn.
        if ((msg as { type?: string }).type === "prompt_suggestion") {
          const suggestion = (msg as { suggestion?: unknown }).suggestion;
          if (typeof suggestion === "string" && suggestion.trim()) yield { type: "prompt_suggestion", text: suggestion };
          continue;
        }

        // Log system events for debugging SDK lifecycle: the subtype only, never the message.
        // thinking_tokens and status=requesting arrive at token rate, so not even at DEBUG.
        if (msg.type === "system") {
          const subtype = (msg as any).subtype ?? "none";
          const sysStatus = subtype === "status" ? (msg as any).status : undefined;
          if (subtype !== "thinking_tokens" && sysStatus !== "requesting") {
            log.debug(`session=${sessionId} system subtype=${subtype}${sysStatus !== undefined ? ` status=${sysStatus}` : ""}`);
          }

          if (subtype === "init") {
            const sdkSid = (msg as any).session_id;
            if (sdkSid && sdkSid !== sessionId) {
              log.warn(`session=${sessionId} SDK returned different session_id=${sdkSid} — JSONL may be orphaned`);
            } else {
              log.debug(`session=${sessionId} init: sdk_session_id=${sdkSid}`);
            }
            // Carry each MCP server's connection state so the host can offer a sign-in
            // for the ones reporting `needs-auth`.
            const initServers = (msg as any).mcp_servers;
            yield {
              type: "system" as any,
              subtype,
              ...(Array.isArray(initServers) && { mcpServers: initServers }),
            } as any;
            continue;
          }

          // Detect compacting status
          if (subtype === "status") {
            const status = (msg as any).status;
            if (status === "compacting") {
              log.info(`session=${sessionId} COMPACTING`);
              yield { type: "system" as const, subtype: "compacting" } as ChatEvent;
              continue;
            }
          }

          // Detect compact boundary (compact finished, messages replaced in JSONL)
          if (subtype === "compact_boundary") {
            const meta = (msg as any).compact_metadata;
            log.info(`session=${sessionId} COMPACT_BOUNDARY trigger=${meta?.trigger} pre_tokens=${meta?.pre_tokens}`);
            compactedAt = Date.now();
            yield { type: "system" as const, subtype: "compact_done" } as ChatEvent;
            continue;
          }

          // Intercept SDK's internal api_retry with 401 — the SDK will retry up to 10 times
          // with exponential backoff using the same expired token, wasting 2+ minutes.
          // Instead, refresh the OAuth token immediately and restart the query.
          if (subtype === "api_retry" && (msg as any).error_status === 401 && account) {
            const recovered = yield* this.recoverFromAuthError({
              sessionId,
              account,
              authRetryCount,
              maxRetries: MAX_AUTH_RETRIES,
              context: "api_retry",
            });
            if (recovered) {
              authRetryCount = recovered.newRetryCount;
              account = recovered.account;
              const retryEnv = queryEnvFor(account);
              const retry2 = buildRetryMsg();
              closeCurrentStream();
              const { generator: earlyAuthGen, controller: earlyAuthCtrl } = createMessageChannel();
              // Re-push current turn's message — SDK needs a user message from the generator
              // even with resume (resume loads JSONL history, generator provides current turn)
              if (retry2.msg) earlyAuthCtrl.push(retry2.msg);
              const retryOpts = { ...queryOptions, sessionId: undefined, resume: sessionId, env: retryEnv };
              const rq = startQuery({
                prompt: earlyAuthGen,
                options: { ...retryOpts, hooks: queryHooks, canUseTool } as any,
              });
              this.streamingSessions.set(sessionId, { meta, query: rq, controller: earlyAuthCtrl, ...retry2.state, credential: credentialOf(retryEnv, account?.id), startedAt: streamStartedAt });
              this.activeQueries.set(sessionId, rq);
              eventSource = rq;
              continue retryLoop;
            }
            // No recovery possible — break immediately to avoid SDK internal 10x retry hang
            log.error(`session=${sessionId} turn failed: 401 with no auth recovery left (api_retry) authRetries=${authRetryCount} account=${account.id}`);
            yield { type: "error", message: "API authentication failed. Check your account credentials in Settings → Accounts." };
            break;
          }

          // Background-task lifecycle (local_bash run_in_background): forward task
          // id + status so the host can track/clear the background-command bar.
          if (subtype === "task_started" || subtype === "task_updated" || subtype === "task_notification") {
            yield {
              type: "system" as any,
              subtype,
              taskId: (msg as any).task_id,
              taskToolUseId: (msg as any).tool_use_id,
              taskStatus: (msg as any).status ?? (msg as any).patch?.status,
              outputFile: (msg as any).output_file,
            } as any;
            continue;
          }

          // Yield system events so streaming loop can transition phases
          // (e.g. connecting → thinking when hooks/init arrive)
          yield { type: "system" as any, subtype } as any;
          continue;
        }

        // Handle `user` messages — they contain tool_result blocks.
        // Top-level: e.g. after Agent finishes. Child: subagent internal tool results.
        if ((msg as any).type === "user") {
          const userContent = (msg as any).message?.content;
          if (Array.isArray(userContent)) {
            for (const block of userContent) {
              if (block.type === "tool_result") {
                const output = block.content ?? block.output ?? "";
                yield {
                  type: "tool_result" as const,
                  output: stringifyToolResultContent(output),
                  isError: !!block.is_error,
                  toolUseId: block.tool_use_id as string | undefined,
                  ...(parentId && { parentToolUseId: parentId }),
                  ...autoApprovedMark(block.tool_use_id),
                };
                if (!parentId && pendingToolCount > 0) pendingToolCount--;
              }
            }
          }
          continue;
        }

        // When top-level tools were pending and a new TOP-LEVEL response starts,
        // the SDK has finished executing tools. Fetch tool_results from session history.
        // Skip this for child messages (parentId set) — subagent internals don't mean parent tools finished.
        // A new response, not any frame: the tool_use's own response still streams its block stop,
        // message_delta and message_stop before the tool runs, and treating those as "the tools
        // ran" read the whole transcript back on every tool call (1.4GB a call on one long
        // session, the server's RAM swinging by GBs) and yielded each result twice.
        const startsResponse = (msg as any).type === "stream_event"
          ? (msg as any).event?.type === "message_start"
          : (msg.type === "assistant" || (msg as any).type === "partial") && (msg as any).message?.id !== pendingToolsMessageId;
        if (pendingToolCount > 0 && !parentId && startsResponse) {
          try {
            const sessionMsgs = (await latestSessionMessages(sessionId)).messages;
            // Find the last user message — it contains tool_result blocks
            const lastUserMsg = [...sessionMsgs].reverse().find(
              (m: any) => m.type === "user",
            );
            const userContent = (lastUserMsg as any)?.message?.content;
            if (Array.isArray(userContent)) {
              for (const block of userContent) {
                if (block.type === "tool_result") {
                  const output = block.content ?? block.output ?? "";
                  yield {
                    type: "tool_result" as const,
                    output: stringifyToolResultContent(output),
                    isError: !!block.is_error,
                    toolUseId: block.tool_use_id as string | undefined,
                    ...autoApprovedMark(block.tool_use_id),
                  };
                }
              }
            }
          } catch (e) {
            // Session history unavailable — skip tool_results. Those cards never get a result.
            const line = `session=${sessionId} tool_result flush failed pending=${pendingToolCount}: ${(e as Error).message}`;
            if (toolResultFlushWarned) log.debug(line);
            else { toolResultFlushWarned = true; log.warn(line); }
          }
          pendingToolCount = 0;
        }

        // Partial assistant message — streaming text deltas
        if ((msg as any).type === "partial" || (msg as any).type === "stream_event") {
          const partial = msg as any;
          // NOTE: Do NOT capture lastAssistantUuid from stream_event/partial here.
          // SDKPartialAssistantMessage.uuid is a per-event uuid (not the persisted message uuid).
          // Per SDK contract: "The message ID should be from SDKAssistantMessage.uuid".
          // Capturing it here produces ghost uuids when the final `assistant` message never
          // arrives (e.g., auto-compact mid-turn, account rotation abort) — causing fork to fail.
          // Canonical uuid is captured below in the `assistant` branch only.
          // Handle stream_event (raw API events) for text deltas
          if ((msg as any).type === "stream_event") {
            const event = partial.event;
            if (event?.type === "content_block_delta") {
              if (event.delta?.type === "text_delta") {
                const text = event.delta.text ?? "";
                if (text) {
                  lastPartialText += text;
                  yield { type: "text", content: text, ...(parentId && { parentToolUseId: parentId }) };
                }
              } else if (event.delta?.type === "thinking_delta") {
                const thinking = event.delta.thinking ?? "";
                if (thinking) {
                  yield { type: "thinking", content: thinking, ...(parentId && { parentToolUseId: parentId }) } as any;
                }
              }
            }
            continue;
          }
          // Handle legacy "partial" type
          const content = partial.message?.content;
          if (Array.isArray(content)) {
            let fullText = "";
            for (const block of content) {
              if (block.type === "text") fullText += block.text ?? "";
            }
            if (fullText.length > lastPartialText.length) {
              const delta = fullText.slice(lastPartialText.length);
              lastPartialText = fullText;
              yield { type: "text", content: delta, ...(parentId && { parentToolUseId: parentId }) };
            }
          }
          continue;
        }

        // Full assistant message
        if (msg.type === "assistant") {
          // Track assistant UUID from top-level messages (not subagent children)
          if (!parentId && (msg as any).uuid) lastAssistantUuid = (msg as any).uuid;
          // The one place a real context size passes through. With partial messages on, a
          // single API call emits several assistant frames carrying the same input side, so
          // overwriting is correct — it is the *call* being measured, not the frame.
          if (!parentId) {
            const usage = (msg as any).message?.usage;
            const ctx = messageContextTokens(usage);
            if (ctx != null) lastContextTokens = ctx;
            const callModel = (msg as any).message?.model;
            if (ctx != null && typeof callModel === "string") lastContextModel = callModel;
            const ttl = messageCacheTtl(usage);
            if (ttl) lastCacheTtlMs = ttl === "1h" ? SUBSCRIPTION_PROMPT_CACHE_TTL_MS : API_KEY_PROMPT_CACHE_TTL_MS;
            // This call ran against the post-compaction prefix and cached it, so the
            // boundary no longer says anything about the cache. Gated on `ctx` rather than
            // on the message alone: a frame carrying no input side cached nothing.
            if (ctx != null) compactedAt = undefined;
          }
          // SDK assistant messages can carry an error field for auth/billing/rate-limit failures
          let assistantError = (msg as any).error as string | undefined;
          // Human-readable reset time + parsed timestamp for a hard usage/session limit
          let usageLimitResetText: string | undefined;
          let usageLimitResetAtMs: number | undefined;

          // SDK sometimes returns auth errors as text content without setting error field.
          // Detect 401 pattern in text: "Failed to authenticate. API Error: 401 ..."
          if (!assistantError) {
            const textContent = this.extractAssistantText(msg);
            if (textContent && /API Error:\s*401\b/i.test(textContent)) {
              assistantError = "authentication_failed";
              log.warn(`session=${sessionId} detected 401 in assistant text content — treating as auth error`);
            } else if (textContent && /hit your (?:[\w-]+\s+)*limit/i.test(textContent)) {
              // A hard usage/session limit carries a reset time ("...resets 10:10am").
              // Treat those as usage_limit (switch accounts, don't backoff-loop); only
              // wording without a reset hint falls through to transient rate_limit.
              const reset = parseUsageLimitReset(textContent);
              if (reset) {
                assistantError = "usage_limit";
                usageLimitResetText = reset.text;
                usageLimitResetAtMs = reset.atMs;
                log.warn(`session=${sessionId} detected usage/session limit (resets ${reset.text ?? "?"}) — will switch account, no backoff loop`);
              } else {
                assistantError = "rate_limit";
                log.warn(`session=${sessionId} detected quota limit in assistant text content — treating as rate_limit`);
              }
            } else if (textContent && /API Error:\s*5\d{2}\b/i.test(textContent)) {
              // 5xx (e.g. 529 Overloaded) — match the explicit "API Error: 5xx" text only.
              // Treat as server_error so it enters the retry branch and the raw error text is
              // not streamed as duplicated assistant content. Deliberately NOT keyed off
              // isApiErrorMessage alone — that flag is also set for non-retryable 4xx errors
              // (e.g. billing/invalid_request), which must surface immediately, not retry.
              assistantError = "server_error";
              log.warn(`session=${sessionId} detected API 5xx server error — treating as server_error`);
            }
          }

          // An image the API refuses poisons every later turn: the transcript is replayed in
          // full each time, so the same rejected payload comes back and the session can never
          // make progress again. Recognised even when `error` is already set, since the API
          // reports it as invalid_request — a code that also covers faults which must surface
          // as-is. See image-limit-detection.ts for why wording alone is not enough.
          if (isImageLimitRejection(msg)) {
            assistantError = "image_limit";
            log.warn(`session=${sessionId} API rejected an image in the replayed transcript — will strip and retry`);
          }

          if (assistantError) {
            // WARN: recovery is tried below, and the branch that gives up says so at ERROR.
            log.warn(`session=${sessionId} assistant error=${assistantError} account=${account?.id ?? "none"} retry=${retryCount} isFirst=${isFirstMessage}`);
            // The ids around the error, never the message: its content is the assistant's reply.
            if (log.isEnabled("debug")) {
              const m = (msg as any).message;
              log.debug(`session=${sessionId} assistant error message: ${JSON.stringify({ id: m?.id, model: m?.model, stop_reason: m?.stop_reason, error: (msg as any).error, usage: m?.usage })}`);
            }

            // OAuth token expired — refresh (and/or switch account) and retry
            if (assistantError === "authentication_failed" && account) {
              const recovered = yield* this.recoverFromAuthError({
                sessionId,
                account,
                authRetryCount,
                maxRetries: MAX_AUTH_RETRIES,
                context: "assistant",
              });
              if (recovered) {
                authRetryCount = recovered.newRetryCount;
                account = recovered.account;
                const retryEnv = queryEnvFor(account);
                const retry3 = buildRetryMsg();
                closeCurrentStream();
                const { generator: authRetryGen, controller: authRetryCtrl } = createMessageChannel();
                if (retry3.msg) authRetryCtrl.push(retry3.msg);
                const retryOpts = { ...queryOptions, sessionId: undefined, resume: sessionId, env: retryEnv };
                const rq = startQuery({
                  prompt: authRetryGen,
                  options: { ...retryOpts, hooks: queryHooks, canUseTool } as any,
                });
                this.streamingSessions.set(sessionId, { meta, query: rq, controller: authRetryCtrl, ...retry3.state, credential: credentialOf(retryEnv, account?.id), startedAt: streamStartedAt });
                this.activeQueries.set(sessionId, rq);
                eventSource = rq;
                continue retryLoop;
              }
              // All recovery exhausted — tear down streaming session
              log.error(`session=${sessionId} turn failed: authentication failed after ${authRetryCount} recovery attempts account=${account.id}`);
              turnEndedInError = true;
              yield { type: "error", message: "API authentication failed. Check your account credentials in Settings → Accounts." };
              break;
            }

            // Hard usage/session limit — never retry the same account (futile until reset).
            // Switch to a fresh account if one exists; otherwise stop with one clear error.
            if (assistantError === "usage_limit") {
              if (account) {
                usageLimitedAccounts.add(account.id);
                accountSelector.onUsageLimit(account.id, usageLimitResetAtMs);
              }
              const nextAccount = accountSelector.next(usageLimitedAccounts);
              if (nextAccount) {
                account = nextAccount;
                const label = nextAccount.label ?? nextAccount.email ?? "Unknown";
                log.warn(`session=${sessionId} usage limit — switching to fresh account ${nextAccount.id}, no backoff`);
                // The bound account is exhausted until its reset — move the session.
                accountSelector.bindSession(sessionId, nextAccount.id);
                yield { type: "account_retry" as const, reason: `Usage limit reached — switching account`, accountId: nextAccount.id, accountLabel: label };
                // Rebuild query with the fresh account env, no backoff delay.
                const retryU = buildRetryMsg();
                closeCurrentStream();
                const ulRetryEnv = queryEnvFor(account);
                const { generator: ulRetryGen, controller: ulRetryCtrl } = createMessageChannel();
                if (retryU.msg) ulRetryCtrl.push(retryU.msg);
                const retryOpts = { ...queryOptions, sessionId: undefined, resume: sessionId, env: ulRetryEnv };
                const rq = startQuery({
                  prompt: ulRetryGen,
                  options: { ...retryOpts, hooks: queryHooks, canUseTool } as any,
                });
                this.streamingSessions.set(sessionId, { meta, query: rq, controller: ulRetryCtrl, ...retryU.state, credential: credentialOf(ulRetryEnv, account?.id), startedAt: streamStartedAt });
                this.activeQueries.set(sessionId, rq);
                eventSource = rq;
                continue retryLoop;
              }
              // No fresh account left — stop. One clear error, no retry loop.
              const resetSuffix = usageLimitResetText ? ` Resets ${usageLimitResetText}.` : "";
              log.error(`session=${sessionId} turn failed: usage limit, no fresh account left accountsTried=${usageLimitedAccounts.size}`);
              turnEndedInError = true;
              yield { type: "error", message: `All accounts have hit their usage limit.${resetSuffix} Add another account in Settings → Accounts or wait for the reset.` };
              break;
            }

            // Server error (5xx / overloaded) — Anthropic-side & transient, not account-specific.
            // Backoff-retry the SAME account; no point switching.
            if (assistantError === "server_error" && rateLimitRetryCount < MAX_RATE_LIMIT_RETRIES) {
              const backoff = RATE_LIMIT_BACKOFF_MS[rateLimitRetryCount] ?? 60_000;
              rateLimitRetryCount++;
              log.warn(`session=${sessionId} server error — retrying same account in ${backoff / 1000}s (attempt ${rateLimitRetryCount}/${MAX_RATE_LIMIT_RETRIES})`);
              yield { type: "status_update", phase: "retrying", message: `Đang thử lại (${rateLimitRetryCount}/${MAX_RATE_LIMIT_RETRIES})...` };
              await new Promise((r) => setTimeout(r, backoff));
              eventSource = rebuildQuery(account);
              continue retryLoop;
            }

            // Rate limit — switch to a DIFFERENT account if one is available; otherwise
            // do NOT hammer the same exhausted account with an escalating backoff loop.
            if (assistantError === "rate_limit") {
              if (account) {
                accountSelector.onRateLimit(account.id);
                rateLimitedAccounts.add(account.id);
              }
              // Prefer an account not already rate-limited this turn — switch & retry now (no backoff).
              const nextAccount = yield* this.switchOnRateLimit(sessionId, account, rateLimitedAccounts);
              if (nextAccount) {
                account = nextAccount;
                eventSource = rebuildQuery(account);
                continue retryLoop;
              }
              // No alternate account. Only worth a backoff-retry when this is effectively the
              // sole account (transient burst can clear); multi-account means all are limited.
              if (rateLimitedAccounts.size <= 1 && rateLimitRetryCount < MAX_RATE_LIMIT_RETRIES) {
                const backoff = RATE_LIMIT_BACKOFF_MS[rateLimitRetryCount] ?? 60_000;
                rateLimitRetryCount++;
                log.warn(`session=${sessionId} rate limited — single account, retrying in ${backoff / 1000}s (attempt ${rateLimitRetryCount}/${MAX_RATE_LIMIT_RETRIES})`);
                yield { type: "status_update", phase: "retrying", message: `Đang thử lại (${rateLimitRetryCount}/${MAX_RATE_LIMIT_RETRIES})...` };
                await new Promise((r) => setTimeout(r, backoff));
                eventSource = rebuildQuery(account);
                continue retryLoop;
              }
              log.error(`session=${sessionId} turn failed: rate limited, all accounts exhausted accountsTried=${rateLimitedAccounts.size}`);
              turnEndedInError = true;
              yield { type: "error", message: "All accounts are rate limited right now. Add another account in Settings → Accounts, or wait for the limit to reset." };
              break;
            }

            // An image in the replayed transcript is being refused. Nothing about retrying the
            // same bytes can succeed, and nothing else will ever remove them — the CLI keeps
            // replaying the file — so the payload is taken out of the transcript and the turn
            // is retried against the trimmed history.
            //
            // Walks STRIP_PASSES from wherever the last attempt left off, taking the first one
            // that actually removes something. A pass that comes up empty is not a retry: the
            // transcript is unchanged, so there is nothing new to send.
            if (assistantError === "image_limit") {
              // Close the subprocess before touching the file it appends to. Rewriting a
              // transcript underneath a live CLI drops whatever it wrote in the meantime,
              // which breaks the parentUuid chain and hides the history from that point back.
              closeCurrentStream();

              let stripped: Awaited<ReturnType<typeof this.stripSessionImages>> | null = null;
              while (stripPass < STRIP_PASSES.length) {
                const pass = STRIP_PASSES[stripPass]!;
                stripPass++;
                yield { type: "status_update", phase: "retrying", message: pass.label };
                stripped = await this.stripSessionImages(sessionId, pass.mode, pass.includeAttachments);
                if (stripped.removed > 0) break;
                // A refused rewrite says nothing about what is in the file, so escalating on
                // it would delete more than the evidence justifies. Stop and report instead.
                if (stripped.failed) break;
                log.warn(`session=${sessionId} strip pass ${stripPass}/${STRIP_PASSES.length} removed nothing (${stripped.reason})`);
              }

              if (!stripped || stripped.removed === 0) {
                const reason = stripped?.reason || "no images left to remove";
                log.error(`session=${sessionId} turn failed: the API refused an image and nothing was left to strip (${reason})`);
                turnEndedInError = true;
                yield { type: "error", message: `The API refused an image in this conversation, but nothing could be removed automatically (${reason}). Open Session debug to remove images yourself, start a new session, or use /compact to summarise the history away.` };
                break;
              }
              log.warn(`session=${sessionId} stripped ${stripped.removed} image(s), ${(stripped.bytesFreed / 1048576).toFixed(2)}MB — retrying turn`);
              eventSource = rebuildQuery(account);
              continue retryLoop;
            }

            const errorHints: Record<string, string> = {
              authentication_failed: "API authentication failed. Check your account credentials in Settings → Accounts.",
              billing_error: "Billing error on this account. Check your subscription status.",
              rate_limit: `Rate limited by the API. Retried ${MAX_RATE_LIMIT_RETRIES} times without success.`,
              invalid_request: "Invalid request sent to the API.",
              server_error: `Anthropic API server error. Retried ${MAX_RATE_LIMIT_RETRIES} times without success.`,
              unknown: `API error in project "${effectiveCwd}". Debug:\n1. Run: \`cd ${effectiveCwd} && claude -p "hi"\`\n2. Check env: \`echo $ANTHROPIC_API_KEY $ANTHROPIC_BASE_URL\` — stale/invalid keys cause this\n3. Try: \`ANTHROPIC_API_KEY="" ANTHROPIC_BASE_URL="" claude -p "hi"\`\n4. Refresh auth: \`claude auth login\``,
            };
            // A refusal also arrives as invalid_request, and the CLI's own text is the only place
            // that says why and what to do next (rephrase in a new session, or change the model).
            const refusalText = (msg as any).message?.stop_reason === "refusal" ? this.extractAssistantText(msg) : "";
            // With no PPM account and no key, the CLI is running on its own sign-in: "Settings →
            // Accounts" alone pointed at an empty list, and the CLI's own words were dropped.
            // Only when the CLI itself asks for a sign-in ("Not logged in · Please run /login"): a
            // 401 for a key or token it was handed is a bad credential, not a signed-out CLI.
            const usesCliSignIn = !account && !cliEnv?.ANTHROPIC_API_KEY && !cliEnv?.CLAUDE_CODE_OAUTH_TOKEN;
            const cliAuthText = this.extractAssistantText(msg);
            const hint = refusalText
              || (assistantError === "authentication_failed" && usesCliSignIn && isCliSignInRequest(cliAuthText) ? cliSignedOutMessage(cliAuthText) : undefined)
              || (errorHints[assistantError] ?? `API error: ${assistantError}`);
            turnEndedInError = true;
            yield { type: "error", message: hint };
            // Skip emitting the raw 401 error as text content — already shown as error event
            continue;
          }
          // Successful top-level assistant output → turn is now persisted to JSONL.
          // Subsequent retries this turn must continue, not re-push the original message.
          if (!parentId) turnProgressed = true;
          const content = (msg as any).message?.content;
          if (Array.isArray(content)) {
            for (const block of content) {
              if (block.type === "text" && typeof block.text === "string") {
                if (block.text.length > lastPartialText.length) {
                  yield { type: "text", content: block.text.slice(lastPartialText.length), ...(parentId && { parentToolUseId: parentId }) };
                } else if (lastPartialText.length === 0) {
                  yield { type: "text", content: block.text, ...(parentId && { parentToolUseId: parentId }) };
                }
                assistantContent += block.text;
                lastPartialText = "";
              } else if (block.type === "tool_use") {
                // Only track pending count for top-level tools (not subagent children).
                // Child tools are executed internally by the SDK subagent — their results
                // stream as child messages and don't need the pendingToolCount flush mechanism.
                if (!parentId) {
                  pendingToolCount++;
                  pendingToolsMessageId = (msg as any).message?.id;
                }
                yield {
                  type: "tool_use",
                  tool: block.name ?? "unknown",
                  input: block.input ?? {},
                  toolUseId: block.id as string | undefined,
                  ...(parentId && { parentToolUseId: parentId }),
                };
              }
            }
          }
          continue;
        }

        // Rate limit event — write to shared usage cache (REST endpoint serves it)
        if ((msg as any).type === "rate_limit_event") {
          const info = (msg as any).rate_limit_info;
          if (info) {
            const rateLimitType = info.rateLimitType as string | undefined;
            const utilization = info.utilization as number | undefined;
            if (rateLimitType && utilization != null) {
              updateFromSdkEvent(rateLimitType, utilization);
            }
            // The API's own quota signal, said when it changes. A first `allowed` is no news.
            const status = info.status as string | undefined;
            const key = `${account?.id ?? "env"}:${rateLimitType ?? "unknown"}`;
            const previous = this.rateLimitStatus.get(key);
            if (status && status !== previous) {
              this.rateLimitStatus.set(key, status);
              if (previous !== undefined || status !== "allowed") {
                // Seconds or milliseconds; an unreadable value is left out rather than thrown on.
                const resetsAt = typeof info.resetsAt === "number" ? new Date(info.resetsAt < 1e12 ? info.resetsAt * 1000 : info.resetsAt) : undefined;
                const line = `session=${sessionId} account=${account?.id ?? "none"} rate limit ${rateLimitType ?? "unknown"} status=${status}`
                  + (utilization != null ? ` util=${utilization}` : "")
                  + (resetsAt && !isNaN(resetsAt.getTime()) ? ` resetsAt=${resetsAt.toISOString()}` : "");
                if (status === "allowed") log.info(line);
                else log.warn(line);
              }
            }
          }
          continue;
        }

        if (msg.type === "result") {
          // Account error detection — only act on pre-stream 429/401
          if (account) {
            const errCode = this.detectResultErrorCode(msg);
            if (errCode === 429) {
              accountSelector.onRateLimit(account.id);
              rateLimitedAccounts.add(account.id);
              // Switch to a DIFFERENT account if available — retry immediately, no backoff.
              const nextAccount = yield* this.switchOnRateLimit(sessionId, account, rateLimitedAccounts);
              if (nextAccount) {
                account = nextAccount;
                eventSource = rebuildQuery(account);
                continue retryLoop;
              }
              // No alternate account. Backoff-retry only when this is effectively the sole
              // account (a transient burst may clear); otherwise all accounts are limited.
              if (rateLimitedAccounts.size <= 1 && rateLimitRetryCount < MAX_RATE_LIMIT_RETRIES) {
                const backoff = RATE_LIMIT_BACKOFF_MS[rateLimitRetryCount] ?? 60_000;
                rateLimitRetryCount++;
                log.warn(`session=${sessionId} result 429 — single account, retrying in ${backoff / 1000}s (attempt ${rateLimitRetryCount}/${MAX_RATE_LIMIT_RETRIES})`);
                yield { type: "status_update", phase: "retrying", message: `Đang thử lại (${rateLimitRetryCount}/${MAX_RATE_LIMIT_RETRIES})...` };
                await new Promise((r) => setTimeout(r, backoff));
                eventSource = rebuildQuery(account);
                continue retryLoop;
              }
              log.error(`session=${sessionId} turn failed: result 429, all accounts exhausted accountsTried=${rateLimitedAccounts.size}`);
              yield { type: "error", message: "All accounts are rate limited right now. Add another account in Settings → Accounts, or wait for the limit to reset." };
              // The turn is over though no `done` follows; left open it would count as running for good.
              const limited = this.streamingSessions.get(sessionId);
              if (limited) noteTurnEnded(limited);
              continue;
            } else if (errCode === 401) {
              // Refresh (or switch account) and retry — resume existing SDK session to preserve context
              const recovered = yield* this.recoverFromAuthError({
                sessionId,
                account,
                authRetryCount,
                maxRetries: MAX_AUTH_RETRIES,
                context: "result",
              });
              if (recovered) {
                authRetryCount = recovered.newRetryCount;
                account = recovered.account;
                const retry6 = buildRetryMsg();
                closeCurrentStream();
                const retryEnv = queryEnvFor(account);
                const { generator: authRetryGen2, controller: authRetryCtrl2 } = createMessageChannel();
                if (retry6.msg) authRetryCtrl2.push(retry6.msg);
                const retryOpts = { ...queryOptions, sessionId: undefined, resume: sessionId, env: retryEnv };
                const rq = startQuery({
                  prompt: authRetryGen2,
                  options: { ...retryOpts, hooks: queryHooks, canUseTool } as any,
                });
                this.streamingSessions.set(sessionId, { meta, query: rq, controller: authRetryCtrl2, ...retry6.state, credential: credentialOf(retryEnv, account?.id), startedAt: streamStartedAt });
                this.activeQueries.set(sessionId, rq);
                eventSource = rq;
                continue retryLoop;
              }
              // All recovery exhausted — fall through to normal result error surfacing
            } else {
              // Only mark success when the result is actually successful,
              // not for unrecognized error subtypes (e.g. quota exhaustion)
              const resultSub = (msg as any).subtype as string | undefined;
              if ((!resultSub || resultSub === "success") && !turnEndedInError) {
                accountSelector.onSuccess(account.id);
              }
            }
          }

          // Flush any remaining pending tool_results before finishing
          if (pendingToolCount > 0) {
            try {
              const sessionMsgs = (await latestSessionMessages(sessionId)).messages;
              const lastUserMsg = [...sessionMsgs].reverse().find(
                (m: any) => m.type === "user",
              );
              const userContent = (lastUserMsg as any)?.message?.content;
              if (Array.isArray(userContent)) {
                for (const block of userContent) {
                  if (block.type === "tool_result") {
                    const output = block.content ?? block.output ?? "";
                    yield {
                      type: "tool_result" as const,
                      output: stringifyToolResultContent(output),
                      isError: !!block.is_error,
                      toolUseId: block.tool_use_id as string | undefined,
                      ...autoApprovedMark(block.tool_use_id),
                    };
                  }
                }
              }
            } catch (e) {
              const line = `session=${sessionId} tool_result flush failed pending=${pendingToolCount}: ${(e as Error).message}`;
              if (toolResultFlushWarned) log.debug(line);
              else { toolResultFlushWarned = true; log.warn(line); }
            }
            pendingToolCount = 0;
          }

          const result = msg as any;
          const subtype = result.subtype as string | undefined;

          // The SDK closes out background deliveries with a result of their own —
          // notably the orphaned-task notifications it replays on resume. Those carry
          // origin 'task-notification' with no turns, no usage and duration_api_ms 0:
          // no request ever reached the API. Treating one as the end of the user's turn
          // raised a bogus "Claude returned no response (0 turns)", yielded `done`, and
          // flipped the session to idle while the real turn was still streaming.
          // Only the empty ones are ignored: a scheduled-trigger delivery shares this
          // origin but does run a real turn, and must still be allowed to finish.
          if (
            result.origin?.kind === "task-notification"
            && (result.num_turns ?? 0) === 0
            && !assistantContent
          ) {
            log.info(`session=${sessionId} ignoring empty task-notification result (no turn ran)`);
            // Only a notification's own turn ends with it: a resumed CLI replays these while the
            // turn it was resumed for (the nudge) is still running.
            const ended = this.streamingSessions.get(sessionId);
            const at = ended?.openTurns?.findIndex((t) => t.notification) ?? -1;
            if (ended && at >= 0) ended.openTurns!.splice(at, 1);
            continue;
          }
          // Remembered so the SDK's copy of it, thrown when the CLI exits, is not shown a second time.
          lastResultErrorDetail = resultErrorText(result) ?? lastResultErrorDetail;

          // Write cost to shared usage cache
          if (result.total_cost_usd != null) {
            updateFromSdkEvent(undefined, undefined, result.total_cost_usd);
            resultCostUsd = result.total_cost_usd as number;
          }

          // Surface non-success subtypes as errors so FE can display them
          // But suppress abort errors — user-initiated cancel is not a real error
          if (subtype && subtype !== "success") {
            const errorsArr0 = Array.isArray(result.errors) ? result.errors : [];
            const abortDetail = errorsArr0.join(" ") + " " + (typeof result.error === "string" ? result.error : "");
            if (subtype === "error_during_execution" && /abort|request was aborted/i.test(abortDetail)) {
              log.info(`session=${sessionId} suppressing abort error (user-initiated cancel)`);
              resultSubtype = subtype;
              resultNumTurns = result.num_turns as number | undefined;
              break;
            }
            // SDK error results use `errors: string[]` array (not singular `error`)
            const errorsArr = Array.isArray(result.errors) ? result.errors : [];
            const sdkDetail = errorsArr.length > 0
              ? errorsArr.join("\n")
              : (typeof result.error === "string" ? result.error : "");
            log.error(`session=${sessionId} result error: subtype=${subtype} turns=${result.num_turns ?? 0} detail=${JSON.stringify((sdkDetail || "(none)").slice(0, 500))}`);
            // Never the whole result: `result` is the reply and `permission_denials` holds tool inputs.
            if (log.isEnabled("debug")) log.debug(`session=${sessionId} result: ${resultLogFields(result)}`);
            const errorMessages: Record<string, string> = {
              error_max_turns: "Agent reached maximum turn limit.",
              error_max_budget_usd: "Agent reached budget limit.",
              error_during_execution: "Agent encountered an error during execution.",
            };
            const baseMsg = errorMessages[subtype] ?? `Agent stopped: ${subtype}`;
            // Add specific hints for common network/auth errors
            const detailLower = sdkDetail.toLowerCase();
            let hint = "";
            if (detailLower.includes("connectionrefused") || detailLower.includes("connection refused") || detailLower.includes("econnrefused")) {
              hint = "\n\nHint: Cannot reach Anthropic API. If running in WSL, check DNS/proxy settings (e.g. `curl -s https://api.anthropic.com` from WSL terminal).";
            } else if (detailLower.includes("unable to connect")) {
              hint = "\n\nHint: Network connectivity issue. Check your internet connection and firewall/proxy settings.";
            } else if (detailLower.includes("401") || detailLower.includes("unauthorized") || detailLower.includes("invalid api key")) {
              hint = "\n\nHint: Authentication failed. Try re-adding your account in Settings → Accounts.";
            } else if (/hit your (?:[\w-]+\s+)*limit/i.test(detailLower)) {
              hint = "\n\nHint: Account quota exhausted. Will auto-switch on next message if other accounts are available.";
            }
            const fullMsg = sdkDetail ? `${baseMsg}\n${sdkDetail}${hint}` : baseMsg;
            yield {
              type: "error",
              message: fullMsg,
            };
          }

          // Detect empty/suspicious success — SDK returned "success" but no real assistant content
          // Not after an API error already reported: that error is the reason nothing came back,
          // and a second, vaguer one would replace it as the turn's last word.
          if ((!subtype || subtype === "success") && !turnEndedInError && (result.num_turns ?? 0) === 0 && !assistantContent) {
            // SDK success result has `result: string` containing final text
            const resultText = typeof result.result === "string" ? result.result : "";
            log.error(`session=${sessionId} turn produced no response (0 turns) result=${JSON.stringify(resultText.slice(0, 200))}`);
            if (log.isEnabled("debug")) log.debug(`session=${sessionId} result: ${resultLogFields(result)}`);
            const hint = resultText
              ? `Claude returned: "${resultText}"\nThis may indicate a session or connection issue. Try creating a new chat session.`
              : "Claude returned no response (0 turns). This usually means the API connection failed silently. Check that `claude` CLI works in your terminal, or try creating a new chat session.";
            yield { type: "error", message: hint };
          }

          // Store subtype and numTurns for the done event. A "success" result closing a turn
          // the API failed is reported as failed, the subtype Codex gives the same turn, so
          // every consumer of `done` agrees with the error the user was shown. `is_error` is
          // the CLI's own flag for a turn whose last message was an API error.
          resultSubtype = (!subtype || subtype === "success") && (turnEndedInError || result.is_error === true)
            ? "error_during_execution"
            : subtype;
          resultNumTurns = result.num_turns as number | undefined;

          // How full the context is: the last top-level API call's own input side (cache reads
          // included — a cached prefix occupies the window like a fresh one) over that model's
          // window. Never `modelUsage`'s token counts: they are summed over every API call of
          // the turn, so a turn of ten tool calls on a 270k context read as 2.7M, i.e. 100%.
          const modelUsage = (result.modelUsage ?? result.model_usage) as Record<string, any> | undefined;
          const contextWindow = contextWindowOf(modelUsage, lastContextModel);
          if (lastContextTokens != null && contextWindow > 0) {
            resultContextWindowPct = Math.min(Math.round((lastContextTokens / contextWindow) * 100), 100);
          }

          // Token split for this turn. The transcript is replayed on every turn, so whether
          // it came from cache is what separates a cheap turn from an expensive one — the
          // SDK reports it and nothing downstream could reconstruct it later.
          // The account rides along because the prompt cache is scoped to it: a cold prefix
          // on a turn that changed accounts has a different cause than one on a session that
          // stayed put, and the two are indistinguishable without it.
          const turnUsage = buildTurnUsage(modelUsage, {
            coldReason: coldReasonForNextResult,
            ...(account && {
              accountId: account.id,
              accountLabel: account.label ?? account.email ?? undefined,
            }),
            ...(lastContextTokens != null && { contextTokens: lastContextTokens }),
            ...(lastCacheTtlMs != null && { cacheTtlMs: lastCacheTtlMs }),
            ...(compactedAt != null && { compactedAt }),
          });
          coldReasonForNextResult = undefined;
          if (turnUsage) {
            usageLog.info(`session=${sessionId} ${formatTurnUsageLog(turnUsage)}`);
            try {
              insertTurnUsage({
                sessionId,
                model: turnUsage.model,
                inputTokens: turnUsage.inputTokens,
                outputTokens: turnUsage.outputTokens,
                cacheReadTokens: turnUsage.cacheReadTokens,
                cacheWriteTokens: turnUsage.cacheWriteTokens,
                contextWindow: turnUsage.contextWindow,
                costUsd: turnUsage.costUsd,
                coldStart: turnUsage.coldStart,
                coldReason: turnUsage.coldReason,
                accountId: turnUsage.accountId,
                accountLabel: turnUsage.accountLabel,
                contextTokens: turnUsage.contextTokens,
                cacheTtlMs: turnUsage.cacheTtlMs,
                compactedAt: turnUsage.compactedAt,
              });
            } catch (err) {
              // Accounting must never break a turn that already succeeded.
              usageLog.warn(`session=${sessionId} failed to persist turn usage: ${(err as Error).message}`);
            }
          }

          // The turn is over: a crash from here on has nothing to resume, and must not re-send
          // this instruction. `turnProgressed` goes with it, so the next turn starts clean.
          const finished = this.streamingSessions.get(sessionId);
          if (finished) { finished.awaitingReply = false; noteTurnEnded(finished); }
          turnProgressed = false;

          // Streaming input: yield done for this turn, then continue for next turn
          yieldedDone = true;
          yield {
            type: "done",
            sessionId,
            resultSubtype: resultSubtype as any,
            numTurns: resultNumTurns,
            contextWindowPct: resultContextWindowPct,
            costUsd: resultCostUsd,
            lastMessageUuid: lastAssistantUuid,
            ...(turnUsage && { usage: turnUsage }),
          };

          // Reset per-turn state for next turn
          lastPartialText = "";
          pendingToolCount = 0;
          assistantContent = "";
          resultSubtype = undefined;
          turnEndedInError = false;
          resultNumTurns = undefined;
          resultContextWindowPct = undefined;
          resultCostUsd = undefined;
          lastAssistantUuid = undefined;
          sdkEventCount = 0;
          // `lastContextTokens` deliberately survives the reset: a context does not shrink
          // between turns of one subprocess, so the last measurement stays true until a new
          // call replaces it. Clearing it would report "cannot measure" for a turn that
          // errored before its first assistant message, losing a figure that is still valid.
          // Reset auth retry budget on successful turn — each new turn gets a fresh
          // budget so OAuth tokens rotated mid-conversation can still trigger refresh
          if (!subtype || subtype === "success") authRetryCount = 0;
          continue; // Wait for next turn from generator
        }
      }

      // Yield remaining approval events
      yield* approvals.drain();

      if (!hadAnyEvents) {
        yield { type: "error", message: "Claude did not respond. Check that 'claude' CLI works in your terminal." };
      }
      break; // Exit retryLoop — normal completion
      } // end retryLoop
      break crashRetryLoop; // Normal completion — exit crash retry loop
    } catch (crashErr) {
      const crashMsg = (crashErr as Error).message ?? String(crashErr);
      const stderrInfo = stderrBuffer.trim() ? ` stderr: ${stderrBuffer.trim().slice(-500)}` : "";

      // Clean up crashed subprocess before retry or error. Read what the turn was doing FIRST:
      // the retry below needs it, and deleting the entry is what used to send it back to the
      // message that opened the stream.
      this.activeQueries.delete(sessionId);
      const ss = this.streamingSessions.get(sessionId);
      if (ss) {
        crashed = { content: ss.lastUserContent, images: ss.lastUserImages, clientMessageId: ss.lastClientMessageId, awaiting: ss.awaitingReply === true, turnOpen: cliTurnRunning(ss) };
        ss.controller.done(); ss.query.close(); this.streamingSessions.delete(sessionId);
      } else {
        crashed = { content: modelInput, images: opts?.images, clientMessageId: opts?.clientMessageId, awaiting: false, turnOpen: false };
      }
      log.debug(`session=${sessionId} streaming session ended`);
      // The subprocess died with whatever it still had queued, so none of those pushes will open
      // a turn; a retry registers again what it re-sends. An abort or a close was already cleared
      // where it happened, and clearing again here, later, could drop a message sent since.
      if (!crashMsg.includes("abort") && !crashMsg.includes("closed")) this.turnBinder.forget(sessionId);

      // Each case below logs itself: a cancel or a closed socket is not a failure.
      if (crashMsg.includes("abort") || crashMsg.includes("closed")) {
        // User-initiated abort or WS closed — nothing to report
        log.info(`session=${sessionId} query closed: ${crashMsg}`);
      } else if (crashMsg.includes("exited with code") && crashRetryCount < MAX_CRASH_RETRIES) {
        // Subprocess crashed — auto-retry once before surfacing the error
        crashRetryCount++;
        log.warn(`session=${sessionId} subprocess crashed: ${crashMsg} — auto-retrying (attempt ${crashRetryCount}/${MAX_CRASH_RETRIES})${stderrInfo}`);
        stderrBuffer = ""; // Reset for retry
        await new Promise((r) => setTimeout(r, 1000));
        continue crashRetryLoop;
      } else if (crashMsg.includes("exited with code")) {
        log.error(`session=${sessionId} CLI crashed after retry: ${crashMsg}${stderrInfo}`);
        const userHint = stderrInfo ? ` (${stderrBuffer.trim().slice(-200)})` : "";
        yield { type: "error", message: `SDK subprocess crashed.${userHint} Send another message to auto-recover.` };
      } else if (isEchoOfResultError(crashMsg, lastResultErrorDetail)) {
        // The result that ended the turn already said this; the CLI then exited with code 1.
        log.info(`session=${sessionId} CLI exited after the error result already shown: ${crashMsg.slice(0, 300)}`);
      } else {
        log.error(`session=${sessionId} cwd=${meta.projectPath} error: ${crashMsg}${stderrInfo}`);
        yield { type: "error", message: `SDK error: ${crashMsg}` };
      }
      break crashRetryLoop; // Exit after error handling (non-retryable)
    }
    } // end crashRetryLoop

    } catch (outerErr) {
      // Setup errors (account auth, env) — not retryable
      const msg = (outerErr as Error).message ?? String(outerErr);
      log.error(`session=${sessionId} setup error: ${msg}`);
      yield { type: "error", message: `SDK error: ${msg}` };
    } finally {
      // Final cleanup — ensure no leaked streaming session
      if (this.livePermission.get(sessionId) === live) this.livePermission.delete(sessionId);
      this.activeQueries.delete(sessionId);
      const ss = this.streamingSessions.get(sessionId);
      if (ss) { ss.controller.done(); ss.query.close(); this.streamingSessions.delete(sessionId); }
    }

    // Final done event when query ends (crash, close, generator done)
    // Skip if we already yielded done from the result handler (avoid duplicate)
    if (!yieldedDone) {
      yield {
        type: "done",
        sessionId,
        // A turn given up on after its retries (auth, usage or rate limit) breaks out before
        // any result arrives, and still has to say it failed.
        resultSubtype: (resultSubtype ?? (turnEndedInError ? "error_during_execution" : undefined)) as any,
        numTurns: resultNumTurns,
        contextWindowPct: resultContextWindowPct,
        costUsd: resultCostUsd,
        lastMessageUuid: lastAssistantUuid,
      };
    }
  }


  /**
   * MCP servers for a query in `cwd`: PPM's own (read fresh — the user may add or remove
   * one between chats) over those inherited from Claude Code's ~/.claude.json for this
   * project. PPM entries win on a name conflict.
   */
  private resolveMcpServers(cwd: string): Record<string, unknown> {
    const inherited = this.getProviderConfig().inherit_claude_mcp !== false
      ? listInheritedClaudeMcpServers(cwd)
      : {};
    return { ...inherited, ...mcpConfigService.list() };
  }

  /**
   * A subprocess that never receives a prompt, for control requests only — MCP status
   * and MCP sign-in. It is configured like a chat query in `cwd` (same CLI, settings
   * sources and MCP servers), so it sees exactly the servers a chat there would, and it
   * never calls the model. The caller owns it and must `close()` it: an OAuth flow's
   * localhost callback listener lives inside this process.
   */
  openMcpControlQuery(cwd: string): { query: any; close: () => void } {
    const providerConfig = this.getProviderConfig();
    const cliExecutablePath = resolveCliExecutablePath(
      (providerConfig as { cli_command?: string }).cli_command,
    );
    const mcpServers = this.resolveMcpServers(cwd);
    const { generator, controller } = createMessageChannel();
    const q = startQuery({
      prompt: generator,
      options: {
        ...(needsNodeInterpreter(process.platform, cliExecutablePath) && { executable: "node" }),
        ...(cliExecutablePath && { pathToClaudeCodeExecutable: cliExecutablePath }),
        cwd,
        settingSources: [...CLAUDE_SETTING_SOURCES],
        // No account: MCP OAuth tokens belong to the CLI's own credential store, the same
        // one an interactive `claude` writes, and no model call is ever made here.
        env: this.buildQueryEnv(cwd, null),
        settings: { permissions: { allow: [], deny: [] } },
        ...(Object.keys(mcpServers).length > 0 && { mcpServers }),
        stderr: (chunk: string) => {
          const line = chunk.trim();
          if (line) mcpControlLog.debug(`stderr: ${line.slice(0, 300)}`);
        },
      } as any,
    });
    let closed = false;
    return {
      query: q,
      close: () => {
        if (closed) return;
        closed = true;
        controller.done();
        q.close();
      },
    };
  }

  /**
   * Reconnect one MCP server inside a live chat subprocess, so a sign-in finished
   * elsewhere shows up without restarting the conversation. Returns the server's status
   * afterwards, or null when the session has no live subprocess.
   */
  async reconnectMcpServer(sessionId: string, serverName: string): Promise<string | null> {
    const ss = this.streamingSessions.get(sessionId);
    if (!ss) return null;
    try {
      await ss.query.reconnectMcpServer(serverName);
    } catch (e) {
      log.warn(`session=${sessionId} reconnectMcpServer(${serverName}) failed: ${(e as Error).message}`);
    }
    try {
      const statuses: Array<{ name: string; status: string }> = await ss.query.mcpServerStatus();
      return statuses.find((s) => s.name === serverName)?.status ?? null;
    } catch {
      return null;
    }
  }

  /**
   * The effort this session's CLI sends and what overrides the pick, asked of the CLI itself:
   * `CLAUDE_CODE_EFFORT_LEVEL`, a settings cap, an organization limit and the model's own levels
   * all count there, while the `--effort` PPM passed is only one input to it. Null when the
   * session has no live subprocess or the CLI does not answer.
   */
  async readEffortStatus(sessionId: string): Promise<EffortStatus | null> {
    const ss = this.streamingSessions.get(sessionId);
    if (!ss) return null;
    const cli = ss.query as unknown as EffortSettingsQuery;
    try {
      const [answer, init] = await Promise.all([
        withTimeout(cli.getSettings(), EFFORT_READ_TIMEOUT_MS, "Claude did not report its settings"),
        withTimeout(cli.initializationResult(), EFFORT_READ_TIMEOUT_MS, "Claude did not report its models").catch(() => undefined),
      ]);
      return effortStatusFromCli({
        answer,
        models: init?.models,
        requested: this.startedEffort.get(sessionId),
        processEnv: process.env[EFFORT_ENV_VAR],
        userFile: userSettingsFile(process.env).shown,
      });
    } catch (e) {
      log.debug(`session=${sessionId} effort status unavailable: ${(e as Error).message}`);
      return null;
    }
  }

  /** What the settings files say about effort for a chat in `projectPath` no CLI has answered for yet. */
  estimateEffortStatus(projectPath: string | undefined, model?: string): EffortStatus {
    return estimateEffortStatus({ projectPath, model, env: process.env });
  }

  /** Abort and fully teardown the streaming session — user must resume to continue */
  abortQuery(sessionId: string, source = "unknown"): void {
    // The CLI is killed with its queue: a push it had not submitted yet never opens a turn, and
    // left pending it would bind the next prompt with the same words to the wrong message.
    this.turnBinder.forget(sessionId);
    const ss = this.streamingSessions.get(sessionId);
    if (ss) {
      // Signal generator to end, then close the query (kills bun subprocess)
      ss.controller.done();
      ss.query.close();
      this.streamingSessions.delete(sessionId);
      this.activeQueries.delete(sessionId);
      this.teardownReasons.set(sessionId, source);
      log.info(`abortQuery: closed streaming session=${sessionId} source=${source}`);
      // Capture stack to identify caller during debugging intermittent abort bugs
      if (log.isEnabled("debug")) {
        const stack = new Error().stack?.split("\n").slice(2, 5).join(" | ").replace(/\s+/g, " ") ?? "no-stack";
        log.debug(`abortQuery: session=${sessionId} stack=${stack}`);
      }
      return;
    }
    // Non-streaming fallback
    const q = this.activeQueries.get(sessionId);
    if (q) {
      q.close();
      this.activeQueries.delete(sessionId);
      log.info(`abortQuery: closed non-streaming session=${sessionId} source=${source}`);
    }
  }

  /**
   * Every message in the transcript, compacted-away segments included.
   *
   * `getSessionMessages` walks back from the newest message through
   * `parentUuid`, and the `compact_boundary` record Claude Code writes when it
   * compacts carries `parentUuid: null` — so the walk stops there and
   * `getMessages` answers with the last segment only. That is right for the
   * chat view, which shows the compact summary with a "Load previous
   * conversation" button beside it. The search index has no such affordance:
   * asking it the same question indexed 179 of one session's 1084 messages and
   * left the oldest 18 hours of it unfindable by any query. Reading the file
   * linearly ignores the `parentUuid` chain and costs less than the SDK call
   * (40ms for a 6.9MB transcript).
   */
  async getFullMessages(sessionId: string, opts?: { maxBytes?: number }): Promise<ChatMessage[]> {
    const transcriptDir = resolveSessionDir(sessionId, getSessionProjectPath(sessionId));
    if (transcriptDir) {
      const file = `${transcriptDir}.jsonl`;
      // Nothing else bounds this path. `validateJsonlPath` guards the route
      // that serves one chat's pre-compact scroll; the search indexer arrives
      // here instead, unattended and once per stale session — and a bumped
      // INDEXER_VERSION makes that every session on disk. Parsing costs about
      // 4.3× the file in transient allocator growth (measured: 88.6MB → +355MB
      // RSS, which neither a forced GC nor dropping the array gives back), so
      // past the bound the newest `FULL_PARSE_MAX_BYTES` are read and the rest
      // of the history is left out of the index rather than out of memory.
      // `maxBytes` is a parameter only so a test can assert the window against a
      // one-byte-over fixture: a real 128MB transcript is a 12s read even when
      // the point is that most of it goes unread.
      const fromByte = fullParseWindow(file, opts?.maxBytes);
      if (fromByte > 0) {
        log.warn(`getFullMessages: ${sessionId} transcript is over the full-parse bound — indexing from byte ${fromByte} on, older segments stay out of the index`);
      }
      try {
        const fromFile = await parseJsonlTranscript(file, undefined, { fromByte });
        if (fromFile.length > 0) return fromFile;
      } catch { /* unreadable or malformed — fall back to the conversation */ }
    }
    return this.getMessages(sessionId);
  }

  async getMessages(sessionId: string): Promise<ChatMessage[]> {
    try {
      const sessionDir = resolveSessionDir(sessionId, getSessionProjectPath(sessionId));
      const { messages, fromByte } = await readSessionMessages(sessionId, sessionDir ? `${sessionDir}.jsonl` : null);
      const parsed = messages.map((msg) => parseSessionMessage(msg));

      const merged = mergeToolResultMessages(parsed);

      // Nest child events under their parent Agent/Task tool_use's children array.
      // Cross-message: a backgrounded subagent's events land in later messages
      // than the Agent tool_use that spawned it.
      nestChildEventsAcrossMessages(merged);

      // Newer CLIs store each subagent's transcript in <session>/subagents/
      // instead of inline sidechain lines — merge them back as card children.
      if (sessionDir) mergeSubagentChildren(sessionDir, merged);

      // The SDK walk stops at the `compact_boundary` record and never yields it, so what
      // each compaction cost has to come from the file the walk read — the same range of it.
      if (sessionDir) {
        applyCompactions(merged, await readCompactions(`${sessionDir}.jsonl`, { fromByte }).catch(() => new Map()));
      }

      // A backgrounded Agent's tool result is only a launch ack; its real outcome arrives
      // later as a <task-notification>. Stamp that onto the tool_use so the card can tell
      // "spawned" from "finished" instead of showing a check the moment the ack lands.
      applyBackgroundAgentStatus(merged);

      return merged.filter(
        (msg) => msg.content.trim().length > 0 || (msg.events && msg.events.length > 0),
      );
    } catch (e) {
      // Returned as an empty chat, as before: this is the only place that says why.
      log.error(`session=${sessionId} getMessages failed:`, e);
      return [];
    }
  }
}

/** The SDK's `getSessionMessages`, reading only the end of a long transcript (`claude-transcript-tail.ts`). */
function latestSessionMessages(sessionId: string) {
  const sessionDir = resolveSessionDir(sessionId, getSessionProjectPath(sessionId));
  return readSessionMessages(sessionId, sessionDir ? `${sessionDir}.jsonl` : null);
}

const SDK_SESSION_PAGE = 200;
/** Hard stop so a pathological directory cannot spin here. */
const SDK_SESSION_MAX_PAGES = 100;

/** Every session the SDK can parse in `dir`, paged until exhausted. */
async function listAllSdkSessions(
  dir: string,
): Promise<Awaited<ReturnType<typeof sdkListSessions>>> {
  const all: Awaited<ReturnType<typeof sdkListSessions>> = [];
  for (let page = 0; page < SDK_SESSION_MAX_PAGES; page++) {
    const batch = await sdkListSessions({
      dir,
      limit: SDK_SESSION_PAGE,
      offset: page * SDK_SESSION_PAGE,
    });
    all.push(...batch);
    if (batch.length < SDK_SESSION_PAGE) break;
  }
  return all;
}

/**
 * Scan a JSONL project directory for sessions that the SDK's listSessions missed.
 * The SDK uses a 64KB head buffer; sessions with very large first messages
 * (e.g., pasted API docs) can't be parsed and are silently dropped.
 * We extract title from queue-operation content or first user message.
 */
// Cache findMissingSessions results to avoid thousands of sync FS reads per request
/**
 * A result message for a DEBUG line: ids, counts and usage. Never `result` (the reply's text)
 * or `permission_denials` (the inputs of the tools that were refused).
 */
function resultLogFields(result: any): string {
  return JSON.stringify({
    subtype: result.subtype,
    is_error: result.is_error,
    num_turns: result.num_turns,
    stop_reason: result.stop_reason,
    duration_ms: result.duration_ms,
    duration_api_ms: result.duration_api_ms,
    total_cost_usd: result.total_cost_usd,
    usage: result.usage,
    session_id: result.session_id,
    uuid: result.uuid,
  });
}

const missingSessionsCache = new Map<string, { sessions: SessionInfo[]; ts: number }>();
const MISSING_SESSIONS_TTL_MS = 60_000; // 60 seconds
/** The listing failure last WARNed per directory, until a listing there succeeds again. */
const listFailureWarned = new Map<string | undefined, string>();

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
function findMissingSessions(
  dir: string,
  knownIds: Set<string>,
  providerId: string,
): SessionInfo[] {
  let resolvedDir: string;
  try { resolvedDir = require("node:fs").realpathSync(dir).normalize("NFC"); } catch { resolvedDir = dir; }
  // Match SDK's path encoding: replace all non-alphanumeric chars with "-"
  const encodedDir = resolvedDir.replace(/[^a-zA-Z0-9]/g, "-");
  let jsonlDir = resolve(claudeProjectsDir(), encodedDir);
  // SDK truncates to 200 chars + hash for long paths; try prefix match as fallback
  if (!existsSync(jsonlDir) && encodedDir.length > 200) {
    const prefix = encodedDir.slice(0, 200);
    try {
      const match = readdirSync(claudeProjectsDir()).find((d) => d.startsWith(prefix + "-"));
      if (match) jsonlDir = resolve(claudeProjectsDir(), match);
      else return [];
    } catch { return []; }
  }
  if (!existsSync(jsonlDir)) return [];

  const results: SessionInfo[] = [];
  for (const file of readdirSync(jsonlDir)) {
    if (!file.endsWith(".jsonl")) continue;
    const id = file.slice(0, -6);
    if (!UUID_RE.test(id) || knownIds.has(id)) continue;

    try {
      const filePath = resolve(jsonlDir, file);
      const stat = statSync(filePath);
      // Read first 512 bytes — enough to extract title from queue-operation content
      const buf = Buffer.alloc(512);
      const { openSync, readSync, closeSync } = require("node:fs") as typeof import("node:fs");
      const fd = openSync(filePath, "r");
      const bytesRead = readSync(fd, buf, 0, 512, 0);
      closeSync(fd);
      const head = buf.toString("utf-8", 0, bytesRead);

      let title = "Chat";
      // Extract "content" value via string search (JSON may be truncated)
      const idx = head.indexOf('"content":"');
      if (idx >= 0) {
        const start = idx + 11; // length of '"content":"'
        // Read up to 120 chars or next unescaped quote
        let end = start;
        while (end < head.length && end - start < 200) {
          if (head[end] === "\\" ) { end += 2; continue; }
          if (head[end] === '"') break;
          end++;
        }
        const raw = stripSharedContext(head.slice(start, end).replace(/\\n/g, "\n").replace(/\\"/g, '"').trim()).replace(/\n/g, " ");
        if (raw.length > 0) {
          title = raw.length > 120 ? raw.slice(0, 120) + "…" : raw;
        }
      }

      results.push({
        id,
        providerId,
        title,
        createdAt: new Date(stat.mtime).toISOString(),
        updatedAt: new Date(stat.mtime).toISOString(),
      });
    } catch { /* skip unreadable files */ }
  }
  return results;
}
