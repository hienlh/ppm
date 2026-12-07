/**
 * Served-production fixture for the next-message suggestions e2e
 * (tests/e2e/next-message-suggestions-e2e.mjs). One fresh, isolated install: an empty PPM_HOME,
 * one project (alpha, PPM_SUGGEST_PROJECT_DIR), the scratch Vite bundle named by
 * PPM_SUGGEST_WEB_DIR, and the PPM Assistant's Telegram bridge pointed at the fake Bot API the
 * driver started (`assistant-telegram-fixture-setup.ts`, the same setup the Assistant e2e uses).
 *
 * Three providers, all scripted:
 *   - `scripted-chat` answers every chat turn (PPM screens and the Assistant on Telegram) and
 *     records each message it is sent;
 *   - `scripted-suggest` is the suggestion target (`ai.next_message_suggestions.provider`): its
 *     `completeOnce` answers `<next>run the tests</next>` and records every call;
 *   - `claude` is a guard in place of the real Claude provider. Nothing here should reach it; a
 *     call is recorded, logged as an error and thrown, and the driver fails the run on any.
 * The production provider instances are unreachable through the registry.
 *
 * Test routes under `/__suggest-test/`: `state` (turns, one-shot calls, guard calls, suggestion
 * news), `skip?session=` (the service's last reason for no suggestion), `live?session=` (the chat's
 * live state), `schedule` (a turn started by the server with origin `schedule`), `tg/<route>`
 * (the Telegram setup's own routes).
 */
import { existsSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { resolve } from "node:path";

const canonical = (path: string) => realpathSync(path).replace(/\\/g, "/").toLowerCase();
const ppmHome = process.env.PPM_HOME, sandboxHome = process.env.HOME;
const profile = process.env.USERPROFILE, realHomePath = process.env.PPM_HTML_TEST_REAL_HOME;
if (!ppmHome || !sandboxHome || !profile || !realHomePath) throw new Error("Fixture requires isolated PPM_HOME, HOME, USERPROFILE and the parent's real home.");
const realHome = canonical(realHomePath), privateHome = canonical(sandboxHome), privatePpm = canonical(ppmHome);
if (privateHome === realHome || canonical(profile) !== privateHome || privatePpm === realHome ||
    privatePpm === `${realHome}/.ppm` || privatePpm.startsWith(`${realHome}/.ppm/`) || canonical(homedir()) !== privateHome) {
  throw new Error("Refusing the production home or PPM directory");
}
if (existsSync(resolve(ppmHome, "ppm.db"))) throw new Error("Fixture requires an empty PPM_HOME");
if (process.argv.includes("__serve__") || process.env.PPM_ALLOW_PROD_DB) throw new Error("Production flags are forbidden");
const port = Number(process.env.PPM_HTML_TEST_PORT);
if (!Number.isInteger(port) || port < 1024 || port > 65535 || [8080, 8081].includes(port)) throw new Error("Invalid fixture port");
const webDir = process.env.PPM_SUGGEST_WEB_DIR;
const projectDir = process.env.PPM_SUGGEST_PROJECT_DIR;
if (!webDir || !existsSync(resolve(webDir, "index.html"))) throw new Error("PPM_SUGGEST_WEB_DIR must hold a web build");
if (!projectDir || !existsSync(projectDir)) throw new Error("PPM_SUGGEST_PROJECT_DIR required");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");
process.env.SHELL = process.platform === "win32" ? "cmd.exe" : "/bin/bash";

const CHAT_PROVIDER = "scripted-chat";
const SUGGEST_PROVIDER = "scripted-suggest";
const SUGGEST_MODEL = "mock-small";
/** What the scripted one-shot answers; the filter takes the text out of the tag. */
const SUGGESTION_ANSWER = "<next>run the tests</next>";
/** What each chat turn answers. Plain prose, so the context buffer keeps it. */
const CHAT_REPLY = "Done. The parser now accepts trailing commas, and the two fixtures that used them pass.";
/** List price the scripted one-shot reports per call, so Settings shows a spend above $0.00. */
const ONE_SHOT_COST_USD = 0.01;

// Import services only after validating environment isolation.
const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("projects", [{ name: "alpha", path: projectDir }] as never);
configService.set("ai", {
  default_provider: CHAT_PROVIDER, new_chat_provider_mode: "default", share_provider_context: false, tab_tools: false,
  // Free memory on the host must not decide whether a suggestion starts, nor raise a warning.
  memory_block_free_gb: 0, memory_warn_free_gb: 0,
  providers: {
    [CHAT_PROVIDER]: { type: "mock", permission_mode: "bypassPermissions" },
    [SUGGEST_PROVIDER]: { type: "mock" },
  },
} as never);
configService.set("assistant", { ...configService.get("assistant"), default_provider: CHAT_PROVIDER } as never);

// Every other introduced feature is answered "off"; this feature's own question is answered "on"
// here, as a user who turned it on from the tour, and then given the scripted target.
const { FEATURE_INTROS } = await import("../../../src/shared/feature-intros");
const suggestIntro = FEATURE_INTROS.find((i) => i.setting === "next_message_suggestions");
if (!suggestIntro) throw new Error("The next-message suggestions introduction is not in FEATURE_INTROS");
process.env.PPM_FIXTURE_LEAVE_INTROS = [process.env.PPM_FIXTURE_LEAVE_INTROS, suggestIntro.id].filter(Boolean).join(",");
// Loaded whole before the answers: answering the card desk starts an un-awaited import of the
// bridge, and importing it again while that one is still evaluating handed back uninitialised
// bindings under Bun 1.3.13 ("Cannot access 'assistantTelegramBridge' before initialization").
await import("../../../src/services/assistant-telegram/assistant-telegram.service");
await (await import("./answer-feature-intros")).answerFeatureIntrosAtStartup("off");
const { answerFeatureIntro } = await import("../../../src/services/feature-intros.service");
const answered = answerFeatureIntro(suggestIntro.id, "on");
if (!answered.ok) throw new Error(`Could not answer the suggestions introduction: ${JSON.stringify(answered)}`);
configService.set("ai", {
  ...configService.get("ai"),
  next_message_suggestions: {
    enabled: true, provider: SUGGEST_PROVIDER, model: SUGGEST_MODEL, claude_native: false,
    context_turns: 3, context_chars: 6000, daily_budget_usd: 0.5, telegram: true,
  },
} as never);
{
  const s = (configService.get("ai") as { next_message_suggestions?: { enabled?: boolean; provider?: string } }).next_message_suggestions;
  if (s?.enabled !== true || s.provider !== SUGGEST_PROVIDER) throw new Error(`Suggestion settings did not stick: ${JSON.stringify(s)}`);
}

// Telegram: the Assistant's bot against the fake Bot API, chats already connected.
const { setupFakeTelegram } = await import("./assistant-telegram-fixture-setup");
const telegram = await setupFakeTelegram({ resuming: false });

// ── Scripted providers ─────────────────────────────────────────────────────────────────────
const { MockProvider } = await import("../../../src/providers/mock-provider");
const { SUGGESTION_SYSTEM_PROMPT } = await import("../../../src/services/next-message-suggestions/suggestion-prompt");
const { providerRegistry } = await import("../../../src/providers/registry");
type ChatMessage = import("../../../src/providers/provider.interface").ChatMessage;
type SendOpts = import("../../../src/providers/provider.interface").SendMessageOpts;
type ChatEvent = import("../../../src/providers/provider.interface").ChatEvent;
type OneShotInput = import("../../../src/types/chat").OneShotInput;
type OneShotResult = import("../../../src/types/chat").OneShotResult;
type ModelOption = import("../../../src/types/chat").ModelOption;

const turns: Array<{ providerId: string; sessionId: string; message: string; at: number }> = [];
const oneShots: Array<{ providerId: string; model: string; effort?: string; noThinking?: boolean; promptChars: number; prompt: string; at: number }> = [];
/** Calls that should never happen: anything on the Claude guard, a one-shot on the chat provider. */
const unexpected: Array<{ where: string; detail: string; at: number }> = [];
const news: Array<{ kind: "suggested" | "cleared"; sessionId: string; id: string; turnId?: string; text?: string; at: number }> = [];

function unexpectedCall(where: string, detail: string): Error {
  unexpected.push({ where, detail, at: Date.now() });
  console.error(`[next-message-suggestions fixture] UNEXPECTED CALL ${where}: ${detail}`);
  return new Error(`The e2e fixture refuses ${where}: no real or unscripted model may be reached`);
}

/** The chat every PPM screen and the Assistant talk to: one fixed answer per turn, recorded. */
class ScriptedChatProvider extends MockProvider {
  override id = CHAT_PROVIDER;
  override name = "Scripted chat";
  // The Assistant (and so its Telegram bridge) only takes a provider that declares these two.
  supportsAssistantSessions = true;
  supportsSharedContext = true;
  private history = new Map<string, ChatMessage[]>();

  override async *sendMessage(sessionId: string, message: string, _opts?: SendOpts): AsyncIterable<ChatEvent> {
    turns.push({ providerId: this.id, sessionId, message, at: Date.now() });
    const history = this.history.get(sessionId) ?? [];
    history.push({ id: crypto.randomUUID(), role: "user", content: message, timestamp: new Date().toISOString() });
    // A moment of "thinking", so a page sees the turn run before it ends.
    await Bun.sleep(150);
    yield { type: "text", content: CHAT_REPLY };
    history.push({ id: crypto.randomUUID(), role: "assistant", content: CHAT_REPLY, timestamp: new Date().toISOString() });
    this.history.set(sessionId, history);
    yield { type: "done", sessionId };
  }

  override async getMessages(sessionId: string): Promise<ChatMessage[]> {
    return this.history.get(sessionId) ?? [];
  }

  /** The suggestion service falls back to the chat's own provider only if the target fails: it must not. */
  override async completeOnce(input: { prompt: string }): Promise<{ text: string; costUsd: number; inputTokens: number; outputTokens: number }> {
    throw unexpectedCall(`${this.id}.completeOnce`, input.prompt.slice(0, 120));
  }
}

/** The suggestion target: records every one-shot and answers one fixed suggestion. */
class ScriptedSuggestProvider extends MockProvider {
  override id = SUGGEST_PROVIDER;
  override name = "Scripted suggestions";

  override async completeOnce(input: OneShotInput): Promise<OneShotResult & { costUsd: number }> {
    oneShots.push({
      providerId: this.id, model: input.model, effort: input.effort, noThinking: input.noThinking,
      promptChars: input.prompt.length, prompt: input.prompt.slice(0, 4000), at: Date.now(),
    });
    await Bun.sleep(80);
    if (input.signal?.aborted) throw new Error("aborted");
    return { text: SUGGESTION_ANSWER, inputTokens: 1450, outputTokens: 8, costUsd: ONE_SHOT_COST_USD };
  }

  async listModels(): Promise<ModelOption[]> {
    return [{ value: SUGGEST_MODEL, label: "Mock small", isDefault: true }];
  }

  override async *sendMessage(sessionId: string): AsyncIterable<ChatEvent> {
    throw unexpectedCall(`${this.id}.sendMessage`, sessionId);
  }
}

/** Stands where the real Claude provider was: present (code asks for "claude" by name), never usable. */
class ClaudeGuardProvider extends MockProvider {
  override id = "claude";
  override name = "Claude (refused in this e2e)";

  override async completeOnce(input: { prompt: string; systemPrompt?: string }): Promise<{ text: string; costUsd: number; inputTokens: number; outputTokens: number }> {
    // Every call is refused. Only a suggestion reaching Claude fails the run: other PPM features
    // ask Claude on their own (the Logs window sorts the day's errors when the app opens), and
    // that is not what this suite tests.
    if (input.systemPrompt === SUGGESTION_SYSTEM_PROMPT) throw unexpectedCall("claude.completeOnce", input.prompt.slice(0, 120));
    console.log(`[fixture] refused a non-suggestion Claude one-shot: ${input.prompt.slice(0, 60).replace(/\s+/g, " ")}`);
    throw new Error("Claude is not available in this e2e");
  }

  override async *sendMessage(sessionId: string): AsyncIterable<ChatEvent> {
    throw unexpectedCall("claude.sendMessage", sessionId);
  }
}

const chatProvider = new ScriptedChatProvider();
const suggestProvider = new ScriptedSuggestProvider();
const claudeGuard = new ClaudeGuardProvider();
const reachable = [chatProvider, suggestProvider, claudeGuard];
for (const p of reachable) providerRegistry.register(p as never);
// Keep the imported production provider instances unreachable, including aggregate routes. The
// guard is reachable by id (code asks for "claude" by name) but is offered nowhere as a choice.
providerRegistry.get = ((id: string) => reachable.find((p) => p.id === id)) as typeof providerRegistry.get;
providerRegistry.list = () => [chatProvider, suggestProvider].map((p) => ({ id: p.id, name: p.name }));
providerRegistry.listAll = () => reachable.map((p) => ({ id: p.id, name: p.name }));
providerRegistry.getDefault = (() => chatProvider) as typeof providerRegistry.getDefault;

const { app } = await import("../../../src/server/index");
const { chatSocketData, chatWebSocket } = await import("../../../src/server/ws/chat");
const { globalWebSocket } = await import("../../../src/server/ws/global");
const { setServerListenAddress } = await import("../../../src/services/server-listen-address");
const { chatControl } = await import("../../../src/services/chat-control/chat-control");
const { nextMessageSuggestions } = await import("../../../src/services/next-message-suggestions/next-message-suggestions-runtime");

// `chat.ts` starts the service when it loads; every suggestion it offers or withdraws is kept here.
const service = nextMessageSuggestions();
if (!service) throw new Error("The next-message suggestion service did not start with the chat socket layer");
service.onNews((n) => {
  if (n.kind === "suggested") {
    news.push({ kind: "suggested", sessionId: n.suggestion.sessionId, id: n.suggestion.id, ...(n.suggestion.turnId ? { turnId: n.suggestion.turnId } : {}), text: n.suggestion.text, at: Date.now() });
  } else {
    news.push({ kind: "cleared", sessionId: n.sessionId, id: n.id, at: Date.now() });
  }
});

const json = (body: unknown, status = 200) => Response.json(body, { status });

let scheduleRuns = 0;
async function testRoute(req: Request, path: string, url: URL): Promise<Response> {
  if (path === "/state") return json({ turns, oneShots, unexpected, news });
  if (path === "/skip") {
    const id = url.searchParams.get("session") ?? "";
    return json({ reason: service!.lastSkip.get(id) ?? null, current: service!.current(id) });
  }
  if (path === "/live") return json({ live: chatControl()?.liveState(url.searchParams.get("session") ?? "") ?? null });
  // A turn the server starts on its own: a session schedule sending its prompt into the chat.
  if (path === "/schedule" && req.method === "POST") {
    const body = await req.json().catch(() => ({})) as { sessionId?: unknown; text?: unknown };
    if (typeof body.sessionId !== "string" || typeof body.text !== "string") return json({ error: "sessionId and text required" }, 400);
    const control = chatControl();
    if (!control) return json({ error: "chat control is not running" }, 500);
    const now = new Date().toISOString();
    scheduleRuns += 1;
    const result = await control.sendUserMessage(body.sessionId, body.text, {
      origin: "schedule", projectName: "alpha", providerId: CHAT_PROVIDER,
      scheduleRun: {
        version: 1, scheduleId: 9000 + scheduleRuns, name: "E2E nightly check", cron: "0 9 * * *", timezone: null,
        scheduledFor: now, firedAt: now, catchUp: false, coalesced: false,
      },
    });
    return json({ result }, result.ok ? 200 : 409);
  }
  if (path.startsWith("/tg/")) {
    const answer = await telegram.route(req, path.slice("/tg/".length));
    return answer ?? json({ error: `unknown telegram route ${path}` }, 404);
  }
  return json({ error: `unknown test route ${path}` }, 404);
}

type SocketData = { type: "health" | "global" } | ReturnType<typeof chatSocketData>;
const server = Bun.serve<SocketData>({
  hostname: "127.0.0.1", port,
  fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname.startsWith("/__suggest-test/")) return testRoute(req, url.pathname.slice("/__suggest-test".length), url);
    let data: SocketData | undefined;
    if (url.pathname === "/ws/health") data = { type: "health" };
    else if (url.pathname === "/ws/global") data = { type: "global" };
    else if (url.pathname.startsWith("/ws/project/")) {
      const parts = url.pathname.split("/");
      if (parts[4] === "chat") data = chatSocketData(parts[5] ?? "", decodeURIComponent(parts[3] ?? ""), url.searchParams);
    }
    if (data) return instance.upgrade(req, { data }) ? undefined : new Response("Upgrade failed", { status: 400 });
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    if (/^\/api\/(?:accounts|tunnels?|preview|upgrade|codex-accounts|proxy|mcp|remote-desktop)(?:\/|$)/.test(url.pathname)) {
      return new Response("Disabled in fixture", { status: 403 });
    }
    if (!url.pathname.startsWith("/api/")) {
      const relative = decodeURIComponent(url.pathname).replace(/^\/+/, "");
      if (relative.includes("..")) return new Response("Invalid path", { status: 400 });
      const file = Bun.file(resolve(webDir, relative || "index.html"));
      return file.exists().then((found) => new Response(found ? file : Bun.file(resolve(webDir, "index.html"))));
    }
    return app.fetch(req, instance);
  },
  websocket: {
    idleTimeout: 960, sendPong: true,
    open(ws) {
      if (ws.data.type === "chat") chatWebSocket.open(ws as never);
      else if (ws.data.type === "global") globalWebSocket.open(ws as never);
    },
    message(ws, message) {
      if (ws.data.type === "chat") void chatWebSocket.message(ws as never, message as string);
      else if (ws.data.type === "global") globalWebSocket.message(ws as never, message as string);
      else ws.send("pong");
    },
    close(ws) {
      if (ws.data.type === "chat") chatWebSocket.close(ws as never);
      else if (ws.data.type === "global") globalWebSocket.close(ws as never);
    },
  },
});
// What `src/server/index.ts` records once it listens: the Assistant's tool URLs are built from it.
setServerListenAddress(server.port ?? port, "127.0.0.1");
// The server's own hub startup, which starts the Telegram bridge for this install's bot.
const { startAssistantHub } = await import("../../../src/services/assistant-hub/assistant-hub-startup");
await startAssistantHub({ bridge: telegram.bridge });
function shutdown() {
  server.stop(true);
  process.exit(0);
}
process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
console.log(`Next-message suggestions fixture ready at http://127.0.0.1:${server.port}; scripted providers only.`);
