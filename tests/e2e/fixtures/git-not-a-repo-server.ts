/**
 * Served-production fixture for tests/e2e/git-not-a-repo-e2e.mjs: the real app (real git routes,
 * real git), a scratch PPM directory, and a log of every `/api/project/<name>/git/...` request with
 * the status it got — which is what the e2e asserts on. Requires an isolated home and PPM directory,
 * and serves the scratch Vite bundle named by PPM_GIT_WEB_DIR. Isolation checks follow
 * file-browser-paths-server.ts.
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
if (!Number.isInteger(port) || port < 1024 || port > 65535 || port === 8080 || port === 8081) throw new Error("Invalid fixture port");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");

// Import services only after validating environment isolation.
const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("ai", {
  default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false,
  providers: { claude: { type: "mock", permission_mode: "bypassPermissions" } },
});
// Answer the tour's "new features" question up front, or its step covers what the e2e clicks.
const { answerFeatureIntro } = await import("../../../src/services/feature-intros.service");
const { FEATURE_INTROS } = await import("../../../src/shared/feature-intros");
// Suggestions off: with them on, a scripted turn would ask a real Claude one-shot for one.
for (const intro of FEATURE_INTROS) answerFeatureIntro(intro.id, intro.id === "next-message-suggestions-2026-12" ? "off" : "on");

// No real provider may start: this e2e is about git, not chat.
const { MockProvider } = await import("../../../src/providers/mock-provider");
const { providerRegistry } = await import("../../../src/providers/registry");
const claude = new MockProvider();
claude.id = "claude";
claude.name = "Claude";
const providers = [claude];
providerRegistry.register(claude as never);
providerRegistry.get = ((id: string) => providers.find((p) => p.id === id)) as typeof providerRegistry.get;
providerRegistry.list = () => providers.map((p) => ({ id: p.id, name: p.name }));
providerRegistry.listAll = providerRegistry.list;
providerRegistry.getDefault = (() => claude) as typeof providerRegistry.getDefault;

const { app } = await import("../../../src/server/index");
const { globalWebSocket } = await import("../../../src/server/ws/global");

/** Every git request the app answered: which project, which route, what status, when. */
const gitRequests: Array<{ project: string; route: string; query: string; status: number; at: number }> = [];
const GIT_PATH = /^\/api\/project\/([^/]+)\/git\/(.+)$/;

const json = (body: unknown, status = 200) => Response.json(body, { status });

type SocketData = { type: "health" | "global" };
const server = Bun.serve<SocketData>({
  hostname: "127.0.0.1", port,
  async fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname === "/__git-test/requests") return json({ requests: gitRequests });
    let data: SocketData | undefined;
    if (url.pathname === "/ws/health") data = { type: "health" };
    else if (url.pathname === "/ws/global") data = { type: "global" };
    if (data) return instance.upgrade(req, { data }) ? undefined : new Response("Upgrade failed", { status: 400 });
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    if (/^\/api\/(?:accounts|tunnels?|preview|upgrade|codex-accounts|proxy|mcp|remote-desktop)(?:\/|$)/.test(url.pathname) ||
        /^\/api\/settings\/(?:telegram|clawbot|ppmbot)/.test(url.pathname)) return new Response("Disabled in fixture", { status: 403 });
    if (!url.pathname.startsWith("/api/")) {
      const webDir = process.env.PPM_GIT_WEB_DIR;
      if (!webDir) throw new Error("PPM_GIT_WEB_DIR required");
      const relative = decodeURIComponent(url.pathname).replace(/^\/+/, "");
      if (relative.includes("..")) return new Response("Invalid path", { status: 400 });
      const file = Bun.file(resolve(webDir, relative || "index.html"));
      return new Response((await file.exists()) ? file : Bun.file(resolve(webDir, "index.html")));
    }
    const res = await app.fetch(req, instance);
    const git = GIT_PATH.exec(url.pathname);
    if (git) {
      gitRequests.push({ project: decodeURIComponent(git[1]!), route: git[2]!, query: url.search, status: res.status, at: Date.now() });
    }
    return res;
  },
  websocket: {
    idleTimeout: 960, sendPong: true,
    open(ws) { if (ws.data.type === "global") globalWebSocket.open(ws); },
    message(ws, message) {
      if (ws.data.type === "global") globalWebSocket.message(ws, message as string);
      else ws.send("pong");
    },
    close(ws) { if (ws.data.type === "global") globalWebSocket.close(ws); },
  },
});
const { setServerListenAddress } = await import("../../../src/services/server-listen-address");
setServerListenAddress(server.port ?? port, "127.0.0.1");
console.log(`git-not-a-repo fixture on ${port}`);
