/**
 * API-only fixture for the memory-wait e2e (`tests/e2e/memory-wait-e2e.mjs`). Requires an isolated
 * home and PPM directory, and registers the scripted Claude provider of the session-collaboration
 * e2e, whose turns call the real `/api/sessions-mcp` endpoint (and so the real `memory_wait`) with
 * the token PPM hands each turn.
 *
 * The memory guard is started exactly as `src/server/index.ts` starts it, with one difference: its
 * readings come from `POST /__mw-test/pulse` instead of the watchdog, because the machine it runs
 * on cannot be made to report a given amount of free commit. Everything after the reading is the
 * real code: the wait registry, the release pass over the live chat registry, and the wake through
 * `chatControl().sendUserMessage`. No real SDK or CLI runs, and no browser is needed.
 */
import { existsSync, mkdirSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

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
if (!Number.isInteger(port) || port < 1024 || port > 65535 || [3211, 3212, 8080, 8081].includes(port)) throw new Error("Invalid fixture port");
const projectsDir = process.env.PPM_MW_PROJECTS;
if (!projectsDir || !existsSync(projectsDir)) throw new Error("PPM_MW_PROJECTS required");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");

const alpha = join(projectsDir, "alpha");
const claudeProjects = join(sandboxHome, ".claude", "projects");
for (const dir of [alpha, claudeProjects]) mkdirSync(dir, { recursive: true });

// Import services only after validating environment isolation.
const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("ai", {
  default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false,
  providers: { claude: { type: "agent-sdk", permission_mode: "bypassPermissions" } },
  // The shipped defaults, spelled out: the readings the e2e sends are chosen against them.
  memory_warn_free_gb: 15, memory_block_free_gb: 10, idle_cli_release_minutes: 10,
} as never);
// "Turn on" for every introduced feature: the session tools are what attach `ppm-sessions`, and
// with it `memory_wait`, to an ordinary chat.
const { answerFeatureIntrosAtStartup } = await import("./answer-feature-intros");
await answerFeatureIntrosAtStartup("on");
configService.set("notifications", { delay_seconds: 0 } as never);

const { _setClaudeProjectsRoot } = await import("../../../src/services/agent-transcript/claude-projects-root");
_setClaudeProjectsRoot(claudeProjects);

const { ScriptedClaude, calls, plans, sends } = await import("./session-collab-scripted-providers");
const { providerRegistry } = await import("../../../src/providers/registry");
const claude = new ScriptedClaude(claudeProjects);
providerRegistry.register(claude as never);
providerRegistry.get = ((id: string) => (id === claude.id ? claude : undefined)) as typeof providerRegistry.get;
providerRegistry.list = () => [{ id: claude.id, name: claude.name }];
providerRegistry.listAll = providerRegistry.list;
providerRegistry.getDefault = (() => claude) as typeof providerRegistry.getDefault;

const { app } = await import("../../../src/server/index");
const { setServerListenAddress } = await import("../../../src/services/server-listen-address");
const { resolveMigratedSession } = await import("../../../src/services/db.service");
const { collabLiveState } = await import("../../../src/server/ws/chat");
const { chatControl } = await import("../../../src/services/chat-control/chat-control");
const { liveMemoryWaits } = await import("../../../src/services/memory-guard/memory-waits");
const { startMemoryGuard } = await import("../../../src/services/memory-guard/memory-guard.service");
type PulseSample = import("../../../src/services/memory-pulse").PulseSample;

let feed: ((sample: PulseSample) => void) | null = null;
await startMemoryGuard({ subscribe: (onPulse) => { feed = onPulse; } });
const waits = await liveMemoryWaits();
const GB = 1024;
const json = (body: unknown, status = 200) => Response.json(body, { status });

async function testRoute(req: Request, url: URL): Promise<Response> {
  const path = url.pathname.slice("/__mw-test".length);
  const body = req.method === "POST" ? await req.json().catch(() => ({})) as Record<string, unknown> : {};
  if (path === "/project") return json({ alpha });
  if (path === "/plan" && req.method === "POST") {
    const key = String(body.key);
    plans.set(key, [...(plans.get(key) ?? []), ...(body.plans as never[])]);
    return json({ ok: true });
  }
  if (path === "/send" && req.method === "POST") {
    // The first message of a chat, as PPM's own screens send one: no browser in this fixture.
    const control = chatControl();
    if (!control) return json({ error: "chat control not ready" }, 503);
    const result = await control.sendUserMessage(String(body.sessionId), String(body.text), { origin: "ppm_ui", projectName: "alpha", providerId: "claude" });
    return json(result, result.ok ? 200 : 409);
  }
  if (path === "/pulse" && req.method === "POST") {
    // One watchdog reading, with the free commit the test asks for.
    if (!feed) return json({ error: "memory guard not started" }, 503);
    const freeMB = Math.round(Number(body.freeGB) * GB);
    feed({ t: Date.now(), commit: { freeMB, limitMB: 600 * GB }, branches: [], mcpServers: 0 });
    return json({ ok: true });
  }
  if (path === "/state") {
    const id = resolveMigratedSession(url.searchParams.get("sessionId") ?? "");
    return json({
      sessionId: id,
      hasProcess: claude.hasStreamingSession(id),
      live: collabLiveState(id) ?? null,
      wait: waits.get(id) ?? null,
      waitsFile: existsSync(join(ppmHome!, "memory-waits.json")),
      calls: calls.filter((c) => c.sessionId === id),
      turns: sends.filter((s) => s.sessionId === id),
    });
  }
  return json({ error: "unknown test route" }, 404);
}

const server = Bun.serve({
  hostname: "127.0.0.1", port,
  fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname.startsWith("/__mw-test/")) return testRoute(req, url);
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    if (/^\/api\/(?:accounts|tunnels?|preview|upgrade|codex-accounts|proxy|mcp|remote-desktop)(?:\/|$)/.test(url.pathname) ||
        /^\/api\/settings\/(?:telegram|clawbot|ppmbot)/.test(url.pathname)) return new Response("Disabled in fixture", { status: 403 });
    if (!url.pathname.startsWith("/api/")) return new Response("API-only fixture", { status: 404 });
    return app.fetch(req, instance);
  },
});
// What `src/server/index.ts` records once it listens: the MCP endpoints' URLs are built from it.
setServerListenAddress(server.port ?? port, "127.0.0.1");

function shutdown() {
  server.stop(true);
  process.exit(0);
}
process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
console.log(`Memory-wait fixture ready at http://127.0.0.1:${server.port} (pid ${process.pid}); scripted provider only.`);
