/**
 * Isolated real-route server for the update channel e2e (`tests/e2e/update-channel-e2e.mjs`).
 * Never use __serve__. The same isolation guards as the other fixtures; the one thing faked is
 * the npm registry's dist-tags answer, so the check sees a beta on `next` without reaching npm:
 * `latest` is the running version and `next` the beta after it. Nothing is published or installed
 * (`/api/upgrade/apply` is refused here).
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

const { VERSION } = await import("../../../src/version");
const { parseSemver } = await import("../../../src/shared/semver");
const v = parseSemver(VERSION);
/** The beta the fake registry offers on `next`: the next minor's first beta. */
const FAKE_BETA =`${v.major}.${v.minor + 1}.0-beta.1`;
const registryCalls: string[] = [];

// The registry answer, faked before any service can ask for it.
const realFetch = globalThis.fetch;
globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
  if (url.startsWith("https://registry.npmjs.org/")) {
    registryCalls.push(url);
    return new Response(JSON.stringify({ latest: VERSION, next: FAKE_BETA }), { headers: { "Content-Type": "application/json" } });
  }
  return realFetch(input as RequestInfo, init);
}) as typeof fetch;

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
await (await import("./answer-feature-intros")).answerFeatureIntrosAtStartup();

const { getConfigValue } = await import("../../../src/services/db.service");
const { app } = await import("../../../src/server/index");
const { globalWebSocket } = await import("../../../src/server/ws/global");

type SocketData = { type: "health" | "global" };
const server = Bun.serve<SocketData>({
  hostname: "127.0.0.1", port, idleTimeout: 60,
  async fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname === "/__html-test/shutdown" && req.method === "POST") {
      setTimeout(shutdown, 50);
      return new Response("Stopping fixture");
    }
    // What the e2e reads back: the stored row (as the supervisor and CLI read it) and the fake registry's traffic.
    if (url.pathname === "/__update-test/state") {
      return Response.json({ stored: getConfigValue("update_channel"), registryCalls: registryCalls.length, version: VERSION, beta: FAKE_BETA });
    }
    let data: SocketData | undefined;
    if (url.pathname === "/ws/health") data = { type: "health" };
    else if (url.pathname === "/ws/global") data = { type: "global" };
    if (data) return instance.upgrade(req, { data }) ? undefined : new Response("Upgrade failed", { status: 400 });
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    if (url.pathname === "/api/upgrade/apply" ||
        /^\/api\/(?:tunnels?|preview|codex-accounts|proxy|mcp|remote-desktop|accounts)(?:\/|$)/.test(url.pathname)) {
      return new Response("Disabled in fixture", { status: 403 });
    }
    return app.fetch(req, instance);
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
function shutdown() { server.stop(true); process.exit(0); }
process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
console.log(`Update channel fixture ready at http://127.0.0.1:${server.port}; npm registry faked (next=${FAKE_BETA}).`);
