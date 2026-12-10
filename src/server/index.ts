import { isMinimalMode, isMinimalPathDisabled } from "../services/runtime-mode.ts";
import { Hono } from "hono";
import { writeFileSync } from "node:fs";
import { keepPreviousCapture } from "../services/log-rotate.ts";
import { SERVER_PORT_FILE } from "../services/edge-target-resolver.ts";
import { configService } from "../services/config.service.ts";
import { VERSION } from "../version.ts";
import { authMiddleware } from "./middleware/auth.ts";
import { gzipJson } from "./middleware/gzip-json.ts";
import { accessLog } from "./middleware/access-log.ts";
import { corsHeaders } from "./middleware/cors-headers.ts";
import { createLogger } from "../services/logger.ts";
import { serverInstanceId } from "../services/server-instance-id.ts";
import { cliHelloRoutes } from "./routes/cli-hello.ts";
import { projectRoutes } from "./routes/projects.ts";
import { settingsRoutes } from "./routes/settings.ts";
import { settingsConfigKeyRoutes } from "./routes/settings-config-key.ts";
import { settingsThemesRoutes } from "./routes/settings-themes.ts";
import { tunnelRoutes } from "./routes/tunnel.ts";
import { tunnelService } from "../services/tunnel.service.ts";
import { staticRoutes } from "./routes/static.ts";
import { projectScopedRouter } from "./routes/project-scoped.ts";
import { chatGlobalRoutes } from "./routes/chat-global.ts";
import { databaseRoutes } from "./routes/database.ts";
import { fsBrowseRoutes } from "./routes/fs-browse.ts";
import { fsOpsRoutes } from "./routes/fs-ops.ts";
import { fsLocateRoutes } from "./routes/fs-locate.ts";
import { fsUploadRoutes } from "./routes/fs-upload.ts";
import { htmlPreviewRoutes } from "./routes/html-preview.ts";
import { accountsRoutes } from "./routes/accounts.ts";
import { proxyRoutes } from "./routes/proxy.ts";
import { mcpRoutes } from "./routes/mcp.ts";
import { portForwardingRoutes } from "./routes/port-forwarding.ts";
import { initAdapters } from "../services/database/init-adapters.ts";
import { terminalWebSocket } from "./ws/terminal.ts";
import { chatSocketData, chatWebSocket } from "./ws/chat.ts";
import { extensionWebSocket } from "./ws/extensions.ts";
import { globalSocketData, globalWebSocket } from "./ws/global.ts";
import { groupChatWebSocket } from "./ws/group-chat.ts";
import { remoteDesktopWebSocket } from "./ws/remote-desktop.ts";
import { consoleHostRelayUpgradeRefusal, consoleHostRelayWebSocket } from "./ws/console-host-relay.ts";
import { tokensEqual } from "../services/token-equal.ts";
import { webBrowserWebSocket } from "./ws/web-browser.ts";
import { checkWebBrowserAccess, isPublicRequest as isPublicWebBrowserRequest } from "../services/web-browser/web-browser-access.ts";
import { lspWebSocket } from "./ws/lsp.ts";
import { androidWebSocket } from "./ws/android.ts";
import { lspManager } from "../services/lsp/lsp-manager.ts";
import { stopCommandScopesSync } from "../services/chat-session-processes/session-processes.service.ts";
import { isRemoteDesktopEnabled } from "../services/remote-desktop/remote-desktop-flag.ts";
import { isAndroidEmulatorEnabled } from "../services/android/android-flag.ts";
import { ok, err } from "../types/api.ts";

/**
 * Send this process's log lines — `createLogger()` and bare `console.*` alike — to
 * ~/.ppm/ppm.log at their level, while a terminal (`bun dev:server`) keeps its output.
 * Where stdout/stderr already *is* ppm.log (the supervisor spawns this process that way)
 * the echo is skipped, so each event is written once and redacted; see `logger.ts`.
 *
 * Runs before `configService.load()`: opening and migrating the database is the first thing
 * that can fail, and what it logs has to reach the file with a level like everything else.
 * The level the config asks for is applied once the config is loaded — `followLogLevelConfig`.
 */
async function setupLogFile() {
  // Guard: prevent re-wrapping console on hot-reload (bun --hot re-executes the module)
  if ((globalThis as any).__PPM_LOG_SETUP__) return;
  (globalThis as any).__PPM_LOG_SETUP__ = true;

  const { mkdirSync, existsSync } = await import("node:fs");
  const { getPpmDir } = await import("../services/ppm-dir.ts");
  const { installFileLogSink, createLogger } = await import("../services/logger.ts");

  const ppmDir = getPpmDir();
  if (!existsSync(ppmDir)) mkdirSync(ppmDir, { recursive: true });
  installFileLogSink({ echo: "console", routeConsole: true });

  const log = createLogger("process");

  // A `process.emitWarning()` from a library is printed by the runtime straight to stderr —
  // into ppm.log with no timestamp, level or redaction. A listener replaces that print (Bun
  // 1.3.11 prints nothing once one is attached). The Agent SDK warns on every query that
  // `bypassPermissions` shadows `canUseTool`, which is expected here: the callback is still
  // what answers AskUserQuestion.
  const expectedWarnings = new Set(["CLAUDE_SDK_CAN_USE_TOOL_SHADOWED"]);
  process.on("warning", (warning) => {
    const code = (warning as { code?: string }).code;
    const line = `${warning.name}${code ? ` [${code}]` : ""}: ${warning.message}`;
    if (code && expectedWarnings.has(code)) log.debug(line);
    else log.warn(line);
  });

  // Capture uncaught errors — count-based exit for supervisor restart. The process keeps
  // running after one, so it is an ERROR; only the exit that follows the third is FATAL.
  let exceptionCount = 0;
  let lastExceptionTime = 0;

  const handleFatalError = (label: string, detail: unknown) => {
    log.error(`${label}:`, detail);
    const now = Date.now();
    if (now - lastExceptionTime < 60_000) exceptionCount++;
    else exceptionCount = 1;
    lastExceptionTime = now;

    // 3+ fatal errors in 1 minute → exit and let supervisor restart fresh
    if (exceptionCount >= 3) {
      log.fatal("Too many errors in 1 min, exiting for supervisor restart");
      process.exit(1);
    }
  };

  process.on("uncaughtException", (err) => {
    handleFatalError("Uncaught exception", err);
  });
  process.on("unhandledRejection", (reason) => {
    handleFatalError("Unhandled rejection", reason);
  });
}

/** Apply the `log_level` config row, and keep following it. Needs a loaded config. */
async function followLogLevelConfig() {
  const { startLogLevelSync } = await import("../services/log-level-config.ts");
  startLogLevelSync();
}

/**
 * WebSocket upgrades carry the session token as `?token=` (no headers on a
 * browser handshake). When auth is disabled every upgrade is allowed.
 */
export function isWsUpgradeAuthorized(url: URL): boolean {
  const authConfig = configService.get("auth");
  if (!authConfig.enabled) return true;
  return tokensEqual(url.searchParams.get("token"), authConfig.token);
}

const wsLog = createLogger("ws");
const serveLog = createLogger("serve");

/** `Bun.serve` throws when it cannot bind (EADDRINUSE, EACCES): that ends this process. */
function listenOrExit<T>(host: string, port: number, listen: () => T): T {
  try {
    return listen();
  } catch (e) {
    serveLog.fatal(`Cannot listen on ${host}:${port}:`, e);
    process.exit(1);
  }
}

function upgradeFailed(url: URL): Response {
  wsLog.warn(`Upgrade failed for ${url.pathname}`);
  return new Response("WebSocket upgrade failed", { status: 400 });
}

/** `chat project=ppm session=…` — which socket, never its token. */
function describeSocket(data: Record<string, unknown> | undefined): string {
  if (!data) return "unknown";
  const parts = [String(data.type ?? "unknown")];
  if (data.projectName) parts.push(`project=${data.projectName}`);
  if (data.sessionId) parts.push(`session=${data.sessionId}`);
  if (data.groupId) parts.push(`group=${data.groupId}`);
  if (data.type === "terminal" && data.id) parts.push(`id=${data.id}`);
  return parts.join(" ");
}

// Register database adapters at module load time
if (!isMinimalMode()) initAdapters();

export const app = new Hono();

// One log line per request (see access-log.ts) — first, so it times and sees everything.
app.use("*", accessLog);
app.use("*", async (c, next) => {
  if (isMinimalMode() && isMinimalPathDisabled(c.req.path)) {
    return c.json({ ok: false, error: "Unavailable in minimal mode. Restart PPM without --minimal to enable this feature." }, 403);
  }
  await next();
});

// Hono's default handler, minus its `console.error(err)`: the access log writes the failure
// once, on the request's own line and with the stack, from `c.error`.
app.onError((error, c) => {
  if ("getResponse" in error) {
    const res = (error as { getResponse(): Response }).getResponse();
    return c.newResponse(res.body, res);
  }
  return c.text("Internal Server Error", 500);
});

// Design share links: the public reviewer surface. Ahead of the CORS layer, of `/api` auth
// (a share code is never the PPM token) and of the static fallback (its catch-all keeps every
// `/s` path off the app shell).
import { designShareGuestRoutes } from "./routes/design-share-guest.ts";
app.route("/s", designShareGuestRoutes);

// CORS for dev. Not Hono's `cors()`: it writes headers before the handler, which makes Hono
// rebuild every response from its body and turns a `Bun.file` body into a leaking stream.
app.use("*", corsHeaders);

// Public endpoints (before auth)
// Per-boot id so a named-tunnel health probe can tell "my connector is dark"
// from "someone else's connector answers my hostname" across a restart.
const instanceId = serverInstanceId();
app.get("/api/health", (c) => c.json(ok({ status: "running", instanceId })));
// The `ppm` CLI's identity check, answered before it sends any token (`cli-hello.ts`).
app.route("/api/cli", cliHelloRoutes);
app.get("/api/info", (c) => c.json(ok({
  version: VERSION,
  minimal_mode: isMinimalMode(),
  device_name: configService.get("device_name") || null,
  // Read-only status so the login screen can show a live tunnel chip pre-auth.
  // The mutating tunnel routes (/start, /stop) stay behind authMiddleware.
  tunnel_active: !!tunnelService.getTunnelUrl(),
})));

// Recent logs for bug reports (last 30 lines). Signed in only: it was public for the login
// screen's Report Bug, which no longer reads it (nothing in PPM does), while the tail carries
// every change request the access log records.
//
// Reads a bounded tail, never the file: `readFileSync` + `split("\n")` on the 276 MB
// ppm.log this was found on cost 356 ms of blocked event loop and a 644 MB resident
// spike — per call, and growing with the log.
app.use("/api/logs/recent", authMiddleware);
app.get("/api/logs/recent", async (c) => {
  const { resolve } = await import("node:path");
  const { existsSync } = await import("node:fs");
  const { getPpmDir } = await import("../services/ppm-dir.ts");
  const { redactForBugReport } = await import("../services/redact-secrets.ts");
  const { tailLines } = await import("../services/file-lines.ts");
  const logFile = resolve(getPpmDir(), "ppm.log");
  if (!existsSync(logFile)) return c.json(ok({ logs: "" }));
  const { filterLogLines } = await import("../shared/log-levels.ts");
  // Never DEBUG: it can hold tool output, and this tail ends up in a public GitHub issue.
  const tail = (await tailLines(logFile, 400)).split("\n");
  const lines = filterLogLines(tail, "info").slice(-30).join("\n");
  // Double-redact in case old logs have unredacted content
  return c.json(ok({ logs: redactForBugReport(lines) }));
});

// Proxy routes — before auth middleware (uses own auth key)
app.route("/proxy", proxyRoutes);

// HTML assets authenticate with bounded preview capabilities, never the PPM session token.
app.route("/api/html-preview/content", htmlPreviewRoutes.content);

// Design canvas files: the same bounded-capability model, one design per token.
import { designPreviewRoutes } from "./routes/design-preview.ts";
app.route("/api/design-preview/content", designPreviewRoutes.content);


// MCP sign-in redirect: reached by a browser navigation from the authorization server,
// which carries no PPM token. It only completes a flow an authenticated user started.
import { mcpAuthRoutes, mcpAuthCallbackHandler } from "./routes/mcp-auth.ts";
import { mcpOAuthFlows } from "../services/mcp-oauth/mcp-oauth-flows.ts";
app.get("/api/mcp-auth/callback", mcpAuthCallbackHandler);

// Design MCP endpoint: called by a design session's own Claude/Codex subprocess, which has
// no PPM token. A per-session capability token in `Authorization` is its only credential.
import { designMcpHandler } from "../services/design/mcp/design-mcp-endpoint.ts";
import { setServerListenAddress } from "../services/server-listen-address.ts";
import { ensureServiceOnStartup, setPpmPublicPort } from "../services/tailscale/tailscale-app-service.ts";
app.all("/api/design-mcp", designMcpHandler);
// Tab tools (`open_file`, `open_preview`): the same arrangement, for any chat session.
import { tabToolsMcpHandler } from "../services/tab-tools-mcp/tab-tools-mcp-endpoint.ts";
app.all("/api/tab-tools-mcp", tabToolsMcpHandler);
// The PPM Assistant's own tools: the same arrangement, for Assistant sessions only.
import { assistantMcpHandler } from "../services/assistant-mcp/assistant-mcp-endpoint.ts";
app.all("/api/assistant-mcp", assistantMcpHandler);
// Database tools (`db_query`, `open_query`, `db_execute`): the same, for any chat session; a
// write still waits for the user's approval, answered behind auth at `/api/db/ai-approvals`.
import { dbToolsMcpHandler } from "../services/db-ai-tools/db-ai-tools-endpoint.ts";
import { DB_TOOLS_MCP_PATH } from "../services/db-ai-tools/db-ai-tools-tokens.ts";
app.all(DB_TOOLS_MCP_PATH, dbToolsMcpHandler);
// Session tools (`create_session`, `send_to_session`, `session_status`): the same, for any chat
// session that is not a design session; their cards are answered behind auth at `/api/sessions-collab`.
import { sessionCollabMcpHandler } from "../services/session-collab/session-collab-endpoint.ts";
import { SESSION_COLLAB_MCP_PATH } from "../services/session-collab/session-collab-tokens.ts";
app.all(SESSION_COLLAB_MCP_PATH, sessionCollabMcpHandler);
// Extension toolsets (`ppm-ext`): the same, for a chat an extension bound with toolsets.
import { extensionMcpHandler } from "../services/extension-mcp/extension-mcp-endpoint.ts";
import { EXTENSION_MCP_PATH } from "../services/extension-mcp/extension-mcp-tokens.ts";
app.all(EXTENSION_MCP_PATH, extensionMcpHandler);

// Auth check endpoint (behind auth middleware)
app.use("/api/*", authMiddleware);
app.use("/api/*", gzipJson);
app.get("/api/auth/check", (c) => c.json(ok(true)));
import { sessionCollabRoutes } from "./routes/session-collab.ts";
app.route("/api/sessions-collab", sessionCollabRoutes);
// Exits the process for testing the supervisor's restart path: signed in, and opt-in only.
import { mountDebugCrashRoute } from "./routes/debug-crash.ts";
mountDebugCrashRoute(app);
app.route("/api/html-preview", htmlPreviewRoutes.api);
app.route("/api/design-preview", designPreviewRoutes.api);
// Design screenshots, signed in like every other route: Telegram gets the pictures themselves.
import { designShotRoutes } from "./routes/design-shots.ts";
app.route("/api/design-shots", designShotRoutes);
// Files managers put on report cards, signed in like every other route: Telegram gets the files themselves.
import { cardFileRoutes } from "./routes/card-files.ts";
app.route("/api/card-files", cardFileRoutes);
// The Share dialog's public address and sign-in state; the links themselves are per design.
import { designShareAddressRoutes } from "./routes/design-share-address.ts";
app.route("/api/design-shares", designShareAddressRoutes);

// Port forwarding — starts per-port Cloudflare tunnels
app.route("/api/preview", portForwardingRoutes);

// Tunnel registry — manage ALL cloudflared processes on the machine
import { tunnelRegistryRoutes } from "./routes/tunnels.ts";
app.route("/api/tunnels", tunnelRegistryRoutes);

// Filesystem operations (browse, list, read, write) — consolidated in fs-browse route
app.route("/api/fs", fsBrowseRoutes);
app.route("/api/fs", fsOpsRoutes);
app.route("/api/fs", fsLocateRoutes);
app.route("/api/fs", fsUploadRoutes);

// System resource monitoring (SSE + JSON)
import { resourceRoutes } from "./routes/resources.ts";
import { systemServiceRoutes } from "./routes/system-services.ts";
app.route("/api/system", resourceRoutes);
app.route("/api/system", systemServiceRoutes);

// Host OS facts for the file explorer (platform, drives, known + pinned folders)
import { hostInfoRoutes } from "./routes/host-info.ts";
app.route("/api/system", hostInfoRoutes);

// Event-loop lag. One process serves every request and all of the chat work, so
// a stall here is a stall everywhere; the report says whether the time was spent
// on our own synchronous work or off the CPU entirely, which is what decides
// whether the answer is in this repository at all.
app.get("/api/system/event-loop", async (c) => {
  const { lagReport } = await import("../services/event-loop-lag.ts");
  return c.json(ok(lagReport()));
});

// Remote desktop (video capture + input) — on by default, opt-out via REMOTE_DESKTOP_ENABLED=0, see remote-desktop-flag.ts
import { remoteDesktopRoutes } from "./routes/remote-desktop.ts";
app.route("/api/remote-desktop", remoteDesktopRoutes);
// Console Host status and emergency off (the service itself is installed by an admin script)
import { consoleHostRoutes } from "./routes/console-host.ts";
app.route("/api/console-host", consoleHostRoutes);

// PPM's own web browser (a Chrome on this host streamed into a window) — off until the user
// turns it on; every route re-checks access itself (`web-browser-access.ts`).
import { webBrowserRoutes } from "./routes/web-browser.ts";
app.route("/api/web-browser", webBrowserRoutes);

// Android emulator — OFF by default, opt-in via ANDROID_EMULATOR_ENABLED=1, see android-flag.ts.
// Unlike remote desktop this spawns multi-gigabyte emulator processes, and most hosts have no
// Android SDK at all, so it stays dark until somebody asks for it.
import { androidRoutes } from "./routes/android.ts";
app.route("/api/android", androidRoutes);

// Finishes an OAuth loopback login started from another device
import { loopbackRoutes } from "./routes/oauth-loopback.ts";
app.route("/api/loopback", loopbackRoutes);

// API routes
// Registered before every settings, notifications and accounts router, so it wraps them: a 2xx
// write to an allowlisted section announces `settings:changed` and every open PPM refreshes it.
import { announceSettingsChanges, SETTINGS_BROADCAST_MOUNTS } from "./routes/settings-broadcast.ts";
for (const mount of SETTINGS_BROADCAST_MOUNTS) app.use(`${mount}/*`, announceSettingsChanges);
app.route("/api/settings", settingsRoutes);
app.route("/api/settings", settingsConfigKeyRoutes);
import { settingsProxyRoutes } from "./routes/settings-proxy.ts";
app.route("/api/settings", settingsProxyRoutes);
// The tour's "PPM has new features" questions, answered once for the whole install.
import { featureIntroRoutes } from "./routes/feature-intros.ts";
app.route("/api/feature-intros", featureIntroRoutes);
import { approvalRuleRoutes } from "./routes/approval-rules.ts";
app.route("/api/approval-rules", approvalRuleRoutes);
// Every open PPM refreshes its list of remembered approvals when a rule or the switch changes.
import { setRememberedApprovalsChanged } from "../services/remembered-approvals/remembered-approvals.service.ts";
import { REMEMBERED_APPROVALS_CHANGED_EVENT } from "../shared/remembered-approvals.ts";
import { broadcastGlobalEvent } from "./ws/global.ts";
setRememberedApprovalsChanged(() => broadcastGlobalEvent({ type: REMEMBERED_APPROVALS_CHANGED_EVENT }));
import { notificationRoutes } from "./routes/notifications.ts";
app.route("/api/notifications", notificationRoutes);
app.route("/api/settings/mcp", mcpRoutes);
app.route("/api/mcp-auth", mcpAuthRoutes);
app.route("/api/settings/themes", settingsThemesRoutes);
import { designSettingsRoutes } from "./routes/design-settings.ts";
app.route("/api/settings/design", designSettingsRoutes);
// Settings → PPM Assistant, kept apart from every other chat's settings.
import { assistantSettingsRoutes } from "./routes/assistant-settings.ts";
app.route("/api/assistant", assistantSettingsRoutes);
// The settings the Assistant changed, and Undo (Settings → PPM Assistant → Changes).
import { assistantSettingsChangesRoutes } from "./routes/assistant-settings-changes.ts";
app.route("/api/assistant/settings-changes", assistantSettingsChangesRoutes);
app.route("/api/tunnel", tunnelRoutes);
import { namedTunnelRoutes } from "./routes/named-tunnel.ts";
app.route("/api/tunnel/named", namedTunnelRoutes);
import { shareHostRoutes } from "./routes/share-host.ts";
app.route("/api/share-host", shareHostRoutes);
import { tailscaleRoutes } from "./routes/tailscale.ts";
app.route("/api/tailscale", tailscaleRoutes);
app.route("/api/projects", projectRoutes);
app.route("/api/chat", chatGlobalRoutes);
app.route("/api/project/:projectName", projectScopedRouter);
app.route("/api/db", databaseRoutes);
app.route("/api/accounts", accountsRoutes);
import { codexAccountsRoutes } from "./routes/codex-accounts.ts";
app.route("/api/codex-accounts", codexAccountsRoutes);
import { antigravityAccountsRoutes } from "./routes/antigravity-accounts.ts";
app.route("/api/antigravity-accounts", antigravityAccountsRoutes);

// Jira watcher
import { jiraRoutes } from "./routes/jira.ts";
app.route("/api/jira", jiraRoutes);

// Scheduled agents
import { schedulesRoutes } from "./routes/schedules.ts";
app.route("/api/schedules", schedulesRoutes);

// PPM Tasks. The literal paths (`/projects`, `/link-states`, `/notify-manager`, `/history/…`) are
// mounted before the router whose `/:id` would otherwise be asked first.
import { ppmTasksProjectRoutes } from "./routes/ppm-tasks-projects.ts";
import { ppmTasksActionRoutes } from "./routes/ppm-tasks-actions.ts";
import { ppmTasksRoutes } from "./routes/ppm-tasks.ts";
import { taskRemindersRoutes } from "./routes/task-reminders.ts";
app.route("/api/tasks", ppmTasksProjectRoutes);
app.route("/api/tasks", ppmTasksActionRoutes);
app.route("/api/tasks", taskRemindersRoutes);
app.route("/api/tasks", ppmTasksRoutes);

// The agent org chart: members, departments, and the chart read whole
import { orgRoutes } from "./routes/org.ts";
app.route("/api/org", orgRoutes);
import { orgRulesRoutes } from "./routes/org-rules.ts";
app.route("/api/org/rules", orgRulesRoutes);

// Session trace — browser logs in, a session's timeline out
import { traceRoutes } from "./routes/trace.ts";
app.route("/api/trace", traceRoutes);

// Logs window — records, AI-sorted issues, bug report pieces (`/api/logs/recent` is above)
import { logsRoutes } from "./routes/logs.ts";
app.route("/api/logs", logsRoutes);

// AI resources (skills / agents / commands) management
import { aiResourcesRoutes } from "./routes/ai-resources.ts";
app.route("/api/ai-resources", aiResourcesRoutes);

// Agent Teams management
import { teamRoutes } from "./routes/teams.ts";
app.route("/api/teams", teamRoutes);

// Native group-chat engine
import { groupChatRoutes } from "./routes/group-chat.ts";
app.route("/api/group-chat", groupChatRoutes);

// Extensions management
import { extensionRoutes } from "./routes/extensions.ts";
app.route("/api/extensions", extensionRoutes);

// Upgrade routes (check for updates, apply upgrade)
import { upgradeRoutes } from "./routes/upgrade.ts";
app.route("/api/upgrade", upgradeRoutes);

// Cloud device registry
import { cloudRoutes } from "./routes/cloud.ts";
app.route("/api/cloud", cloudRoutes);

// Speech-to-text (Whisper on the host) for the chat mic
import { speechRoutes } from "./routes/speech.ts";
app.route("/api/speech", speechRoutes);
// The secret vault (Settings → Vault, and the answers to its chat cards)
import { vaultRoutes } from "./routes/vault.ts";
import { vaultGrants } from "../services/vault/vault-grants.ts";
app.route("/api/vault", vaultRoutes);
// Language servers, machine-wide (the Settings pane). The per-project half is project-scoped.
import { lspGlobalRoutes } from "./routes/lsp.ts";
app.route("/api/lsp", lspGlobalRoutes);

// Static files / SPA fallback (non-API routes)
app.route("/", staticRoutes);

// ─── Helpers for supervisor detection ───────────────────────────────────
async function waitForNewSupervisor(statusFile: string, oldPid: number) {
  const { readFileSync } = await import("node:fs");
  const start = Date.now();
  while (Date.now() - start < 30_000) {
    await Bun.sleep(1000);
    try {
      const data = JSON.parse(readFileSync(statusFile, "utf-8"));
      if (data.supervisorPid && data.supervisorPid !== oldPid && data.state === "running") {
        console.log(`  Upgrade complete (new PID: ${data.supervisorPid})`);
        process.exit(0);
      }
    } catch {}
  }
  console.error("  Upgrade timed out (30s). Check: ppm logs");
  process.exit(1);
}

async function waitForServerReady(statusFile: string, port: number) {
  const { readFileSync } = await import("node:fs");
  const start = Date.now();
  while (Date.now() - start < 10_000) {
    await Bun.sleep(500);
    try {
      const data = JSON.parse(readFileSync(statusFile, "utf-8"));
      if (data.state === "running" && data.pid) {
        // Verify server is responding
        try {
          const res = await fetch(`http://127.0.0.1:${port}/api/health`, {
            signal: AbortSignal.timeout(2000),
          });
          if (res.ok) {
            console.log(`  Server is ready (PID: ${data.pid}).`);
            process.exit(0);
          }
        } catch {}
      }
    } catch {}
  }
  console.log("  Resume signal sent. Check: ppm status");
  process.exit(0);
}

/** Set after provider bootstrap; invoked from gracefulShutdown to reap codex subprocesses. */
let codexCleanupRef: (() => void) | null = null;

export async function startServer(options: {
  minimal?: boolean;
  port?: string;
  share?: boolean;
  profile?: string;
}) {
  // Tunnel always enabled — cloudflared shares the server publicly
  options.share = true;

  await setupLogFile();

  // Load config
  configService.load();
  await followLogLevelConfig();
  let port = parseInt(options.port ?? String(configService.get("port")), 10);
  const host = configService.get("host");

  // Bootstrap CLI providers (checks binary availability)
  const { bootstrapProviders, providerRegistry } = await import("../providers/registry.ts");
  await bootstrapProviders();
  codexCleanupRef = () => {
    try {
      (providerRegistry.get("codex") as { cleanupAll?: () => void } | undefined)?.cleanupAll?.();
    } catch { /* ignore */ }
  };

  {
    const { resolve } = await import("node:path");
    const { writeFileSync, readFileSync, mkdirSync, existsSync, openSync } = await import("node:fs");
    const { isCompiledBinary } = await import("../services/autostart-generator.ts");
    const { writeCmd } = await import("../services/supervisor-state.ts");
    const { getPpmDir } = await import("../services/ppm-dir.ts");
    const { dbFileForProfile, holdStartLock, supervisorLockPath } = await import("../services/ppm-instance-locks.ts");

    const ppmDir = getPpmDir();
    if (!existsSync(ppmDir)) mkdirSync(ppmDir, { recursive: true });
    const pidFile = resolve(ppmDir, "ppm.pid");
    const statusFile = resolve(ppmDir, "status.json");
    const dbFile = dbFileForProfile(options.profile);

    // One start at a time per database, held until this process exits (the OS lets go of it).
    const startLock = holdStartLock(dbFile);
    if (startLock.status === "busy") {
      const by = startLock.holderPid ? ` (PID ${startLock.holderPid})` : "";
      console.log(`\n  Another start of PPM is already in progress${by}. Exiting.\n`);
      process.exit(1);
    }
    if (startLock.status === "error") console.warn(`  ⚠  Could not take the start lock (${startLock.message}); starting anyway.`);

    // A supervisor status.json does not name still holds this database (the second tree of
    // 09/12/2026, which `ppm stop` could not see): starting would make a second PPM.
    {
      const { processLockHeld } = await import("../services/process-lock.ts");
      const { SUPERVISOR_LOCK_WAIT_MS } = await import("../services/ppm-instance-locks.ts");
      const recorded = (): { supervisorPid?: unknown; state?: unknown } => {
        try { return JSON.parse(readFileSync(statusFile, "utf-8")); } catch { return {}; }
      };
      const unnamed = () => {
        const sup = processLockHeld(supervisorLockPath(dbFile));
        return sup.held && (sup.holderPid === null || sup.holderPid !== recorded().supervisorPid) ? sup : null;
      };
      // A supervisor just stopped (`ppm down && ppm start`) or just handed over in a self-replace
      // is gone, or named in status.json, within moments.
      let sup = unnamed();
      for (const until = Date.now() + SUPERVISOR_LOCK_WAIT_MS; sup && Date.now() < until;) {
        await Bun.sleep(500);
        sup = unnamed();
      }
      if (sup && recorded().state === "upgrading") {
        console.log(`\n  PPM is being upgraded (new supervisor${sup.holderPid ? ` PID ${sup.holderPid}` : ""}). Check 'ppm status' in a moment.\n`);
        process.exit(0);
      }
      if (sup) {
        console.error(`\n  ✗  A PPM supervisor${sup.holderPid ? ` (PID ${sup.holderPid})` : ""} is already running on ${dbFile}, but status.json does not name it.`);
        console.error(`     Starting another would run PPM twice on one database. 'ppm stop --kill' stops it too.\n`);
        process.exit(1);
      }
    }

    // ── Check for existing supervisor ──────────────────────────────────
    if (existsSync(statusFile)) {
      try {
        const status = JSON.parse(readFileSync(statusFile, "utf-8"));
        const supervisorPid = status.supervisorPid as number;

        if (supervisorPid) {
          try {
            process.kill(supervisorPid, 0); // throws if dead
            // A pid the OS gave to another program since (status.json outlives its run, a reboot
            // with Fast Startup included) is a dead supervisor, not a running PPM.
            const { recordedProcesses, writtenAt } = await import("../services/supervisor-watchdog/recorded-pid.ts");
            if (!(await recordedProcesses([supervisorPid], writtenAt(statusFile))).has(supervisorPid)) {
              throw new Error(`PID ${supervisorPid} is no longer the recorded supervisor`);
            }
            if (!!status.minimalMode !== !!options.minimal) {
              console.error(`  PPM is already running in ${status.minimalMode ? "minimal" : "full"} mode.`);
              console.error(`  To change mode, run: ppm down && ppm start${options.minimal ? " --minimal" : ""}`);
              // Exit, like "already running" below: what the start set up so far keeps the process alive.
              process.exit(1);
            }

            // Supervisor is alive — handle based on state
            const state = status.state as string;
            const runningVersion = status.serverVersion as string;

            // Helper: send signal (Unix) or write command file (Windows)
            const signalSupervisor = (signal: "SIGUSR1" | "SIGUSR2", cmdAction?: string) => {
              if (process.platform === "win32") {
                const cmdFile = resolve(ppmDir, ".supervisor-cmd");
                const action = cmdAction ?? (signal === "SIGUSR1" ? "upgrade" : "restart");
                writeFileSync(cmdFile, JSON.stringify({ action }));
              } else {
                process.kill(supervisorPid, signal);
              }
            };

            if (state === "stopped") {
              console.log("  Supervisor is alive (stopped state). Resuming server...");
              if (runningVersion !== VERSION) {
                console.log(`  Upgrading: ${runningVersion} -> ${VERSION}`);
                signalSupervisor("SIGUSR1");
                await waitForNewSupervisor(statusFile, supervisorPid);
              } else {
                // resume is a lifecycle action and outranks a pending retunnel
                // (writeCmd overwrites it), so `false` here means a genuinely
                // different lifecycle command is already queued.
                if (!writeCmd("resume")) {
                  console.log("  Warning: another supervisor command is already pending; resume may be delayed.");
                }
                signalSupervisor("SIGUSR2", "resume");
                await waitForServerReady(statusFile, port);
              }
              return;
            }

            if (state === "running") {
              if (runningVersion !== VERSION) {
                console.log(`  Supervisor running (v${runningVersion}). Upgrading to v${VERSION}...`);
                signalSupervisor("SIGUSR1");
                await waitForNewSupervisor(statusFile, supervisorPid);
              } else {
                console.log(`\n  PPM is already running (PID: ${supervisorPid}).`);
                console.log(`  Use 'ppm restart' to reload or 'ppm stop' first.\n`);
                process.exit(0);
              }
              return;
            }

            if (state === "paused") {
              console.log("  Supervisor is paused (max restarts). Sending resume...");
              if (!writeCmd("resume")) {
                console.log("  Warning: another supervisor command is already pending; resume may be delayed.");
              }
              signalSupervisor("SIGUSR2", "resume");
              await waitForServerReady(statusFile, port);
              return;
            }

            if (state === "upgrading") {
              console.log("  Supervisor is currently upgrading. Please wait...");
              process.exit(0);
            }
          } catch {
            // Supervisor PID is dead, continue with fresh start
          }
        }
      } catch {}
    }

    // ── Kill leftover processes from a previous run (stale status.json) ──
    // Runs BEFORE the port check: a crashed/dead supervisor can leave an
    // orphaned server alive, and its inherited listening-socket handle keeps
    // the port bound. Reaping it here frees the port so the new server binds.
    // Both supervisorPid AND pid are tree-killed — a dead supervisor entry must
    // not stop us from reaping a still-alive orphaned server (the common case
    // after an interrupted upgrade self-replace).
    // The tunnel and the edge are not on that list: detached, they outlive a dead supervisor still
    // serving the public URL and port, and the new supervisor adopts them (leftover-recovery.ts).
    let prevRun: Record<string, unknown> = {};
    // "Alive" means still the process the record names: a pid reused since is someone else's.
    let recorded = new Set<number>();
    const isAlive = (pid: number) => recorded.has(pid);
    if (existsSync(statusFile)) {
      try {
        prevRun = JSON.parse(readFileSync(statusFile, "utf-8"));
        const { recordedProcesses, writtenAt } = await import("../services/supervisor-watchdog/recorded-pid.ts");
        const recordedPids = (["supervisorPid", "pid", "tunnelPid", "edgePid"] as const)
          .map((k) => prevRun[k]).filter((p): p is number => typeof p === "number" && p > 0);
        recorded = await recordedProcesses(recordedPids, writtenAt(statusFile));
        const { killProcessTree } = await import("../services/windows-process-tree.ts");
        const { leftoverPidsToKill } = await import("../services/supervisor-watchdog/leftover-recovery.ts");
        const { statSync } = await import("node:fs");
        const { uptime } = await import("node:os");
        const leftovers = leftoverPidsToKill(prevRun, isAlive, {
          bootAt: Date.now() - uptime() * 1000,
          statusWrittenAt: statSync(statusFile).mtimeMs,
        });
        for (const p of leftovers.pids) killProcessTree(p);
        if (leftovers.tunnel !== null) {
          // Only PPM's own cloudflared: a tunnel pid from a stopped run may since name another program.
          const { isCloudflaredPid } = await import("../services/tunnel-registry.service.ts");
          if (await isCloudflaredPid(leftovers.tunnel)) killProcessTree(leftovers.tunnel);
        }
      } catch {}
    }

    // ── Check port availability (retry up to 5x for upgrade race) ──────
    const checkPort = () => new Promise<boolean>((resolve) => {
      const net = require("node:net") as typeof import("node:net");
      const tester = net.createServer()
        .once("error", (err: NodeJS.ErrnoException) => resolve(err.code === "EADDRINUSE"))
        .once("listening", () => tester.close(() => resolve(false)))
        .listen(port, host);
    });

    let portInUse = await checkPort();
    if (portInUse) {
      const { findPortListenerPid } = await import("../services/windows-process-tree.ts");
      const { edgeHoldsPort } = await import("../services/supervisor-watchdog/leftover-recovery.ts");
      if (edgeHoldsPort(prevRun, isAlive, findPortListenerPid(port))) {
        console.log(`  Port ${port} is held by the previous run's edge forwarder (PID ${prevRun.edgePid}) — keeping it for the new supervisor`);
        portInUse = false;
      }
    }
    if (portInUse && process.platform === "win32") {
      // Orphaned server descendants from a previous run may hold an inherited
      // handle to this port's listening socket (zombie port). Reap them first.
      const { reapTrackedDescendants } = await import("../services/windows-process-tree.ts");
      const reaped = await reapTrackedDescendants((m) => console.warn(`  ${m}`));
      if (reaped > 0) {
        await Bun.sleep(500);
        portInUse = await checkPort();
      }
    }
    if (portInUse) {
      // Retry — port may still be releasing after supervisor self-replace
      for (let attempt = 1; attempt <= 4; attempt++) {
        console.warn(`Port ${port} in use, retrying in 1s (${attempt}/4)`);
        await Bun.sleep(1000);
        portInUse = await checkPort();
        if (!portInUse) break;
      }
    }

    // Windows: still stuck — identify the real listener and recover. The
    // tracked-descendant snapshot can miss an orphan (spawned after the last
    // snapshot, or with a broken parent chain), so resolve the holder directly.
    if (portInUse && process.platform === "win32") {
      const { findPortListenerPid, isPpmProcess, killProcessTree } =
        await import("../services/windows-process-tree.ts");
      const holderPid = findPortListenerPid(port);
      let holderAlive = false;
      if (holderPid > 0) { try { process.kill(holderPid, 0); holderAlive = true; } catch {} }

      if (holderPid > 0 && holderAlive && isPpmProcess(holderPid)) {
        // Alive, but a stale PPM orphan — safe to reclaim the port.
        console.warn(`  ⚠  Port ${port} held by stale PPM process (PID: ${holderPid}) — reclaiming.`);
        killProcessTree(holderPid);
        await Bun.sleep(800);
        portInUse = await checkPort();
      } else if (holderPid > 0 && !holderAlive) {
        // Zombie socket from a dead process — Windows won't release it.
        // Auto-find a free port nearby so the user isn't stuck.
        console.warn(`  ⚠  Port ${port} held by dead process (PID: ${holderPid}) — zombie socket.`);
        const origPort = port;
        for (let candidate = port + 1; candidate <= port + 20; candidate++) {
          const candidateInUse = await new Promise<boolean>((resolve) => {
            const net = require("node:net") as typeof import("node:net");
            const tester = net.createServer()
              .once("error", (err: NodeJS.ErrnoException) => resolve(err.code === "EADDRINUSE"))
              .once("listening", () => tester.close(() => resolve(false)))
              .listen(candidate, host);
          });
          if (!candidateInUse) { port = candidate; break; }
        }
        if (port === origPort) {
          console.error(`\n  ✗  Port ${port} is blocked by a zombie socket and no nearby port is free.`);
          console.error(`     Run PowerShell as Admin: netsh int tcp reset   (then restart)\n`);
          process.exit(1);
        }
        console.warn(`     Auto-selected port ${port} instead.`);
        portInUse = false;
      }
    }

    if (portInUse) {
      console.error(`\n  ✗  Port ${port} is already in use.`);
      console.error(`     Run 'ppm stop' first or use a different port with --port.\n`);
      process.exit(1);
    }

    // Pre-download cloudflared when this start will run a tunnel (so the supervisor doesn't need
    // to). With `tunnel.enabled` off nothing runs it, so nothing is downloaded; switching the
    // tunnel on later downloads it then (`spawnTunnel` in the supervisor).
    const { tunnelSharingWanted } = await import("../services/named-tunnel/named-tunnel-config.ts");
    if (tunnelSharingWanted(options.share, configService.get("tunnel"))) {
      console.log("  Ensuring cloudflared is available...");
      const { ensureCloudflared } = await import("../services/cloudflared.service.ts");
      await ensureCloudflared();
    }

    // ── Try starting via system service manager ──────────────────────────
    // Linux: when autostart was previously enabled, start via systemd so it
    // restarts the supervisor on crash (Restart=always). macOS: always via
    // launchd — a supervisor spawned directly from a Terminal window is
    // SIGTERMed by Terminal.app when that window closes, even after setsid.
    // See shouldStartViaService().
    let startedViaService = false;
    let serviceStartError: string | null = null;
    // A previous run's status.json still names its (dead) supervisor. The
    // service-start poll below must wait for a *new* supervisorPid, or it
    // accepts the stale entry before launchd/systemd has spawned anything.
    let prevSupervisorPid: number | null = null;
    try {
      prevSupervisorPid = JSON.parse(readFileSync(statusFile, "utf-8")).supervisorPid ?? null;
    } catch {}
    {
      const { getAutoStartStatus, enableAutoStart, shouldStartViaService } =
        await import("../services/autostart-register.ts");
      const { isIsolatedPpmHome } = await import("../services/ppm-dir.ts");
      if (shouldStartViaService(process.platform, getAutoStartStatus(), isIsolatedPpmHome())) {
        try {
          // Regenerates the unit/plist in case config changed (port, share, …)
          await enableAutoStart({ port, host, share: !!options.share, profile: options.profile, minimal: !!options.minimal });
          startedViaService = true;
        } catch (err) {
          serviceStartError = err instanceof Error ? err.message : String(err);
        }
      }
    }

    // ── Spawn supervisor directly (fallback or first run) ────────────────
    const isCompiledBin = isCompiledBinary();
    const logFile = resolve(ppmDir, "ppm.log");
    const logFd = openSync(logFile, "a");
    const supervisorScript = resolve(import.meta.dir, "..", "services", "supervisor.ts");

    let supervisorPid: number;

    if (startedViaService) {
      // Supervisor was started by systemd/launchd — read PID from status.json
      supervisorPid = 0; // will be read from status.json below
    } else if (process.platform === "win32") {
      const superviseArgs = [
        "__supervise__", String(port), host,
        options.profile ?? "",
      ];
      if (options.share) superviseArgs.push("--share");
      if (options.minimal) superviseArgs.push("--minimal");
      while (superviseArgs.length > 1 && superviseArgs[superviseArgs.length - 1] === "") superviseArgs.pop();

      // Never ppm.log itself: `-RedirectStandardOutput` opens its target with
      // truncate, not append, so every `ppm start` wiped the whole log since the
      // last rotation — and the handle it holds writes at its own offset, over
      // lines the supervisor and server append. The supervisor's `log()` and the
      // descriptor it hands the server already append everything to ppm.log;
      // this file only catches the supervisor's raw console output.
      // The new capture truncates the old one: keep it as .err.log.1, the only place a
      // supervisor that died without a log line (a panic, out of memory) left its reason.
      keepPreviousCapture(logFile.replace(/\.log$/, ".err.log"));
      const winArgs = isCompiledBin ? superviseArgs : ["run", supervisorScript, ...superviseArgs];
      // The PID comes back through a file: a pipe would be inherited by the supervisor and keep
      // this command waiting for as long as PPM runs (`windows-detached-start.ts`).
      const { startDetachedOnWindows } = await import("../services/windows-detached-start.ts");
      const outLog = logFile.replace(/\.log$/, ".out.log");
      const errLog = logFile.replace(/\.log$/, ".err.log");
      const started = startDetachedOnWindows({ exe: process.execPath, args: winArgs, stdoutPath: outLog, stderrPath: errLog });
      if ("error" in started) {
        console.error("  ✗  Failed to start supervisor on Windows.");
        console.error(`     ${started.error}`);
        process.exit(1);
      }
      supervisorPid = started.pid;
    } else {
      const superviseArgs = [
        "__supervise__", String(port), host,
        options.profile ?? "",
      ];
      if (options.share) superviseArgs.push("--share");
      if (options.minimal) superviseArgs.push("--minimal");
      while (superviseArgs.length > 1 && superviseArgs[superviseArgs.length - 1] === "") superviseArgs.pop();

      const cmd = isCompiledBin
        ? [process.execPath, ...superviseArgs]
        : [process.execPath, "run", supervisorScript, ...superviseArgs];
      const child = Bun.spawn({
        cmd,
        stdio: ["ignore", logFd, logFd],
        env: process.env,
      });
      child.unref();
      supervisorPid = child.pid;
    }

    // Wait for supervisor to start server child (poll status.json for pid)
    const startWait = Date.now();
    let serverPid: number | null = null;
    while (Date.now() - startWait < 10_000) {
      await Bun.sleep(500);
      // Check if server PID appeared in status.json
      try {
        const data = JSON.parse(readFileSync(statusFile, "utf-8"));
        // Ignore the previous run's stale entry (see prevSupervisorPid): a service
        // start must see a new supervisorPid, a direct spawn must see its own.
        const fresh = startedViaService
          ? data.supervisorPid !== prevSupervisorPid
          : data.supervisorPid === supervisorPid;
        if (data.pid && data.supervisorPid && fresh) {
          // Update supervisorPid if started via service (was 0 initially)
          if (!supervisorPid) supervisorPid = data.supervisorPid;
          serverPid = data.pid;
          break;
        }
      } catch {}
      // Check supervisor is still alive (skip if PID unknown from service start)
      if (supervisorPid) {
        try { process.kill(supervisorPid, 0); } catch {
          console.error("  ✗  Supervisor exited immediately after start.");
          console.error("     Check logs: ppm logs");
          process.exit(1);
        }
      }
    }

    if (!serverPid) {
      console.error("  ✗  Server did not start within 10 seconds.");
      console.error("     Check logs: ppm logs");
      if (startedViaService) {
        console.error("     launchd/systemd is still supervising it — check 'ppm status' shortly.");
      }
      if (supervisorPid) { try { process.kill(supervisorPid); } catch {} }
      process.exit(1);
    }

    // Read final status for share URL
    let shareUrl: string | null = null;
    if (options.share) {
      // Give tunnel a bit more time to establish
      const tunnelWait = Date.now();
      while (Date.now() - tunnelWait < 35_000) {
        await Bun.sleep(500);
        try {
          const data = JSON.parse(readFileSync(statusFile, "utf-8"));
          if (data.shareUrl) { shareUrl = data.shareUrl; break; }
        } catch {}
      }
      if (!shareUrl) console.warn("  ⚠  Tunnel started but URL not detected yet. Check: ppm status");
    }

    if (options.minimal) console.log("  Mode: minimal (chat + editor)");
    // The supervisor and server it just started run on this same Bun; a leaking one is otherwise
    // only a WARN line in ppm.log that nobody running from source reads.
    const { bunRuntimeAdvisory } = await import("../services/bun-runtime-advisory.ts");
    const runtimeAdvisory = isCompiledBin ? null : bunRuntimeAdvisory();
    if (runtimeAdvisory) console.warn(`  ⚠  ${runtimeAdvisory}\n`);
    console.log(`  Supervisor started (PID: ${supervisorPid}, server PID: ${serverPid})\n`);
    console.log(`  ➜  Local:   http://localhost:${port}/`);
    if (shareUrl) {
      console.log(`  ➜  Share:   ${shareUrl}`);
      // The quick-tunnel URL rotates on every restart. Point users at the cloud
      // alias, which stays stable — but only if they haven't linked already.
      const { getCloudDevice } = await import("../services/cloud.service.ts");
      if (!getCloudDevice()) {
        console.log(`  ➜  Cloud:   not linked — run 'ppm cloud login' to set up a permanent link`);
      }
      if (!configService.get("auth").enabled) {
        console.log(`\n  ⚠  Warning: auth is disabled — your IDE is publicly accessible!`);
        console.log(`     Enable auth: run 'ppm config set auth.enabled true' or restart without --share.`);
      }
      const qr = await import("qrcode-terminal");
      console.log();
      qr.generate(shareUrl, { small: true });
    }

    // Auto-enable system service (systemd/launchd) for boot resilience.
    // Also regenerates a stale unit file (missing Type=notify) so users who
    // upgrade past the v0.13 → v0.14 systemd cgroup fix get the new unit
    // picked up on next `systemctl --user restart ppm.service` / reboot.
    try {
      const { getAutoStartStatus, enableAutoStart, isAutoStartUnitStale, loadMetadata } = await import("../services/autostart-register.ts");
      const status = getAutoStartStatus();
      const stale = status.enabled && isAutoStartUnitStale();
      if (startedViaService) {
        console.log(`  ✓  Running under ${status.platform} — survives terminal close, restarts on crash. Disable: ppm autostart disable`);
      } else if (serviceStartError) {
        // Fell back to a direct spawn (enableAutoStart removed its plist on
        // failure): do not claim auto-restart — the supervisor is owned by
        // this shell and dies with it.
        console.warn(`  ⚠  Could not start via service manager: ${serviceStartError}`);
        console.warn(`     Started directly instead — PPM will stop when this terminal window closes.`);
        console.warn(`     Fix: ppm stop && ppm autostart enable`);
      } else if (!status.enabled || stale || !!loadMetadata()?.config.minimal !== !!options.minimal) {
        const autoConfig = {
          port, host,
          share: !!options.share,
          profile: options.profile,
          minimal: !!options.minimal,
        };
        // skipStart: supervisor is already running from direct spawn above
        await enableAutoStart(autoConfig, { skipStart: true });
        if (stale) {
          console.log(`  ↻  Auto-restart config migrated (Type=notify). Run 'systemctl --user restart ppm.service' to apply.`);
        } else {
          console.log(`  ✓  Auto-restart enabled (${status.platform}). Disable: ppm autostart disable`);
        }
      }
    } catch {}

    console.log(`  Commands:`);
    console.log(`    ppm restart   Reload config (keeps tunnel URL)`);
    console.log(`    ppm stop      Stop server & tunnel`);
    console.log(`    ppm logs -f   Follow server logs`);
    console.log();

    process.exit(0);
  }
}

// Internal entry point for daemon child process
if (process.argv.includes("__serve__")) {
  const idx = process.argv.indexOf("__serve__");
  const port = parseInt(process.argv[idx + 1] ?? "8080", 10);
  const host = process.argv[idx + 2] ?? "0.0.0.0";
  const profileRaw = process.argv[idx + 3];
  const profileArg = profileRaw && profileRaw !== "_" && !profileRaw.startsWith("--") ? profileRaw : undefined;

  // Set DB profile for daemon child
  const { setDbProfile } = await import("../services/db.service.ts");
  if (profileArg) {
    setDbProfile(profileArg);
  }

  await setupLogFile();
  // Windows: without this every child — the Claude CLI, codex, git — keeps a copy of every
  // browser connection open at spawn time, and the server's close of one never reaches the
  // browser (see the module). `bun dev:server` and source installs start here directly.
  (await import("../services/windows-socket-inheritance.ts")).installSpawnHandleGuard();
  // Before any child is spawned (they inherit it). The supervisor raises its own first,
  // so this only fires for a server started some other way.
  {
    const { logPriorityRaise } = await import("../services/process-priority.ts");
    const { createLogger } = await import("../services/logger.ts");
    const priorityLog = createLogger("priority");
    await logPriorityRaise("server", (m) => priorityLog.warn(m));
  }
  configService.load();
  await followLogLevelConfig();
  // Before anything can start a chat turn: the next start compares against this run's start.
  const { noteServerStart, noteServerStop } = await import("../services/restart-news/restart-news-run.ts");
  noteServerStart();
  (await import("../services/memory-diagnostics.ts")).startMemoryDiagnostics();

  // Register CLI providers (cursor, codex) for the daemon/__serve__ runtime.
  // Synchronous SDK providers self-register on import; CLI providers need an
  // availability probe, so they must be bootstrapped here too — not only in
  // startServer(), which the __serve__ entry does not call.
  try {
    const { bootstrapProviders, providerRegistry } = await import("../providers/registry.ts");
    await bootstrapProviders();
    codexCleanupRef = () => {
      try {
        (providerRegistry.get("codex") as { cleanupAll?: () => void } | undefined)?.cleanupAll?.();
      } catch { /* ignore */ }
    };
  } catch (e) {
    console.warn("[serve] provider bootstrap failed:", (e as Error).message);
  }

  // Low-memory warnings and releasing quiet chats' subprocesses, on every watchdog reading.
  void import("../services/memory-guard/memory-guard.service.ts")
    .then(({ startMemoryGuard }) => startMemoryGuard())
    .catch((e) => console.warn("[serve] memory guard failed to start:", (e as Error).message));

  // Each chat's commands run in a systemd slice of the chat's own, so what a chat leaves running
  // can be stopped once it is idle. Not awaited: the probe takes ~10 ms, and a CLI spawned before
  // it settles merely goes untracked.
  void (async () => {
    const { initChatSessionProcesses } = await import("../services/chat-session-processes/session-processes.service.ts");
    const { getDbPath } = await import("../services/db.service.ts");
    const { leftoverIdleMinutes } = await import("../shared/leftover-processes.ts");
    await initChatSessionProcesses({ dbPath: getDbPath(), idleMinutes: () => leftoverIdleMinutes(configService.get("ai")) });
  })().catch((e) => serveLog.warn(`chat process tracking did not start: ${(e as Error).message}`));

  // Sync externally-started tunnel URL + PID into tunnelService
  // so GET /api/tunnel reflects the correct state and Share button doesn't start a duplicate.
  // Also write server version to status.json so supervisor heartbeat reports the actual running version.
  try {
    const { resolve: r } = await import("node:path");
    const { readFileSync: rf, writeFileSync: wf, renameSync: rn } = await import("node:fs");
    const { getPpmDir: gd } = await import("../services/ppm-dir.ts");
    const statusFile = r(gd(), "status.json");
    const status = JSON.parse(rf(statusFile, "utf-8"));
    // Write running server version — source of truth for heartbeat
    status.serverVersion = VERSION;
    // Atomic write: tmp + rename to avoid cross-process partial-read races
    const tmp = statusFile + ".tmp." + process.pid;
    wf(tmp, JSON.stringify(status));
    rn(tmp, statusFile);
    if (status.shareUrl) {
      const { tunnelService } = await import("../services/tunnel.service.ts");
      if (status.tunnelPid) tunnelService.setExternalPid(status.tunnelPid);
      tunnelService.setExternalUrl(status.shareUrl);
    }
  } catch { /* status.json missing or no shareUrl — normal */ }

  // Auto-cleanup old proxy request logs (30-day retention): on startup + daily
  if (!isMinimalMode()) {
    const { cleanupOldProxyRequests } = await import("../services/db.service.ts");
    const runProxyCleanup = () => {
      try {
        const deleted = cleanupOldProxyRequests(30);
        if (deleted > 0) console.log(`[proxy] cleaned up ${deleted} proxy request logs older than 30 days`);
      } catch (e) {
        console.error(`[proxy] cleanup failed: ${(e as Error).message}`);
      }
    };
    runProxyCleanup();
    setInterval(runProxyCleanup, 24 * 60 * 60 * 1000);
  }

  // Same idea for the SQL audit log, but the limits are user-configurable.
  // Skipped when the audit database was never created — no queries have run yet.
  if (!isMinimalMode()) {
    const { existsSync } = await import("node:fs");
    const { getAuditDbPath } = await import("../services/query-audit/query-audit-db.ts");
    const { cleanupQueryAudit } = await import("../services/query-audit/query-audit-cleanup.ts");

    const runCleanup = () => {
      if (!existsSync(getAuditDbPath())) return;
      try {
        const { retention_days, max_size_mb } = configService.get("query_audit");
        const { deletedByAge, deletedBySize, freedBytes } = cleanupQueryAudit(retention_days, max_size_mb);
        const removed = deletedByAge + deletedBySize;
        if (removed > 0) {
          console.log(`[query-audit] pruned ${removed} entries (${(freedBytes / 1024 / 1024).toFixed(1)} MB freed)`);
        }
      } catch (e) {
        console.error(`[query-audit] cleanup failed: ${(e as Error).message}`);
      }
    };

    runCleanup();
    setInterval(runCleanup, 24 * 60 * 60 * 1000);
  }

  // Same again for the session trace: age, then size. Skipped until something has been traced.
  {
    const { existsSync } = await import("node:fs");
    const { getTraceDbPath } = await import("../services/session-trace/session-trace-db.ts");
    const { cleanupSessionTrace } = await import("../services/session-trace/session-trace-cleanup.ts");

    const runTraceCleanup = () => {
      if (!existsSync(getTraceDbPath())) return;
      try {
        const { retention_days, max_size_mb } = configService.get("session_trace");
        const { deletedByAge, deletedBySize, freedBytes } = cleanupSessionTrace(retention_days, max_size_mb);
        const removed = deletedByAge + deletedBySize;
        if (removed > 0) {
          console.log(`[session-trace] pruned ${removed} rows (${(freedBytes / 1024 / 1024).toFixed(1)} MB freed)`);
        }
      } catch (e) {
        console.error(`[session-trace] cleanup failed: ${(e as Error).message}`);
      }
    };

    runTraceCleanup();
    setInterval(runTraceCleanup, 24 * 60 * 60 * 1000);
  }

  // A session's file "befores" (the review's left side) go with the session, or after a
  // month without a new capture for one nobody deleted.
  {
    const { pruneSessionBaselines } = await import("../services/session-file-baselines/session-file-baselines.service.ts");
    const runBaselinePrune = () => {
      try {
        const removed = pruneSessionBaselines();
        if (removed > 0) console.log(`[session-baselines] pruned ${removed} sessions`);
      } catch (e) {
        console.error(`[session-baselines] prune failed: ${(e as Error).message}`);
      }
    };
    runBaselinePrune();
    setInterval(runBaselinePrune, 24 * 60 * 60 * 1000);
  }

  // Import/Export's files of servers that are no longer running: no job or upload names them any more.
  if (!isMinimalMode()) {
    const { wipeImpExpFiles } = await import("../services/database/impexp/impexp-files.ts");
    void wipeImpExpFiles();
  }

  // On Windows the supervisor reaps the previous server's whole process tree
  // before respawning, so the port is released cleanly. A lingering bind can
  // still appear for a moment during an upgrade handoff, so wait for it to
  // free instead of moving to a different port — shifting would split-brain
  // the tunnel and supervisor, which still target the original port (this was
  // the recurring "dies after upgrade" failure on Windows).
  if (process.platform === "win32") {
    const isPortInUse = () => new Promise<boolean>((resolve) => {
      const net = require("node:net") as typeof import("node:net");
      const tester = net.createServer()
        .once("error", (e: NodeJS.ErrnoException) => resolve(e.code === "EADDRINUSE"))
        .once("listening", () => tester.close(() => resolve(false)))
        .listen(port, host);
    });
    const deadline = Date.now() + 10_000;
    while (await isPortInUse()) {
      if (Date.now() > deadline) {
        serveLog.fatal(
          `Port ${port} is still in use after waiting 10s — exiting. A stale process may be holding it: ` +
          `run 'ppm stop', then start again. If it persists, run PowerShell as Admin: netsh int tcp reset (then restart).`,
        );
        process.exit(1); // supervisor will back off and respawn on the same port
      }
      console.warn(`[serve] Port ${port} still releasing, waiting...`);
      await Bun.sleep(250);
    }
  }

  const server = listenOrExit(host, port, () => Bun.serve({
    port,
    hostname: host,
    fetch(req, server) {
      const url = new URL(req.url);

      if (url.pathname === "/ws/health") {
        const upgraded = server.upgrade(req, { data: { type: "health" } });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      // Sockets only: an HTTP route falls through to the Hono middleware, whose JSON
      // error is what the browser's api-client can show.
      if (url.pathname.startsWith("/ws/") && isMinimalMode() && isMinimalPathDisabled(url.pathname)) {
        return new Response("Unavailable in minimal mode", { status: 403 });
      }

      // Every socket except the health probe is authenticated at upgrade time.
      // Browsers cannot send headers on a WebSocket handshake, so the session
      // token travels as `?token=`; the terminal socket in particular hands out
      // a shell, so an unauthenticated upgrade must never reach the handlers.
      if (url.pathname.startsWith("/ws/") && !isWsUpgradeAuthorized(url)) {
        wsLog.warn(`Refused ${url.pathname}: unauthorized`);
        return new Response("Unauthorized", { status: 401 });
      }

      if (url.pathname === "/ws/global") {
        // App-wide event bus: owns file watching + cross-cutting broadcasts, so
        // they no longer depend on a chat tab being mounted. The token is
        // snapshotted here — not re-read from config on every push — so the
        // agent-transcript hub can tell a long-lived socket apart from one
        // whose password/token has since been rotated.
        const authConfig = configService.get("auth");
        const token = authConfig.enabled ? (url.searchParams.get("token") ?? null) : null;
        const upgraded = server.upgrade(req, { data: globalSocketData(url, token) });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      if (url.pathname === "/ws/extensions") {
        const upgraded = server.upgrade(req, { data: { type: "extensions" } });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      if (url.pathname === "/ws/remote-desktop") {
        // Explicit branch so this socket can never fall through to the terminal (shell)
        // handler's default case. Feature flag + `auth.enabled` are re-checked here
        // independently of `isWsUpgradeAuthorized` above, which returns true unconditionally
        // when PPM auth is disabled — a live keyboard/mouse channel must not inherit that.
        if (!isRemoteDesktopEnabled()) return new Response("Not Found", { status: 404 });
        if (!configService.get("auth").enabled) {
          wsLog.warn(`Refused ${url.pathname}: PPM authentication is disabled`);
          return new Response("Forbidden: remote desktop requires PPM authentication to be enabled", { status: 403 });
        }
        const upgraded = server.upgrade(req, { data: { type: "remote-desktop" } });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      if (url.pathname === "/ws/console-host-relay") {
        // Explicit branch: a byte pipe to the desktop service must never fall through to the
        // terminal handler, and must not inherit "auth disabled = open" from the check above.
        const refusal = consoleHostRelayUpgradeRefusal(url);
        if (refusal) {
          wsLog.warn(`Refused ${url.pathname}: ${refusal.status}`);
          return refusal;
        }
        const upgraded = server.upgrade(req, { data: { type: "console-host-relay" } });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      if (url.pathname === "/ws/web-browser") {
        // Explicit branch, like Remote Desktop's: a socket that drives a browser carrying this
        // host's IP and logins must never fall through to another handler, and must not inherit
        // "auth disabled = open" from `isWsUpgradeAuthorized`.
        const refusal = checkWebBrowserAccess(req);
        if (refusal) {
          wsLog.warn(`Refused ${url.pathname}: ${refusal.code}`);
          return new Response(`Forbidden: ${refusal.message}`, { status: refusal.status });
        }
        const upgraded = server.upgrade(req, { data: { type: "web-browser", isPublic: isPublicWebBrowserRequest(req) } });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      if (url.pathname === "/ws/android") {
        // Same shape and the same reasoning as the remote-desktop branch above: an explicit
        // branch so this can never fall through to the terminal (shell) handler, with the flag
        // and `auth.enabled` re-checked independently of `isWsUpgradeAuthorized`, which returns
        // true unconditionally when PPM auth is disabled.
        if (!isAndroidEmulatorEnabled()) return new Response("Not Found", { status: 404 });
        if (!configService.get("auth").enabled) {
          wsLog.warn(`Refused ${url.pathname}: PPM authentication is disabled`);
          return new Response("Forbidden: android emulator control requires PPM authentication to be enabled", { status: 403 });
        }
        const upgraded = server.upgrade(req, { data: { type: "android" } });
        if (upgraded) return undefined;
        return upgradeFailed(url);
      }

      if (url.pathname.startsWith("/ws/project/")) {
        const parts = url.pathname.split("/");
        const projectName = decodeURIComponent(parts[3] ?? "");
        const wsType = parts[4] ?? "";
        const id = parts[5] ?? "";

        if (wsType === "terminal") {
          // Optional start directory (explorer "Open in Terminal"); validated in the handler.
          const cwd = url.searchParams.get("cwd") ?? undefined;
          const upgraded = server.upgrade(req, {
            data: { type: "terminal", id, projectName, cwd },
          });
          if (upgraded) return undefined;
          return upgradeFailed(url);
        }

        if (wsType === "chat") {
          const upgraded = server.upgrade(req, { data: chatSocketData(id, projectName, url.searchParams) });
          if (upgraded) return undefined;
          return upgradeFailed(url);
        }

        if (wsType === "group") {
          const upgraded = server.upgrade(req, {
            data: { type: "group", groupId: id, projectName },
          });
          if (upgraded) return undefined;
          return upgradeFailed(url);
        }

        if (wsType === "lsp") {
          const upgraded = server.upgrade(req, {
            data: { type: "lsp", projectName },
          });
          if (upgraded) return undefined;
          return upgradeFailed(url);
        }
      }

      return app.fetch(req, server);
    },
    websocket: {
      idleTimeout: 960,
      sendPong: true,
      perMessageDeflate: false,
      open(ws: any) {
        const t = ws.data?.type;
        // The health probe opens one every few seconds for as long as PPM runs.
        if (t !== "health") {
          ws.data.openedAt = Date.now();
          wsLog.info(`Opened ${describeSocket(ws.data)}`);
        }
        if (t === "chat") chatWebSocket.open(ws);
        else if (t === "group") groupChatWebSocket.open(ws);
        else if (t === "extensions") extensionWebSocket.open(ws);
        else if (t === "global") globalWebSocket.open(ws);
        else if (t === "remote-desktop") remoteDesktopWebSocket.open(ws);
        else if (t === "console-host-relay") consoleHostRelayWebSocket.open(ws);
        else if (t === "web-browser") webBrowserWebSocket.open(ws);
        else if (t === "android") androidWebSocket.open(ws);
        else if (t === "terminal") terminalWebSocket.open(ws);
        else if (t === "lsp") lspWebSocket.open(ws);
        else ws.close(1008, "unknown socket type");
      },
      message(ws: any, msg: any) {
        const t = ws.data?.type;
        // Most handlers are async. A rejection nobody catches reaches the process handler as an
        // anonymous "Unhandled rejection" — no socket named, and counted toward the exit after
        // three in a minute — so each dispatch is caught here, with the socket it came from.
        const failed = (e: unknown) => wsLog.error(`Message handler failed on ${describeSocket(ws.data)}:`, e);
        try {
          let pending: unknown;
          if (t === "chat") pending = chatWebSocket.message(ws, msg);
          else if (t === "group") pending = groupChatWebSocket.message(ws, msg);
          else if (t === "extensions") pending = extensionWebSocket.message(ws, msg);
          else if (t === "global") pending = globalWebSocket.message(ws, msg);
          else if (t === "remote-desktop") pending = remoteDesktopWebSocket.message(ws, msg);
          else if (t === "console-host-relay") consoleHostRelayWebSocket.message(ws, msg);
          else if (t === "web-browser") pending = webBrowserWebSocket.message(ws, msg);
          else if (t === "android") pending = androidWebSocket.message(ws, msg);
          else if (t === "terminal") pending = terminalWebSocket.message(ws, msg);
          else if (t === "lsp") pending = lspWebSocket.message(ws, msg);
          if (pending instanceof Promise) pending.catch(failed);
        } catch (e) {
          failed(e);
        }
      },
      drain(ws: any) {
        // Only the relay pauses its source while a browser is behind; it resumes here.
        if (ws.data?.type === "console-host-relay") consoleHostRelayWebSocket.drain(ws);
      },
      close(ws: any, code: number, reason: string) {
        const t = ws.data?.type;
        if (t !== "health") {
          const secs = ws.data?.openedAt ? Math.round((Date.now() - ws.data.openedAt) / 1000) : 0;
          wsLog.info(`Closed ${describeSocket(ws.data)} code=${code}${reason ? ` reason=${reason}` : ""} after ${secs}s`);
        }
        if (t === "chat") chatWebSocket.close(ws);
        else if (t === "group") groupChatWebSocket.close(ws);
        else if (t === "extensions") extensionWebSocket.close(ws);
        else if (t === "global") globalWebSocket.close(ws);
        else if (t === "remote-desktop") remoteDesktopWebSocket.close(ws);
        else if (t === "console-host-relay") consoleHostRelayWebSocket.close(ws);
        else if (t === "web-browser") webBrowserWebSocket.close(ws);
        else if (t === "android") androidWebSocket.close(ws);
        else if (t === "terminal") terminalWebSocket.close(ws);
        else if (t === "lsp") lspWebSocket.close(ws);
      },
    } as Parameters<typeof Bun.serve>[0] extends { websocket?: infer W } ? W : never,
  }));

  // Child processes calling back into this server (the design MCP endpoint, the extension
  // host's fetch) need the port actually bound, which is not the configured one under the
  // supervisor (port 0). Recorded before anything below starts one of them.
  setServerListenAddress(Number(server.port), host);
  {
    // Pages in PPM's browser must never reach PPM itself, on any address of this machine.
    const { registerPpmOwnPort } = await import("../services/web-browser/ppm-own-ports.ts");
    registerPpmOwnPort(Number(server.port));
    const { installWebBrowserExitHook } = await import("../services/web-browser/browser-host.ts");
    installWebBrowserExitHook();
    // A server killed outright (supervisor health kill) runs no exit hook; on Windows its Chrome
    // keeps running with its DevTools port open. Kill it now rather than at the next browser start.
    void import("../services/web-browser/chrome-process.ts").then((m) => m.killOrphanChrome()).catch(() => {});
  }

  // Start background account token refresh in daemon child
  import("../services/account.service.ts").then(({ accountService }) => accountService.startAccountMaintenance()).catch((e) => {
    console.error("[accounts] Token maintenance failed to start:", e);
  });

  // Start background usage limit polling (every 5 min)
  import("../services/claude-usage.service.ts").then(({ startUsagePolling }) => startUsagePolling()).catch((e) => {
    console.error("[usage] Usage polling failed to start:", e);
  });

  // Watch how long the loop is unavailable for, and whose fault that is
  import("../services/event-loop-lag.ts").then(({ startLagMonitor }) => startLagMonitor()).catch((e) => {
    console.warn("[event-loop] Lag monitor failed to start:", e);
  });

  // Vault files no item names (a write or a move a crash cut short) are retired, never deleted:
  // the next database snapshot may still need them.
  import("../services/vault/vault-attachments.service.ts")
    .then(({ vaultAttachments }) => vaultAttachments.sweep())
    .catch((e) => console.error("[vault] file sweep failed:", (e as Error)?.message));

  let schedulerStop: (() => void) | null = null;
  if (!isMinimalMode()) {
    // Discover + activate enabled extensions
    import("../services/extension.service.ts").then(({ extensionService }) => extensionService.startup()).catch((e) => {
      console.error("[ExtService] Startup error:", e);
    });

    // Voice self-learning from the chat's own reading of a voice message ("Hiểu là: …")
    import("../services/voice-message/voice-chat-learning.ts")
      .then(({ startVoiceChatLearning }) => startVoiceChatLearning())
      .catch((e) => {
        console.error("[voice-learning] Startup error:", e);
      });

    // Voice replies: an answer to a voice message is also read aloud on this host (when switched on)
    import("./voice-reply-startup.ts")
      .then(({ startVoiceReplies }) => startVoiceReplies({ broadcast: broadcastGlobalEvent }))
      .catch((e) => {
        console.error("[voice-reply] Startup error:", e);
      });

    // PPM Assistant's hub: chat watches, and the Telegram bridge when it is switched on
    import("../services/assistant-hub/assistant-hub-startup.ts")
      .then(({ startAssistantHub }) => startAssistantHub())
      .catch((e) => {
        console.error("[assistant-telegram] Startup error:", e);
      });

    // Deferred cards (a script schedule waiting to be allowed in PPM): armed again, overdue ones expire
    import("../services/deferred-approvals/deferred-approvals-live.ts")
      .then(({ startDeferredApprovals }) => startDeferredApprovals())
      .catch((e) => {
        console.error("[deferred-approvals] Startup error:", e);
      });

    // PPM Tasks: daily history compaction (the store itself needs no startup)
    import("../services/ppm-tasks/ppm-tasks-startup.ts")
      .then(({ startPpmTasks }) => startPpmTasks())
      .catch((e) => {
        console.error("[ppm-tasks] Startup error:", e);
      });
    // A closed or deleted task takes its reminders with it.
    import("../services/task-reminders/task-reminder-cleanup.ts")
      .then(({ startTaskReminderCleanup }) => startTaskReminderCleanup())
      .catch((e) => {
        console.error("[scheduler] Task reminder cleanup failed to start:", e);
      });
    // ...and its changes pushed to every open PPM over /ws/global
    import("./ws/ppm-tasks-broadcast.ts")
      .then(({ startPpmTasksBroadcast }) => startPpmTasksBroadcast())
      .catch((e) => {
        console.error("[ppm-tasks] Broadcast startup error:", e);
      });

    // Start Jira watchers (non-blocking, cleanup on exit)
    import("../services/jira-watcher.service.ts")
      .then(({ jiraWatcherService }) => {
        // Reset zombie debug sessions from previous server run
        import("../services/jira-debug-session.service.ts").then(({ jiraDebugService }) => {
          jiraDebugService.init();
        }).catch((e) => {
          console.error("[jira] Resetting debug sessions left by the previous run failed:", e);
        });
        jiraWatcherService.startAll().catch((e) => {
          console.error("[jira] Failed to start watchers:", (e as Error).message);
        });
      })
      .catch((e) => {
        console.error("[jira] Watcher service failed to load:", e);
      });

    // Start scheduled-agents cron scheduler. Session-schedule delivery goes first: the scheduler
    // hands over fires still pending from before a restart as it starts, and they need a taker.
    import("../services/session-schedules/session-schedule-delivery.ts")
      .then(({ startSessionScheduleDelivery }) => startSessionScheduleDelivery())
      .catch((e) => {
        console.error("[scheduler] Session-schedule delivery failed to start:", e);
        return null;
      })
      .then(async (stopDelivery) => {
        const { schedulerService } = await import("../services/scheduler.service.ts");
        schedulerService.start();
        schedulerStop = () => {
          schedulerService.stop();
          stopDelivery?.();
        };
      })
      .catch((e) => {
        console.error("[scheduler] Startup error:", e);
      });

  }

  // Graceful shutdown: close the listening socket so the port is released
  const gracefulShutdown = (trigger: string) => {
    serveLog.info(`Shutting down (${trigger}) after ${Math.round(process.uptime())}s`);
    // First, while the database is surely still there: a run with no stop is read as a crash.
    try { noteServerStop(trigger); } catch {}
    try { schedulerStop?.(); } catch {}
    // Every open vault unlock ends with its key zeroed; a restart starts with both tiers locked.
    try { vaultGrants.lock(); } catch {}
    try { codexCleanupRef?.(); } catch {}
    // Language servers are long-lived children; most exit on stdin EOF, but a
    // resident rust-analyzer holding a crate graph is too expensive to leave
    // to chance. Synchronous because process.exit follows immediately.
    try { lspManager.killAllSync(); } catch {}
    // An MCP sign-in holds a Claude subprocess until it settles.
    try { mcpOAuthFlows.disposeAll(); } catch {}
    // Chats' commands and MCP servers run in scopes outside PPM's cgroup, so stopping PPM's unit
    // no longer takes them along.
    try { stopCommandScopesSync(); } catch {}
    try { server.stop(true); } catch {}
    process.exit(0);
  };
  process.on("SIGTERM", () => gracefulShutdown("SIGTERM"));
  process.on("SIGINT", () => gracefulShutdown("SIGINT"));

  // On Windows, SIGTERM maps to TerminateProcess — graceful handlers never fire.
  // Poll for a shutdown file written by the supervisor instead.
  if (process.platform === "win32") {
    const { getPpmDir: gd } = await import("../services/ppm-dir.ts");
    const { resolve: r } = await import("node:path");
    const { existsSync: ex, unlinkSync: ul } = await import("node:fs");
    const shutdownFile = r(gd(), ".server-shutdown");
    setInterval(() => {
      if (ex(shutdownFile)) {
        try { ul(shutdownFile); } catch {}
        gracefulShutdown("shutdown file");
      }
    }, 200);
  }

  // Where the `ppm` CLI finds this server, beside any other server on the same database. Under
  // the supervisor (port 0) the edge relays the network to this port, so the CLI's identity
  // check is answered on a loopback listener of its own (`cli-hello-listener.ts`).
  try {
    const { publishServerEndpoint } = await import("../services/server-endpoint-file.ts");
    const { getDbPath } = await import("../services/db.service.ts");
    const helloPort = port === 0 ? (await import("./cli-hello-listener.ts")).startCliHelloListener(Number(server.port)) : null;
    publishServerEndpoint({
      port: Number(server.port), host, dbFile: getDbPath(), version: VERSION, instanceId, ...(helloPort ? { helloPort } : {}),
    });
  } catch (e) {
    console.error(`[serve] Failed to publish the CLI endpoint file: ${e}`);
  }

  // The tailnet address (Settings → Remote Access → Tailscale) proxies to the port people reach PPM on.
  // tailscaled keeps it across restarts; this only puts it back if it went missing.
  setPpmPublicPort(port, Number(server.port));
  void ensureServiceOnStartup().catch((e) => console.warn(`[tailscale] ${e}`));

  // Publish the port we actually bound so the edge forwarder knows where to
  // send traffic. Only meaningful when the supervisor spawned us with port 0
  // (OS-assigned); a dev server on a fixed port (e.g. `bun dev:server` on 8081)
  // serves directly and must NOT overwrite this file — doing so redirects all
  // production tunnel traffic to the dev instance.
  if (port === 0) {
    try {
      writeFileSync(SERVER_PORT_FILE(), String(server.port));
    } catch (e) {
      console.error(`[serve] Failed to publish server port: ${e}`);
    }
    // Under the supervisor: tell it whether a restart would cut anything (its memory recycle).
    try {
      (await import("./server-activity-reporter.ts")).startServerActivityReporter();
    } catch (e) {
      console.error(`[serve] Failed to start the activity report: ${e}`);
    }
  }

  console.log(`Server child ready on port ${server.port}`);
}
