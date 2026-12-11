/**
 * Isolated real-route server for `tests/e2e/mcp-sign-in-notice-e2e.mjs`. Never use __serve__.
 * Same isolation guards as chat-scroll-jump-server, one scripted provider, the real card service.
 * Nothing here reaches Anthropic, and no Claude CLI is started: the MCP status probe the sign-in
 * sweep asks is answered from a table the e2e sets.
 *
 * A message's words pick the turn:
 * - `call-vanta`       init reports vanta `needs-auth`, then the chat calls one of vanta's tools;
 * - `configured-only`  init reports vanta `needs-auth`, and the chat calls nothing of it;
 * - `call-linear-401`  a call to connected linear comes back 401; reconnecting it reports `needs-auth`;
 * - `call-github-401`  a call to connected github comes back 401; reconnecting it reports `connected`;
 * - `db-password`      PPM's own ppm-db answers "password authentication failed";
 * anything else answers in one line.
 *
 * Test routes (`/__mcp-test/…`):
 * - `POST seed-legacy?project=&n=`  sign-in cards as an older PPM filed them (approvals);
 * - `POST start-cards`               starts the Assistant's cards (closes those, starts the sweep);
 * - `POST probe?path=&servers=`      what a chat in `path` would see (`servers` = name:status,…);
 * - `POST sweep`                     runs the configuration sweep now;
 * - `GET  state`                     the turns run so far.
 */
import { existsSync, realpathSync } from "node:fs";
import { resolve } from "node:path";

const canonical = (path: string) => realpathSync(path).replace(/\\/g, "/").toLowerCase();
const ppmHome = process.env.PPM_HOME, sandboxHome = process.env.HOME;
const profile = process.env.USERPROFILE, realHomePath = process.env.PPM_HTML_TEST_REAL_HOME;
if (!ppmHome || !sandboxHome || !profile || !realHomePath) throw new Error("Fixture requires isolated PPM_HOME, HOME, USERPROFILE and the parent's real home.");
const realHome = canonical(realHomePath), privateHome = canonical(sandboxHome), privatePpm = canonical(ppmHome);
if (privateHome === realHome || canonical(profile) !== privateHome || privatePpm === realHome ||
    privatePpm === `${realHome}/.ppm` || privatePpm.startsWith(`${realHome}/.ppm/`)) {
  throw new Error("Refusing the production home or PPM directory");
}
if (existsSync(resolve(ppmHome, "ppm.db"))) throw new Error("Fixture requires an empty PPM_HOME");
if (process.argv.includes("__serve__") || process.env.PPM_ALLOW_PROD_DB) throw new Error("Production flags are forbidden");
const port = Number(process.env.PPM_HTML_TEST_PORT);
if (!Number.isInteger(port) || port < 1024 || port > 65535) throw new Error("Invalid fixture port");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");
process.env.SHELL = process.platform === "win32" ? "cmd.exe" : "/bin/bash";

const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("ai", {
  default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false,
  providers: { claude: { type: "mock", permission_mode: "bypassPermissions" } },
  // The container's memory is not the host's: the sweep's memory guard is off here.
  memory_block_free_gb: 0,
} as never);
await (await import("./answer-feature-intros")).answerFeatureIntrosAtStartup();

// No CLI is ever started to ask a project what it configures: the e2e says.
const probeAnswers = new Map<string, Array<{ name: string; status: string }>>();
const { mcpStatusProbe } = await import("../../../src/services/mcp-oauth/mcp-status-probe");
const canon = (p: string) => p.replace(/\\/g, "/").toLowerCase();
mcpStatusProbe.status = (async (cwd: string) => {
  const answer = probeAnswers.get(canon(cwd));
  if (!answer) throw new Error(`no probe answer for ${cwd}`);
  return answer;
}) as typeof mcpStatusProbe.status;

const { MockProvider } = await import("../../../src/providers/mock-provider");
type SendOpts = import("../../../src/providers/provider.interface").SendMessageOpts;
type ChatEvent = import("../../../src/providers/provider.interface").ChatEvent;
type ProviderMessage = import("../../../src/providers/provider.interface").ChatMessage;

const turns: { message: string; sessionId: string; ended?: number }[] = [];
const SERVERS = [
  { name: "vanta", status: "needs-auth" }, { name: "linear", status: "connected" },
  { name: "github", status: "connected" }, { name: "ppm-db", status: "connected" },
];
/** What a server reports once the chat's CLI reconnects it. */
const AFTER_RECONNECT: Record<string, string> = { linear: "needs-auth", github: "connected", "ppm-db": "connected" };
const reconnects: string[] = [];

class SignInScriptMock extends MockProvider {
  readonly history = new Map<string, ProviderMessage[]>();
  /** The Assistant's window draws its cards only for a provider that can run its chat. */
  override supportsAssistantSessions = true;
  constructor() {
    super();
    this.id = "claude";
    this.name = "Claude";
  }
  async reconnectMcpServer(_sessionId: string, serverName: string): Promise<string | null> {
    reconnects.push(serverName);
    return AFTER_RECONNECT[serverName] ?? null;
  }
  override async getMessages(sessionId: string): Promise<ProviderMessage[]> {
    return this.history.get(sessionId) ?? [];
  }
  override async *sendMessage(sessionId: string, message: string, _opts?: SendOpts): AsyncIterable<ChatEvent> {
    const turn: (typeof turns)[number] = { message, sessionId };
    turns.push(turn);
    const history = this.history.get(sessionId) ?? [];
    history.push({ id: crypto.randomUUID(), role: "user", content: message, timestamp: new Date().toISOString() });
    yield { type: "system", subtype: "init", mcpServers: SERVERS } as never;
    const events: ChatEvent[] = [];
    if (message.includes("call-vanta")) {
      const toolUseId = `toolu_${crypto.randomUUID().replace(/-/g, "").slice(0, 20)}`;
      events.push({ type: "tool_use", tool: "mcp__vanta__authenticate", input: {}, toolUseId } as ChatEvent);
      events.push({ type: "tool_result", output: "vanta needs authentication: open https://example.invalid/authorize to sign in.", toolUseId } as ChatEvent);
      events.push({ type: "text", content: "I could not reach Vanta: it is not signed in." } as ChatEvent);
    } else if (/call-linear-401|call-github-401|db-password/.test(message)) {
      const toolUseId = `toolu_${crypto.randomUUID().replace(/-/g, "").slice(0, 20)}`;
      const tool = message.includes("linear") ? "mcp__linear__get_issue" : message.includes("github") ? "mcp__github__get_repo" : "mcp__ppm-db__db_query";
      const output = message.includes("db-password") ? 'password authentication failed for user "app"' : "HTTP 401 Unauthorized";
      events.push({ type: "tool_use", tool, input: {}, toolUseId } as ChatEvent);
      events.push({ type: "tool_result", output, isError: true, toolUseId } as ChatEvent);
      events.push({ type: "text", content: "That call failed." } as ChatEvent);
    } else {
      events.push({ type: "text", content: `Answered "${message}" without any MCP server.` } as ChatEvent);
    }
    for (const ev of events) yield ev;
    const text = events.filter((e) => e.type === "text").map((e) => (e as { content: string }).content).join("");
    history.push({ id: crypto.randomUUID(), role: "assistant", content: text, events: events as never, timestamp: new Date().toISOString() });
    this.history.set(sessionId, history);
    turn.ended = Date.now();
    yield { type: "done", sessionId } as ChatEvent;
  }
}

const { providerRegistry } = await import("../../../src/providers/registry");
const claude = new SignInScriptMock();
providerRegistry.register(claude as never);
providerRegistry.get = ((id: string) => (id === claude.id ? claude : undefined)) as typeof providerRegistry.get;
providerRegistry.list = () => [{ id: claude.id, name: claude.name }];
providerRegistry.listAll = providerRegistry.list;
providerRegistry.getDefault = (() => claude) as typeof providerRegistry.getDefault;

const { app } = await import("../../../src/server/index");
const { chatWebSocket } = await import("../../../src/server/ws/chat");
const { globalWebSocket } = await import("../../../src/server/ws/global");

const json = (body: unknown, status = 200) => Response.json(body, { status });

async function testRoute(url: URL, method: string): Promise<Response> {
  const path = url.pathname.slice("/__mcp-test/".length);
  if (path === "state" && method === "GET") return json({ turns, reconnects });
  if (path === "seed-legacy" && method === "POST") {
    const { assistantCards } = await import("../../../src/services/assistant-cards/assistant-cards.service");
    const projectName = url.searchParams.get("project") ?? "";
    const project = configService.get("projects").find((p) => p.name === projectName);
    if (!project) return json({ error: `no project ${projectName}` }, 400);
    const ids: string[] = [];
    for (let i = 0; i < Number(url.searchParams.get("n") ?? 3); i++) {
      const sessionId = crypto.randomUUID();
      ids.push(assistantCards.create({
        kind: "approval", projectName, projectPath: project.path, sessionId, title: "Sign in to vanta",
        payload: {
          requestId: `mcp-sign-in:${project.path}:vanta`, answerInPpm: "mcp_sign_in", mcpServer: "vanta",
          deciding: { kind: "mcp_sign_in", title: "Sign in to vanta", facts: [], text: "", complete: false, incompleteReason: "Sign in from the chat in PPM" },
          chat: { title: `Old chat ${i + 1}`, providerId: "claude" },
        },
      }).id);
    }
    return json({ ids });
  }
  if (path === "start-cards" && method === "POST") {
    const { startAssistantCards } = await import("../../../src/services/assistant-cards/assistant-cards-startup");
    startAssistantCards();
    return json({ started: true });
  }
  if (path === "probe" && method === "POST") {
    const servers = (url.searchParams.get("servers") ?? "").split(",").filter(Boolean).map((s) => {
      const [name, status] = s.split(":");
      return { name: name!, status: status ?? "connected" };
    });
    probeAnswers.set(canon(url.searchParams.get("path") ?? ""), servers);
    return json({ ok: true });
  }
  if (path === "sweep" && method === "POST") {
    const { runMcpSignInCardSweepNow } = await import("../../../src/services/assistant-cards/mcp-sign-in-card-sweep-schedule");
    return json(await runMcpSignInCardSweepNow());
  }
  return json({ error: "unknown test route" }, 404);
}

type SocketData = { type: "health" | "global" | "chat"; sessionId?: string; projectName?: string };
const server = Bun.serve<SocketData>({
  hostname: "127.0.0.1", port,
  fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname === "/__html-test/shutdown" && req.method === "POST") {
      setTimeout(shutdown, 50);
      return new Response("Stopping fixture");
    }
    if (url.pathname.startsWith("/__mcp-test/")) return testRoute(url, req.method).catch((e) => json({ error: String((e as Error)?.stack ?? e) }, 500));
    let data: SocketData | undefined;
    if (url.pathname === "/ws/health") data = { type: "health" };
    else if (url.pathname === "/ws/global") data = { type: "global" };
    else if (url.pathname.startsWith("/ws/project/")) {
      const parts = url.pathname.split("/");
      if (parts[4] === "chat") data = { type: "chat", sessionId: parts[5] ?? "", projectName: decodeURIComponent(parts[3] ?? "") };
    }
    if (data) return instance.upgrade(req, { data }) ? undefined : new Response("Upgrade failed", { status: 400 });
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    // MCP sign-in is never started from the fixture: it would start a Claude CLI.
    if (/^\/api\/(?:tunnels?|preview|upgrade|codex-accounts|proxy|mcp|mcp-auth|remote-desktop)(?:\/|$)/.test(url.pathname) ||
        /^\/api\/settings\/(?:telegram|clawbot|ppmbot)/.test(url.pathname)) return new Response("Disabled in fixture", { status: 403 });
    return app.fetch(req, instance);
  },
  websocket: {
    idleTimeout: 960, sendPong: true,
    open(ws) {
      if (ws.data.type === "chat") chatWebSocket.open(ws as never);
      else if (ws.data.type === "global") globalWebSocket.open(ws);
    },
    message(ws, message) {
      if (ws.data.type === "chat") chatWebSocket.message(ws as never, message as string);
      else if (ws.data.type === "global") globalWebSocket.message(ws, message as string);
      else ws.send("pong");
    },
    close(ws) {
      if (ws.data.type === "chat") chatWebSocket.close(ws as never);
      else if (ws.data.type === "global") globalWebSocket.close(ws);
    },
  },
});
function shutdown() { server.stop(true); process.exit(0); }
process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
console.log(`MCP sign-in notice fixture ready at http://127.0.0.1:${server.port}; scripted provider only.`);
