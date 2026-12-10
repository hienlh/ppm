/** Served-production fixture for the PPM Assistant e2e (tests/e2e/assistant-e2e.mjs). Adapted from
 * tab-tools-server. Requires an isolated home and PPM directory, serves the scratch Vite bundle
 * named by PPM_ASSISTANT_WEB_DIR, and answers every turn with a scripted provider — registered as
 * both "claude" and "codex" — that calls the real `/api/assistant-mcp` endpoint the way the CLIs
 * do, with the bearer token the turn was handed. No real SDK or CLI runs.
 *
 * What a scripted turn can do (each op of the script the test posted):
 *  - `mcp`: call one of the Assistant's tools and report its answer as the tool's result;
 *  - `builtin`: a provider-side tool (WebFetch, Read, Bash). In an Assistant session the decision
 *    is the real Claude policy, `assistantToolDecision`, which the Claude provider's PreToolUse
 *    hook calls; "ask" puts a provider card on the chat and waits for the answer, as the hook's
 *    `waitForApproval` does. In an ordinary chat it asks unless the chat runs in bypass mode;
 *  - `text`: say something (markdown included);
 *  - `sleep`: take that long (a Stop ends it at once);
 *  - `error`: end the turn on an error, as a provider that gave up does (nothing said after it);
 *  - `fail`: the run itself throws, as a crashed CLI does;
 *  - `codexPatch` / `codexQuestion`: a card shaped exactly as the Codex provider sends it — a
 *    patch approval that names files and never its diff, and `item/tool/requestUserInput`'s
 *    questions with their own ids, answered by id;
 *  - `session`: call one of PPM's session tools (`ppm-sessions`: `create_session`,
 *    `send_to_session`, `session_status`, `report_to_assistant`) with the turn's own token;
 *  - `writeFile`: leave a file on disk inside the chat's project, as the model's Write would;
 *  - `shell`: ask to run this PPM's own CLI with the op's arguments (a Bash card, decided as
 *    `builtin` is) and, once approved, really run it with the provider's environment
 *    (`assistant-shell-op.ts`). The record's `shell` holds the line, exit code and both streams.
 * A builtin may be any tool (Write, Edit, AskUserQuestion…); AskUserQuestion always asks, and the
 * answer the provider receives is recorded. A posted script runs on the session it names, on the
 * first turn whose message contains its `match`, or on whichever turn comes next.
 *
 * With PPM_ASSISTANT_FAKE_TELEGRAM=1 the Assistant's bot points at a fake Bot API and the bridge
 * runs (`assistant-telegram-fixture-setup.ts`). With PPM_ASSISTANT_FAKE_CLOUDFLARED=1 the fixture
 * refuses to start unless `<PPM_HOME>/bin/cloudflared` is `tests/fixtures/fake-cloudflared.ts`.
 * With PPM_ASSISTANT_MANAGER_LOOP=1 the Assistant's clock is one the e2e moves, the rules check
 * gets a scripted answer, and a project chat can be typed into (`assistant-manager-fixture.ts`).
 * With PPM_ASSISTANT_TASKS=1 (and the manager loop) the task store's events reach browsers and its
 * handed-off work checker runs on a clock the e2e moves (`ppm-tasks-fixture.ts`).
 * With PPM_ASSISTANT_RESTART_NEWS=1 each run is recorded as a server run and becomes restart news
 * (`assistant-restart-news-fixture.ts`); PPM_ASSISTANT_BOOT_SCRIPTS (JSON) posts match scripts
 * before the hub starts, since a wake turn can begin at its first tick.
 * The "codex" provider renames each new session on its first turn (`session_migrated`), as Codex
 * does when its thread id replaces PPM's draft id. Sessions and transcripts are kept in a JSON
 * file (PPM_ASSISTANT_FIXTURE_STATE) and Claude's are also written where the CLI writes them, so
 * a restarted fixture (PPM_ASSISTANT_FIXTURE_RESUME=1, same PPM_HOME) still knows every chat.
 */
import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";

const canonical = (path: string) => realpathSync(path).replace(/\\/g, "/").toLowerCase();
const ppmHome = process.env.PPM_HOME, sandboxHome = process.env.HOME;
const profile = process.env.USERPROFILE, realHomePath = process.env.PPM_HTML_TEST_REAL_HOME;
if (!ppmHome || !sandboxHome || !profile || !realHomePath) throw new Error("Fixture requires isolated PPM_HOME, HOME, USERPROFILE and the parent's real home.");
const realHome = canonical(realHomePath), privateHome = canonical(sandboxHome), privatePpm = canonical(ppmHome);
if (privateHome === realHome || canonical(profile) !== privateHome || privatePpm === realHome ||
    privatePpm === `${realHome}/.ppm` || privatePpm.startsWith(`${realHome}/.ppm/`)) {
  throw new Error("Refusing the production home or PPM directory");
}
const resuming = process.env.PPM_ASSISTANT_FIXTURE_RESUME === "1";
if (!resuming && existsSync(resolve(ppmHome, "ppm.db"))) throw new Error("Fixture requires an empty PPM_HOME");
if (resuming && !existsSync(resolve(ppmHome, "ppm.db"))) throw new Error("A resumed fixture needs the database its first run created");
if (process.argv.includes("__serve__") || process.env.PPM_ALLOW_PROD_DB) throw new Error("Production flags are forbidden");
const port = Number(process.env.PPM_HTML_TEST_PORT);
if (!Number.isInteger(port) || port < 1024 || port > 65535) throw new Error("Invalid fixture port");
const statePath = process.env.PPM_ASSISTANT_FIXTURE_STATE;
if (!statePath || !canonical(dirname(resolve(statePath))).startsWith(canonical(resolve(ppmHome, "..")))) {
  throw new Error("PPM_ASSISTANT_FIXTURE_STATE must name a file beside the isolated PPM_HOME");
}
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");
process.env.SHELL = process.platform === "win32" ? "cmd.exe" : "/bin/bash";

// Import services only after validating environment isolation.
const { APPROVAL_TIMEOUT_ENV, approvalTimeoutMs } = await import("../../../src/services/assistant-mcp/assistant-approval-broker");
if (!process.env[APPROVAL_TIMEOUT_ENV]) throw new Error(`${APPROVAL_TIMEOUT_ENV} must be set: without it a card nobody answers waits for ever`);
const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("ai", {
  default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false, tab_tools: true,
  // The session tools are how the Assistant opens and messages chats; Settings → Tools leaves
  // them off until the user answers the feature's introduction.
  ppm_tools: { create_session: true, send_to_session: true, session_status: true },
  providers: {
    claude: { type: "mock", permission_mode: "bypassPermissions" },
    codex: { type: "mock", permission_mode: "bypassPermissions" },
  },
});
// PPM_ASSISTANT_ANSWER_INTROS=1 answers every "PPM has new features" question at startup, "off"
// unless PPM_FIXTURE_LEAVE_INTROS names it (assistant-full-mode-e2e.mjs). Off by default: other
// suites rely on the questions being pending.
if (process.env.PPM_ASSISTANT_ANSWER_INTROS === "1") await (await import("./answer-feature-intros")).answerFeatureIntrosAtStartup();
const managerLoop = process.env.PPM_ASSISTANT_MANAGER_LOOP === "1"
  ? await (await import("./assistant-manager-fixture")).setupManagerLoop({ port })
  : null;
// The task store's events and its handed-off work checker on a clock the e2e moves (ppm-tasks-e2e.mjs).
if (process.env.PPM_ASSISTANT_TASKS === "1" && !managerLoop) throw new Error("PPM_ASSISTANT_TASKS needs PPM_ASSISTANT_MANAGER_LOOP=1");
const tasksFixture = process.env.PPM_ASSISTANT_TASKS === "1"
  ? await (await import("./ppm-tasks-fixture")).setupTasksFixture()
  : null;
// This run recorded at boot as the server records it, before anything can start a turn: the hub
// startup below turns it into restart news (assistant-restart-news-e2e.mjs only).
const restartNews = process.env.PPM_ASSISTANT_RESTART_NEWS === "1"
  ? await (await import("./assistant-restart-news-fixture")).setupRestartNews()
  : null;

// A forward spawns whatever sits where PPM looks for cloudflared, and downloads the real one when
// nothing does. A run that forwards ports must have put the stand-in there first.
if (process.env.PPM_ASSISTANT_FAKE_CLOUDFLARED === "1") {
  const { getCloudflaredPath } = await import("../../../src/services/cloudflared.service");
  const binary = getCloudflaredPath();
  if (!existsSync(binary) || !readFileSync(binary).includes("https://e2e-")) throw new Error(`${binary} is not the fake cloudflared`);
}

const telegram = process.env.PPM_ASSISTANT_FAKE_TELEGRAM === "1"
  ? await (await import("./assistant-telegram-fixture-setup")).setupFakeTelegram({ resuming })
  : null;

const { stringifyToolResultContent } = await import("../../../src/shared/tool-result-content");
const { normalizeCodexQuestions } = await import("../../../src/shared/approval-questions");
const { stripSharedContext } = await import("../../../src/shared/provider-context");
const { setServerListenAddress } = await import("../../../src/services/server-listen-address");
const { assistantToolDecision } = await import("../../../src/services/assistant/assistant-tool-policy");
const { setSessionMetadata, setSessionProvider } = await import("../../../src/services/db.service");
const { CODEX_ASSISTANT_MCP_SERVER, CLAUDE_ASSISTANT_MCP_PREFIX } = await import("../../../src/shared/assistant-tool-names");
const { decodeMessageBlocks } = await import("../../../src/shared/chat-message-blocks");
const { NEWS_OPENER } = await import("../../../src/services/assistant-wake/wake-news-text");
const { NO_REPLY_TEXT } = await import("../../../src/shared/assistant-cards");
const { CLAUDE_SESSION_COLLAB_MCP_SERVER, CODEX_SESSION_COLLAB_MCP_SERVER } = await import("../../../src/shared/session-collab");
const shellOp = await import("./assistant-shell-op");
type SendOpts = import("../../../src/providers/provider.interface").SendMessageOpts;
type ChatEvent = import("../../../src/providers/provider.interface").ChatEvent;
type ChatMessage = import("../../../src/providers/provider.interface").ChatMessage;
type Session = import("../../../src/providers/provider.interface").Session;
type SessionInfo = import("../../../src/providers/provider.interface").SessionInfo;

type ScriptOp =
  | { mcp: string; args?: Record<string, unknown>; wait?: number }
  | { builtin: string; input: Record<string, unknown> }
  | { text: string }
  | { sleep: number }
  | { error: string }
  | { fail: string }
  | { codexPatch: { files: string[]; reason?: string } }
  | { codexQuestion: { questions: Array<Record<string, unknown>> } }
  | { session: string; args?: Record<string, unknown> }
  | { writeFile: { path: string; text: string } }
  | { shell: { args: string[] } }
  /** A task left running past the turn, reported as the Claude provider reports one (`task_started`). */
  | { background: { taskId: string; tool?: string; command?: string; description?: string } };
/**
 * One posted script: the ops of one turn. `match` is looked for in the message and in what PPM put
 * in the shared-context block (a wake turn's news is only there); `sessionId` with `match` keeps
 * it to that session. `reply` replaces the turn's closing words.
 */
interface Script { label: string; ops: ScriptOp[]; match?: string; sessionId?: string; reply?: string }

interface CallRecord {
  label: string;
  sessionId: string;
  provider: string;
  op: ScriptOp;
  /** The turn ran as an Assistant session (the chat service set `assistantSession`). */
  assistant: boolean;
  /** The turn carried the Assistant's MCP access. */
  handed: boolean;
  status?: number;
  isError?: boolean;
  text?: string;
  ms?: number;
  /** For a builtin: the policy's decision, and the card's answer when it asked. */
  decision?: "allow" | "ask";
  approved?: boolean;
  /** What the provider was handed with the answer (a question card's answers, in its own shape). */
  answer?: unknown;
  done?: boolean;
  /** For a `shell` op that ran: the line, its exit code and both streams (not its environment). */
  shell?: { line: string; code: number; stdout: string; stderr: string; envKeys: string[] };
}

interface StoredSession extends Session { messages: ChatMessage[] }

/** Everything the scripted provider knows, kept on disk so a restarted fixture knows it too. */
const state: { sessions: Record<string, StoredSession> } = existsSync(statePath)
  ? JSON.parse(readFileSync(statePath, "utf8"))
  : { sessions: {} };
const saveState = () => writeFileSync(statePath, JSON.stringify(state));

/** Scripts waiting for a turn: by session id, or "*" for whichever turn comes next. */
const scripts = new Map<string, Script[]>();
/** Scripts waiting for the first turn whose message contains their `match`. */
const matchScripts: Script[] = [];
// Scripts a restarted fixture needs before the hub starts: a wake turn can begin at the hub's first
// tick, before any test route could post one. Each needs a `match`.
for (const s of JSON.parse(process.env.PPM_ASSISTANT_BOOT_SCRIPTS ?? "[]") as Script[]) {
  if (typeof s.label !== "string" || !Array.isArray(s.ops) || typeof s.match !== "string" || !s.match) throw new Error("A boot script needs label, ops and match");
  matchScripts.push(s);
}
const calls: CallRecord[] = [];
const turnsSeen: Array<{
  label: string; sessionId: string; provider: string; message: string; assistant: boolean; images: number; mode?: string; at: number;
  /** What PPM put in the shared-context block, the priority it sent the message with, and the run (stream) that took it. */
  sharedContext?: string; priority?: string; runId: string;
  /** The message as PPM's block decoder reads it: content, sender, provenance, the user's words. */
  blocks: ReturnType<typeof decodeMessageBlocks>;
  /** The instruction block an Assistant turn carried. */
  instructions?: string;
}> = [];
const pendingApprovals = new Map<string, (answer: { approved: boolean; data?: unknown }) => void>();

function takeScript(ids: string[], haystack: string): Script | null {
  const matched = matchScripts.findIndex((s) => haystack.includes(s.match!) && (!s.sessionId || ids.includes(s.sessionId)));
  if (matched >= 0) return matchScripts.splice(matched, 1)[0]!;
  for (const id of [...ids, "*"]) {
    const queue = scripts.get(id);
    if (queue?.length) return queue.shift()!;
  }
  return null;
}

/** Waits `ms`, or less when the run is stopped. */
const pause = (ms: number, signal: AbortSignal) => new Promise<void>((done) => {
  const timer = setTimeout(done, ms);
  signal.addEventListener("abort", () => { clearTimeout(timer); done(); }, { once: true });
});

/** Same encoding the CLI uses for a project's transcript folder. */
const claudeSlug = (projectPath: string) => projectPath.replace(/[/\\:.]/g, "-");

/** A follow-up waiting for the session's live run, and how that run is told to stop. */
interface LiveRun { id: string; queue: Array<{ message: string; opts?: SendOpts }>; wake?: () => void; abort: AbortController; cards: Set<string> }

class ScriptedProvider {
  readonly supportsAssistantSessions = true;
  /** `create_session` may open a Design chat (the chat-cards e2e asks for one); off elsewhere. */
  readonly supportsDesignInstructions = process.env.PPM_ASSISTANT_FIXTURE_DESIGN === "1";
  /** The manager-loop e2e reads the shared-context block as the provider is handed it, apart from the message. */
  readonly supportsSharedContext = managerLoop !== null;
  /** The rules check's one-shot question (manager-loop e2e only). */
  completeOnce?: (input: { prompt: string }) => Promise<{ text: string }>;
  /** Read by `chatService.getSession` (`(provider as any).sessions`). */
  readonly sessions = new Map<string, Session>();
  private live = new Map<string, LiveRun>();

  constructor(public id: "claude" | "codex", public name: string) {
    for (const s of Object.values(state.sessions)) if (s.providerId === id) this.sessions.set(s.id, this.publicSession(s));
  }

  private publicSession(s: StoredSession): Session {
    const { messages: _m, ...session } = s;
    return session;
  }

  private stored(id: string): StoredSession | undefined {
    const s = state.sessions[id];
    return s && s.providerId === this.id ? s : undefined;
  }

  async createSession(config: import("../../../src/providers/provider.interface").SessionConfig): Promise<Session> {
    const s: StoredSession = {
      id: crypto.randomUUID(), providerId: this.id, title: config.title ?? "New Chat",
      projectName: config.projectName, projectPath: config.projectPath, createdAt: new Date().toISOString(), messages: [],
    };
    state.sessions[s.id] = s;
    saveState();
    // As both real providers do: what finds a chat's project when nothing has it open (restart news).
    if (config.projectPath) setSessionMetadata(s.id, config.projectName, config.projectPath);
    this.sessions.set(s.id, this.publicSession(s));
    return this.publicSession(s);
  }

  async resumeSession(sessionId: string): Promise<Session> {
    const s = this.stored(sessionId);
    if (!s) throw new Error(`Session ${sessionId} not found`);
    this.sessions.set(s.id, this.publicSession(s));
    return this.publicSession(s);
  }

  private info(s: StoredSession): SessionInfo {
    return { id: s.id, providerId: s.providerId, title: s.title, projectName: s.projectName, createdAt: s.createdAt, updatedAt: s.messages.at(-1)?.timestamp ?? s.createdAt } as SessionInfo;
  }

  async listSessions(): Promise<SessionInfo[]> {
    return Object.values(state.sessions).filter((s) => s.providerId === this.id).map((s) => this.info(s));
  }

  /** By working directory, as both CLIs list a project's sessions. */
  async listSessionsByDir(dir: string): Promise<SessionInfo[]> {
    const fold = (p?: string) => (p ? resolve(p).toLowerCase() : "");
    return Object.values(state.sessions)
      .filter((s) => s.providerId === this.id && fold(s.projectPath) === fold(dir))
      .map((s) => this.info(s));
  }

  /** One session by id in a working directory, as the Claude provider looks a chat up in its CLI's folders. */
  async getSessionInfoById(sessionId: string, dir?: string): Promise<SessionInfo | null> {
    const s = this.stored(sessionId);
    const fold = (p?: string) => (p ? resolve(p).toLowerCase() : "");
    return s && (!dir || fold(s.projectPath) === fold(dir)) ? this.info(s) : null;
  }

  async deleteSession(sessionId: string): Promise<void> {
    delete state.sessions[sessionId];
    this.sessions.delete(sessionId);
    saveState();
  }

  async getMessages(sessionId: string): Promise<ChatMessage[]> {
    return this.stored(sessionId)?.messages ?? [];
  }

  resolveApproval(requestId: string, approved: boolean, data?: unknown): void {
    const settle = pendingApprovals.get(requestId);
    pendingApprovals.delete(requestId);
    settle?.({ approved, data });
  }

  /** A follow-up typed while the session's run is alive: it runs as that run's next turn. */
  pushMessage(sessionId: string, message: string, opts?: SendOpts): void {
    const run = this.live.get(sessionId);
    if (!run) throw new Error(`No live run for ${sessionId}`);
    run.queue.push({ message, opts });
    run.wake?.();
  }

  hasStreamingSession(sessionId: string): boolean {
    return this.live.has(sessionId);
  }

  abortQuery(sessionId: string): void {
    const run = this.live.get(sessionId);
    if (!run) return;
    run.abort.abort();
    run.wake?.();
  }

  /** Like the CLI providers, one run per session that stays alive between turns. */
  async *sendMessage(sessionId: string, message: string, opts?: SendOpts): AsyncIterable<ChatEvent> {
    await this.resumeSession(sessionId);
    const run: LiveRun = { id: crypto.randomUUID(), queue: [{ message, opts }], abort: new AbortController(), cards: new Set() };
    const ids = [sessionId];
    this.live.set(sessionId, run);
    try {
      yield { type: "system" as never, subtype: "init" } as never;
      while (!run.abort.signal.aborted) {
        const next = run.queue.shift();
        if (!next) {
          await new Promise<void>((wake) => { run.wake = wake; });
          run.wake = undefined;
          continue;
        }
        yield* this.turn(ids, run, next.message, next.opts);
      }
    } finally {
      for (const id of ids) this.live.delete(id);
      // A run that ends leaves no card waiting, as the Claude provider's session cleanup does.
      for (const requestId of run.cards) this.resolveApproval(requestId, false);
    }
  }

  private async *turn(ids: string[], run: LiveRun, message: string, opts?: SendOpts): AsyncIterable<ChatEvent> {
    let sessionId = ids.at(-1)!;
    let s = this.stored(sessionId)!;
    const assistant = opts?.assistantSession === true;
    // Codex replaces PPM's draft id with its thread id during a new chat's first turn.
    if (this.id === "codex" && s.messages.length === 0) {
      const threadId = crypto.randomUUID();
      setSessionMetadata(threadId, s.projectName, s.projectPath);
      setSessionProvider(threadId, this.id);
      delete state.sessions[s.id];
      s = { ...s, id: threadId };
      state.sessions[threadId] = s;
      this.sessions.set(threadId, this.publicSession(s));
      ids.push(threadId);
      this.live.set(threadId, run);
      yield { type: "session_migrated", oldSessionId: sessionId, newSessionId: threadId } as ChatEvent;
      sessionId = threadId;
    }
    // Titled from what the user wrote, as the CLIs do, not from the context PPM put before it.
    if (s.title === "New Chat") s.title = stripSharedContext(message).slice(0, 50);
    const now = () => new Date().toISOString();
    s.messages.push({ id: crypto.randomUUID(), role: "user", content: message, timestamp: now() });
    const script = takeScript(ids, `${message}\n${opts?.sharedContext ?? ""}`) ?? {
      label: `unscripted ${stripSharedContext(message).slice(0, 40)}`, ops: [],
      // A turn PPM started to tell the Assistant news it has nothing to add to, as the instructions ask.
      ...(managerLoop && message.includes(NEWS_OPENER) ? { reply: NO_REPLY_TEXT } : {}),
    };
    turnsSeen.push({
      label: script.label, sessionId, provider: this.id, message, assistant, images: opts?.images?.length ?? 0, mode: opts?.permissionMode, at: Date.now(),
      sharedContext: opts?.sharedContext, priority: opts?.priority, runId: run.id, blocks: decodeMessageBlocks(stripSharedContext(message)),
      // What PPM told the Assistant this turn, so a script can check where a section sits.
      ...(assistant && opts?.assistantInstructions ? { instructions: opts.assistantInstructions } : {}),
    });
    // Both CLIs put the user's message on disk as the turn starts, which is what proves a chat
    // in its first turn belongs to its project.
    if (s.projectPath) this.writeTranscript(s, "user", message);
    const access = opts?.assistantMcp;
    const events: ChatEvent[] = [];
    const emit = (ev: ChatEvent) => { events.push(ev); return ev; };
    let endedOnError = false;

    for (const op of script.ops) {
      if (run.abort.signal.aborted) break;
      if ("text" in op) { yield emit({ type: "text", content: op.text }); continue; }
      if ("sleep" in op) { await pause(op.sleep, run.abort.signal); continue; }
      if ("background" in op) {
        const b = op.background;
        const toolUseId = `tu-${crypto.randomUUID()}`;
        yield emit({ type: "tool_use", tool: b.tool ?? "Bash", input: { command: b.command, description: b.description, run_in_background: true }, toolUseId } as ChatEvent);
        yield emit({ type: "system", subtype: "task_started", taskId: b.taskId, taskToolUseId: toolUseId } as never);
        yield emit({ type: "tool_result", output: `Command running in background with ID: ${b.taskId}.`, toolUseId } as ChatEvent);
        continue;
      }
      if ("fail" in op) throw new Error(op.fail);
      if ("error" in op) {
        yield emit({ type: "error", message: op.error } as ChatEvent);
        endedOnError = true;
        break;
      }
      const record: CallRecord = { label: script.label, sessionId, provider: this.id, op, assistant, handed: !!access };
      calls.push(record);
      const toolUseId = `tu-${crypto.randomUUID()}`;
      if ("builtin" in op) {
        yield* this.builtin(record, op, toolUseId, run, s, opts, emit);
        continue;
      }
      if ("shell" in op) {
        yield* this.shell(record, op, toolUseId, run, s, opts, emit);
        continue;
      }
      if ("codexPatch" in op || "codexQuestion" in op) {
        yield* this.codexCard(record, op, run);
        continue;
      }
      if ("writeFile" in op) {
        // What the model's own Write tool would leave on disk, inside the chat's project only.
        const target = resolve(s.projectPath ?? "", op.writeFile.path);
        if (!s.projectPath || !canonical(dirname(target)).startsWith(canonical(s.projectPath))) throw new Error(`writeFile outside the project: ${target}`);
        writeFileSync(target, op.writeFile.text);
        record.text = "written";
        record.done = true;
        yield emit({ type: "tool_use", tool: "Write", input: { file_path: target }, toolUseId } as ChatEvent);
        yield emit({ type: "tool_result", output: "written", toolUseId } as ChatEvent);
        continue;
      }
      if ("session" in op) {
        yield* this.sessionTool(record, op, toolUseId, opts, run, emit);
        continue;
      }
      const args = op.args ?? {};
      yield emit((this.id === "codex"
        ? { type: "tool_use", tool: `${CODEX_ASSISTANT_MCP_SERVER}:${op.mcp}`, input: { server: CODEX_ASSISTANT_MCP_SERVER, tool: op.mcp, arguments: args }, toolUseId }
        : { type: "tool_use", tool: `${CLAUDE_ASSISTANT_MCP_PREFIX}${op.mcp}`, input: args, toolUseId }) as ChatEvent);
      if (!access) {
        record.text = "no assistant tools";
        record.done = true;
        yield emit({ type: "tool_result", output: "No such tool available: the turn was not given the Assistant's tools", isError: true, toolUseId } as ChatEvent);
        continue;
      }
      if (op.wait) await new Promise((r) => setTimeout(r, op.wait));
      const started = Date.now();
      try {
        const response = await fetch(access.url, {
          method: "POST",
          headers: { "Content-Type": "application/json", Authorization: `Bearer ${access.token}` },
          body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: op.mcp, arguments: args } }),
          signal: run.abort.signal,
        });
        record.status = response.status;
        const body = await response.json().catch(() => null) as { result?: { content?: Array<Record<string, unknown>>; isError?: boolean } } | null;
        const content = body?.result?.content ?? [];
        record.isError = body?.result?.isError === true;
        record.text = content.filter((b) => b.type === "text").map((b) => String(b.text)).join("\n");
      } catch (e) {
        record.isError = true;
        record.text = `call failed: ${(e as Error).message}`;
      }
      record.ms = Date.now() - started;
      record.done = true;
      yield emit({ type: "tool_result", output: stringifyToolResultContent([{ type: "text", text: record.text ?? "" }]), isError: record.isError, toolUseId } as ChatEvent);
    }
    // Stopped: like a CLI whose query was aborted, the stream simply ends — no closing words, no `done`.
    if (run.abort.signal.aborted) {
      s.messages.push({ id: crypto.randomUUID(), role: "assistant", content: events.filter((e) => e.type === "text").map((e) => (e as { content: string }).content).join("\n\n"), events, timestamp: now() } as ChatMessage);
      saveState();
      return;
    }
    // An error is the turn's last word: nothing the model says follows it.
    const text = endedOnError ? "" : script.reply ?? `Turn "${script.label}" done.`;
    if (text) yield emit({ type: "text", content: text });
    s.messages.push({ id: crypto.randomUUID(), role: "assistant", content: events.filter((e) => e.type === "text").map((e) => (e as { content: string }).content).join("\n\n"), events, timestamp: now() } as ChatMessage);
    saveState();
    if (s.projectPath) this.writeTranscript(s, "assistant", text || "(error)");
    yield { type: "done", sessionId };
  }

  /** A provider-side tool, decided the way the Claude provider's PreToolUse hook decides it. */
  private async *builtin(
    record: CallRecord, op: Extract<ScriptOp, { builtin: string }>, toolUseId: string, run: LiveRun,
    s: StoredSession, opts: SendOpts | undefined, emit: (ev: ChatEvent) => ChatEvent,
  ): AsyncIterable<ChatEvent> {
    yield emit({ type: "tool_use", tool: op.builtin, input: op.input, toolUseId } as ChatEvent);
    // A question is always put to the user, whatever the mode: it is the user's answer it needs.
    const decision = op.builtin === "AskUserQuestion" ? "ask" : opts?.assistantSession
      ? assistantToolDecision(op.builtin, op.input, { cwd: s.projectPath, projectRoots: configService.get("projects").map((p) => p.path) })
      : opts?.permissionMode === "bypassPermissions" || op.builtin === "Read" ? "allow" : "ask";
    record.decision = decision;
    let approved = decision === "allow";
    if (decision === "ask") {
      const requestId = crypto.randomUUID();
      run.cards.add(requestId);
      const answer = new Promise<{ approved: boolean; data?: unknown }>((settle) => pendingApprovals.set(requestId, settle));
      yield { type: "approval_request", requestId, tool: op.builtin, input: op.input } as ChatEvent;
      const got = await answer;
      approved = got.approved;
      run.cards.delete(requestId);
      record.approved = approved;
      if (got.data !== undefined) record.answer = got.data;
    }
    record.isError = !approved;
    record.text = approved ? `${op.builtin} ran` : "User denied tool execution";
    record.done = true;
    yield emit({ type: "tool_result", output: record.text, isError: !approved, toolUseId } as ChatEvent);
  }

  /**
   * A shell call running this PPM's CLI. Claude's card is its Bash tool's, decided by the Assistant
   * policy as a builtin is; Codex's is a command approval (`command`, `reason`), which an escalated
   * command always asks for. Approved, the line really runs with the provider's environment.
   */
  private async *shell(
    record: CallRecord, op: Extract<ScriptOp, { shell: unknown }>, toolUseId: string, run: LiveRun,
    s: StoredSession, opts: SendOpts | undefined, emit: (ev: ChatEvent) => ChatEvent,
  ): AsyncIterable<ChatEvent> {
    const line = shellOp.ppmCommandLine(op.shell.args);
    const input = this.id === "codex"
      ? { command: line, reason: "Run ppm against this PPM (escalated out of the sandbox)" }
      : { command: line, description: `ppm ${op.shell.args.join(" ")}` };
    yield emit({ type: "tool_use", tool: "Bash", input, toolUseId } as ChatEvent);
    const decision = this.id === "codex" ? "ask" : opts?.assistantSession
      ? assistantToolDecision("Bash", input, { cwd: s.projectPath, projectRoots: configService.get("projects").map((p) => p.path) })
      : "ask";
    record.decision = decision;
    let approved = decision === "allow";
    if (decision === "ask") {
      const requestId = crypto.randomUUID();
      run.cards.add(requestId);
      const answer = new Promise<{ approved: boolean; data?: unknown }>((settle) => pendingApprovals.set(requestId, settle));
      yield { type: "approval_request", requestId, tool: "Bash", input } as ChatEvent;
      approved = (await answer).approved;
      run.cards.delete(requestId);
      record.approved = approved;
    }
    if (!approved) {
      record.isError = true;
      record.text = "User denied tool execution";
      record.done = true;
      yield emit({ type: "tool_result", output: record.text, isError: true, toolUseId } as ChatEvent);
      return;
    }
    const env = shellOp.providerShellEnv(this.id, opts?.assistantSession === true);
    const ran = await shellOp.runShellLine(line, env, s.projectPath && existsSync(s.projectPath) ? s.projectPath : process.cwd());
    record.shell = { line: ran.line, code: ran.code, stdout: ran.stdout, stderr: ran.stderr, envKeys: Object.keys(env).sort() };
    record.isError = ran.code !== 0;
    record.text = `${ran.stdout}${ran.stderr}`;
    record.done = true;
    yield emit({ type: "tool_result", output: record.text, isError: record.isError, toolUseId } as ChatEvent);
  }

  /** One of PPM's session tools (`ppm-sessions`), called the way the CLIs call it, with the turn's own token. */
  private async *sessionTool(
    record: CallRecord, op: Extract<ScriptOp, { session: string }>, toolUseId: string, opts: SendOpts | undefined,
    run: LiveRun, emit: (ev: ChatEvent) => ChatEvent,
  ): AsyncIterable<ChatEvent> {
    const args = op.args ?? {};
    yield emit((this.id === "codex"
      ? { type: "tool_use", tool: `${CODEX_SESSION_COLLAB_MCP_SERVER}:${op.session}`, input: { server: CODEX_SESSION_COLLAB_MCP_SERVER, tool: op.session, arguments: args }, toolUseId }
      : { type: "tool_use", tool: `mcp__${CLAUDE_SESSION_COLLAB_MCP_SERVER}__${op.session}`, input: args, toolUseId }) as ChatEvent);
    const access = opts?.sessionCollabMcp;
    const started = Date.now();
    if (!access) {
      record.isError = true;
      record.text = "No such tool available: the turn was not given the session tools";
    } else {
      try {
        const response = await fetch(access.url, {
          method: "POST",
          headers: { "Content-Type": "application/json", Authorization: `Bearer ${access.token}` },
          body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: op.session, arguments: args } }),
          signal: run.abort.signal,
        });
        record.status = response.status;
        const body = await response.json().catch(() => null) as { result?: { content?: Array<Record<string, unknown>>; isError?: boolean } } | null;
        record.isError = body?.result?.isError === true;
        record.text = (body?.result?.content ?? []).filter((b) => b.type === "text").map((b) => String(b.text)).join("\n");
      } catch (e) {
        record.isError = true;
        record.text = `call failed: ${(e as Error).message}`;
      }
    }
    record.ms = Date.now() - started;
    record.done = true;
    yield emit({ type: "tool_result", output: stringifyToolResultContent([{ type: "text", text: record.text ?? "" }]), isError: record.isError, toolUseId } as ChatEvent);
  }

  /**
   * A card shaped as the Codex provider sends it (`codex-provider.ts` `handleServerRequest`): a
   * patch approval carries the files and a reason, never the diff; `item/tool/requestUserInput`
   * carries its questions normalized, each with Codex's own id, and is answered by id.
   */
  private async *codexCard(
    record: CallRecord, op: Extract<ScriptOp, { codexPatch: unknown } | { codexQuestion: unknown }>, run: LiveRun,
  ): AsyncIterable<ChatEvent> {
    const requestId = crypto.randomUUID();
    run.cards.add(requestId);
    const answer = new Promise<{ approved: boolean; data?: unknown }>((settle) => pendingApprovals.set(requestId, settle));
    record.decision = "ask";
    if ("codexPatch" in op) {
      yield { type: "approval_request", requestId, tool: "Edit", input: { files: op.codexPatch.files, ...(op.codexPatch.reason ? { reason: op.codexPatch.reason } : {}) } } as ChatEvent;
    } else {
      const questions = normalizeCodexQuestions({ questions: op.codexQuestion.questions });
      yield { type: "approval_request", requestId, tool: "AskUserQuestion", input: { questions }, questions } as ChatEvent;
    }
    const got = await answer;
    run.cards.delete(requestId);
    record.approved = got.approved;
    if (got.data !== undefined) record.answer = got.data;
    record.isError = !got.approved;
    record.text = got.approved ? "answered" : "declined";
    record.done = true;
  }

  /**
   * Where each CLI keeps a session's transcript, which PPM's ownership checks look for: Claude's
   * `<home>/.claude/projects/<slug>/<id>.jsonl`, Codex's rollout under `<home>/.codex/sessions`
   * whose `session_meta` names the thread and its cwd.
   */
  private writeTranscript(s: StoredSession, role: "user" | "assistant", content: string): void {
    const timestamp = new Date().toISOString();
    if (this.id === "codex") {
      const file = (this.rollouts ??= new Map()).get(s.id) ?? (() => {
        const day = timestamp.slice(0, 10).split("-");
        const dir = join(homedir(), ".codex", "sessions", ...day);
        mkdirSync(dir, { recursive: true });
        const path = join(dir, `rollout-${timestamp.replace(/[:.]/g, "-")}-${s.id}.jsonl`);
        appendFileSync(path, `${JSON.stringify({ timestamp, type: "session_meta", payload: { id: s.id, cwd: s.projectPath, timestamp, cli_version: "0.157.0" } })}\n`);
        this.rollouts!.set(s.id, path);
        return path;
      })();
      const payload = role === "user" ? { type: "user_message", message: content } : { type: "agent_message", message: content };
      appendFileSync(file, `${JSON.stringify({ timestamp, type: "event_msg", payload })}\n`);
      return;
    }
    const dir = join(homedir(), ".claude", "projects", claudeSlug(s.projectPath!));
    mkdirSync(dir, { recursive: true });
    appendFileSync(join(dir, `${s.id}.jsonl`), `${JSON.stringify({
      type: role, sessionId: s.id, uuid: crypto.randomUUID(), timestamp, cwd: s.projectPath,
      message: { role, content: role === "user" ? content : [{ type: "text", text: content }] },
    })}\n`);
  }
  private rollouts?: Map<string, string>;
}

const { providerRegistry } = await import("../../../src/providers/registry");
const claude = new ScriptedProvider("claude", "Claude");
const codex = new ScriptedProvider("codex", "Codex");
if (managerLoop) claude.completeOnce = (input) => managerLoop.completeOnce(input);
const providers = [claude, codex];
for (const p of providers) providerRegistry.register(p as never);
// Keep the imported production provider instances unreachable, including aggregate routes.
providerRegistry.get = ((id: string) => providers.find((p) => p.id === id)) as typeof providerRegistry.get;
providerRegistry.list = () => providers.map((p) => ({ id: p.id, name: p.name }));
providerRegistry.listAll = providerRegistry.list;
providerRegistry.getDefault = (() => claude) as typeof providerRegistry.getDefault;

const { app } = await import("../../../src/server/index");
const { chatSocketData, chatWebSocket } = await import("../../../src/server/ws/chat");
const { globalSocketData, globalWebSocket } = await import("../../../src/server/ws/global");
const { terminalWebSocket } = await import("../../../src/server/ws/terminal");

const json = (body: unknown, status = 200) => Response.json(body, { status });
/** How the cards `/__assistant-test/collab-card` raised ended, by request id. */
const collabCardOutcomes = new Map<string, unknown>();

async function testRoute(req: Request, path: string): Promise<Response> {
  if (path === "/__assistant-test/calls") return json({ calls, turns: turnsSeen, pendingProviderApprovals: pendingApprovals.size });
  if (path === "/__assistant-test/script" && req.method === "POST") {
    const body = await req.json() as { sessionId?: string; label?: unknown; ops?: unknown; match?: unknown; reply?: unknown };
    if (typeof body.label !== "string" || !Array.isArray(body.ops)) return json({ error: "label and ops required" }, 400);
    const reply = typeof body.reply === "string" ? { reply: body.reply } : {};
    if (typeof body.match === "string" && body.match) {
      matchScripts.push({ label: body.label, ops: body.ops as ScriptOp[], match: body.match, ...(body.sessionId ? { sessionId: body.sessionId } : {}), ...reply });
      return json({ ok: true });
    }
    const key = body.sessionId ?? "*";
    scripts.set(key, [...(scripts.get(key) ?? []), { label: body.label, ops: body.ops as ScriptOp[], ...reply }]);
    return json({ ok: true });
  }
  if (tasksFixture && path.startsWith("/__assistant-test/tasks/")) {
    return (await tasksFixture.route(req, path.slice("/__assistant-test/tasks/".length))) ?? json({ error: "unknown test route" }, 404);
  }
  if (managerLoop && path.startsWith("/__assistant-test/")) {
    const answered = await managerLoop.route(req, path.slice("/__assistant-test/".length));
    if (answered) return answered;
  }
  if (restartNews && path.startsWith("/__assistant-test/rn/")) {
    return (await restartNews.route(req, path.slice("/__assistant-test/rn/".length))) ?? json({ error: "unknown test route" }, 404);
  }
  if (telegram && path.startsWith("/__assistant-test/tg/")) {
    return (await telegram.route(req, path.slice("/__assistant-test/tg/".length))) ?? json({ error: "unknown test route" }, 404);
  }
  // Starts a turn in a project's chat as a message typed elsewhere would (the chat's script decides
  // what the turn does), and reads a chat's live state: what `chat_stop` acts on.
  if (path === "/__assistant-test/chat-send" && req.method === "POST") {
    const { sessionId, projectName, providerId, message } = await req.json() as { sessionId: string; projectName: string; providerId: string; message: string };
    const { chatControl } = await import("../../../src/services/chat-control/chat-control");
    const control = chatControl();
    if (!control) return json({ error: "no chat control" }, 500);
    return json({ result: await control.sendUserMessage(sessionId, message, { origin: "telegram", projectName, providerId }) });
  }
  if (path.startsWith("/__assistant-test/chat-live/")) {
    const { chatControl } = await import("../../../src/services/chat-control/chat-control");
    return json({ state: chatControl()?.liveState(decodeURIComponent(path.slice("/__assistant-test/chat-live/".length))) ?? null });
  }
  // A session tool's card raised in a chat through the real broker, with a wait short enough to see
  // it run out (the product's is an hour): the same card `create_session` raises, minus the AI.
  // POST answers its request id; GET `collab-card/<requestId>` answers how it ended, once it did.
  if (path === "/__assistant-test/collab-card" && req.method === "POST") {
    const { sessionId, waitMs, input } = await req.json() as { sessionId: string; waitMs: number; input: unknown };
    const { collabApprovalBroker } = await import("../../../src/services/session-collab/collab-approval-broker");
    const outcome = collabApprovalBroker.request(sessionId, input as never, undefined, waitMs);
    const requestId = collabApprovalBroker.pendingEvent(sessionId)?.requestId ?? null;
    if (requestId) void outcome.then((o) => collabCardOutcomes.set(requestId, o));
    else return json({ error: "the card was not shown", outcome: await outcome }, 409);
    return json({ requestId });
  }
  if (path.startsWith("/__assistant-test/collab-card/")) {
    return json({ outcome: collabCardOutcomes.get(path.slice("/__assistant-test/collab-card/".length)) ?? null });
  }
  // Shortens how long a card waits before it counts as overdue (the product's is 3 minutes); read
  // each time a card is shown, so only cards shown after it are affected.
  if (path === "/__assistant-test/approval-overdue" && req.method === "POST") {
    const { ms } = await req.json() as { ms: number | null };
    if (ms) process.env.PPM_APPROVAL_OVERDUE_MS = String(ms);
    else delete process.env.PPM_APPROVAL_OVERDUE_MS;
    return json({ ok: true });
  }
  // Shortens or restores the approval wait through the broker's own environment override; the
  // broker reads it each time it asks.
  if (path === "/__assistant-test/approval-timeout" && req.method === "POST") {
    const { ms } = await req.json() as { ms: number };
    process.env[APPROVAL_TIMEOUT_ENV] = String(ms);
    return json({ ok: true, effective: approvalTimeoutMs() });
  }
  // PPM's own tunnel settings (the public link's switch, a named tunnel), read or replaced whole:
  // the e2e restores a switch it turned off and plants a stand-in named-tunnel token whose
  // absence from every answer it then checks. Only this scratch database is written.
  if (path === "/__assistant-test/tunnel-config") {
    if (req.method === "POST") configService.set("tunnel", await req.json() as never);
    return json({ tunnel: configService.get("tunnel") ?? null });
  }
  // A restart, or the end of the run: the shells this process started go with it rather than
  // outliving it, then the process ends without any of its pending calls answering.
  if (path === "/__assistant-test/exit" && req.method === "POST") {
    const { terminalService } = await import("../../../src/services/terminal.service");
    for (const t of terminalService.list()) { try { terminalService.kill(t.id); } catch { /* already gone */ } }
    restartNews?.stop("exit route");
    setTimeout(() => process.exit(0), 50);
    return json({ ok: true });
  }
  return json({ error: "unknown test route" }, 404);
}

type SocketData =
  | { type: "health" }
  | ReturnType<typeof globalSocketData>
  | ReturnType<typeof chatSocketData>
  | { type: "terminal"; id: string; projectName: string; cwd?: string };
const server = Bun.serve<SocketData>({
  hostname: "127.0.0.1", port,
  fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname.startsWith("/__assistant-test/")) return testRoute(req, url.pathname);
    let data: SocketData | undefined;
    if (url.pathname === "/ws/health") data = { type: "health" };
    // As the server reads it, `clientId` included: a manager's `open_for_user` finds the tab by it.
    else if (url.pathname === "/ws/global") data = globalSocketData(url, null);
    else if (url.pathname.startsWith("/ws/project/")) {
      // As `src/server/index.ts` routes them.
      const parts = url.pathname.split("/");
      const projectName = decodeURIComponent(parts[3] ?? "");
      // The server's own reading of the query, `clientId` included: without it no socket is the chatting tab.
      if (parts[4] === "chat") data = chatSocketData(parts[5] ?? "", projectName, url.searchParams);
      else if (parts[4] === "terminal") data = { type: "terminal", id: parts[5] ?? "", projectName, cwd: url.searchParams.get("cwd") ?? undefined };
    }
    if (data) return instance.upgrade(req, { data }) ? undefined : new Response("Upgrade failed", { status: 400 });
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    // The Assistant's own bot settings are what the Telegram e2e drives (its Bot API is the fake).
    const assistantBot = telegram !== null && /^\/api\/settings\/clawbot(?:\/|$)/.test(url.pathname);
    // What the Port Forwarding panel reads, so it can show a forward the Assistant started. Reads
    // only: starting or stopping anything from the browser stays refused.
    const tunnelRead = req.method === "GET" && /^\/api\/(?:tunnels(?:\/transports)?|tunnel(?:\/named\/status)?)$/.test(url.pathname);
    if ((!tunnelRead && /^\/api\/(?:accounts|tunnels?|preview|upgrade|codex-accounts|proxy|mcp|remote-desktop)(?:\/|$)/.test(url.pathname)) ||
        (!assistantBot && /^\/api\/settings\/(?:telegram|clawbot|ppmbot)/.test(url.pathname))) return new Response("Disabled in fixture", { status: 403 });
    if (!url.pathname.startsWith("/api/")) {
      const webDir = process.env.PPM_ASSISTANT_WEB_DIR;
      if (!webDir) throw new Error("PPM_ASSISTANT_WEB_DIR required");
      const relative = decodeURIComponent(url.pathname).replace(/^\/+/, "");
      if (relative.includes("..")) return new Response("Invalid path", { status: 400 });
      const file = Bun.file(resolve(webDir, relative || "index.html"));
      return file.exists().then((found) => new Response(found ? file : Bun.file(resolve(webDir, "index.html"))));
    }
    return app.fetch(req, instance);
  },
  websocket: {
    idleTimeout: 960,
    open(ws) {
      if (ws.data.type === "chat") chatWebSocket.open(ws as never);
      else if (ws.data.type === "global") globalWebSocket.open(ws as never);
      else if (ws.data.type === "terminal") terminalWebSocket.open(ws as never);
    },
    message(ws, message) {
      if (ws.data.type === "chat") void chatWebSocket.message(ws as never, message as string);
      else if (ws.data.type === "global") globalWebSocket.message(ws as never, message as string);
      else if (ws.data.type === "terminal") void terminalWebSocket.message(ws as never, message as never);
      else ws.send("pong");
    },
    close(ws) {
      if (ws.data.type === "chat") chatWebSocket.close(ws as never);
      else if (ws.data.type === "global") globalWebSocket.close(ws as never);
      else if (ws.data.type === "terminal") terminalWebSocket.close(ws as never);
    },
  },
});
// What `src/server/index.ts` records once it listens: the Assistant's tool URL is built from it.
setServerListenAddress(server.port ?? port, "127.0.0.1");
// The same hub startup the server runs: watches, and the Telegram bridge when a test switched it
// on and gave it a bot (pointed at a fake Bot API through PPM_TELEGRAM_API_BASE).
const { startAssistantHub } = await import("../../../src/services/assistant-hub/assistant-hub-startup");
await startAssistantHub(telegram ? { bridge: telegram.bridge } : {});
// A clean stop is recorded first, as the server's graceful shutdown does.
function shutdown(trigger: string) { restartNews?.stop(trigger); server.stop(true); process.exit(0); }
process.on("SIGINT", () => shutdown("SIGINT"));
process.on("SIGTERM", () => shutdown("SIGTERM"));
console.log(`Assistant fixture ready at http://127.0.0.1:${server.port}${resuming ? " (resumed)" : ""}; scripted providers only.`);
