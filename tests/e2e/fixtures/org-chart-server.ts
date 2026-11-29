/**
 * Served-production fixture for the agent org chart (`tests/e2e/org-chart-e2e.mjs`). Requires an
 * isolated home and PPM directory, serves the scratch Vite bundle named by PPM_ORG_WEB_DIR and
 * seeds the demo team (`org-chart-seed.ts`). No provider runs: creating an agent makes a chat
 * record only, and the first message it would send is kept for `/__org-test/created`.
 *
 * `/__org-test/seeded` lists the ids, `/__org-test/created` what the Add agent form made, and
 * `/__org-test/announce?id=` tells every browser a seeded chat was created, so it appears in
 * the session lists without a transcript on disk.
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
const projectsDir = process.env.PPM_ORG_PROJECTS, webDir = process.env.PPM_ORG_WEB_DIR;
if (!projectsDir || !existsSync(projectsDir) || !webDir) throw new Error("PPM_ORG_PROJECTS and PPM_ORG_WEB_DIR required");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");

const alpha = join(projectsDir, "alpha"), beta = join(projectsDir, "beta");
for (const dir of [alpha, beta]) mkdirSync(dir, { recursive: true });

// Services only after the isolation checks above.
const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("projects", [{ name: "alpha", path: alpha }, { name: "beta", path: beta }] as never);
configService.set("ai", {
  default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false,
  providers: { claude: { type: "agent-sdk", permission_mode: "bypassPermissions" } },
} as never);
const { answerFeatureIntrosAtStartup } = await import("./answer-feature-intros");
await answerFeatureIntrosAtStartup("on");
const { setOrgEnabled } = await import("../../../src/services/org/org-settings");
setOrgEnabled(true);

const { seedOrgChart, seedChat } = await import("./org-chart-seed");
const seeded = seedOrgChart({ alpha, beta });

// Creating an agent makes a database record only: no provider is reachable here.
const { setCreateAgentEnv } = await import("../../../src/services/org/org-create-agent");
const { setSessionMetadata, setSessionProvider, setSessionTitle } = await import("../../../src/services/db.service");
const { announceSessionCreated } = await import("../../../src/server/ws/chat-inject");
const created: Array<{ sessionId: string; title: string; message: string | null; project: string }> = [];
setCreateAgentEnv({
  providerExists: (id) => id === "claude",
  createChat: async ({ providerId, projectName, projectPath, title }) => {
    const id = crypto.randomUUID();
    setSessionMetadata(id, projectName, projectPath);
    setSessionProvider(id, providerId);
    setSessionTitle(id, title);
    created.push({ sessionId: id, title, message: null, project: projectName });
    return { id, providerId };
  },
  announceCreated: (e) => announceSessionCreated({ ...e, spawnedBy: null, depth: 0, createdAt: new Date().toISOString() }),
  discardChat: async () => {},
  sendFirstMessage: async (sessionId, text) => {
    const row = created.find((c) => c.sessionId === sessionId);
    if (row) row.message = text;
    return { ok: true };
  },
});
const { app } = await import("../../../src/server/index");
const { globalWebSocket } = await import("../../../src/server/ws/global");

type SocketData = { type: "health" | "global" };
const server = Bun.serve<SocketData>({
  hostname: "127.0.0.1", port,
  fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname === "/__org-test/seeded") return Response.json(seeded);
    if (url.pathname === "/__org-test/created") return Response.json(created);
    if (url.pathname === "/__org-test/announce") {
      const id = url.searchParams.get("id") ?? "";
      const title = url.searchParams.get("title") ?? "Chat";
      announceSessionCreated({ sessionId: id, providerId: "claude", projectName: url.searchParams.get("project") ?? "alpha", title, spawnedBy: null, depth: 0, createdAt: new Date().toISOString() });
      return Response.json({ ok: true });
    }
    if (url.pathname === "/__org-test/new-chat") {
      const project = url.searchParams.get("project") === "beta" ? { name: "beta", path: beta } : { name: "alpha", path: alpha };
      return Response.json({ id: seedChat(project.name, project.path, url.searchParams.get("title") ?? "Plain chat") });
    }
    let data: SocketData | undefined;
    if (url.pathname === "/ws/health") data = { type: "health" };
    else if (url.pathname === "/ws/global") data = { type: "global" };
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
    idleTimeout: 960,
    open(ws) { if (ws.data.type === "global") globalWebSocket.open(ws); },
    message(ws, message) {
      if (ws.data.type === "global") globalWebSocket.message(ws, message as string);
      else ws.send("pong");
    },
    close(ws) { if (ws.data.type === "global") globalWebSocket.close(ws); },
  },
});

const stop = () => { server.stop(true); process.exit(0); };
process.on("SIGTERM", stop);
process.on("SIGINT", stop);
console.log(`org-chart fixture listening on ${server.port}`);
