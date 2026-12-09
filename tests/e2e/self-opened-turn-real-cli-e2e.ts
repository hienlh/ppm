/**
 * A turn the Claude CLI opens by itself, checked against the REAL Claude provider and CLI.
 *
 * On 09/12/2026 a chat's background command ended, the CLI opened a turn for its task notification
 * with no message from PPM, that turn hit a 401 (the token had been renewed elsewhere), PPM rebuilt
 * the subprocess re-sending an old answered message, and five seconds later released it as idle.
 * The fix rests on facts about the CLI that only the CLI can confirm, so this runs it for real,
 * against a fake Anthropic API with made-up tokens, in a temp HOME / PPM_HOME / CLAUDE_CONFIG_DIR:
 *
 *  1. A background command ends → the CLI opens a turn for the notification and runs the
 *     UserPromptSubmit hook for it → PPM counts the chat busy (`isTurnInFlight`) while its phase is
 *     still `idle`, and the idle release passes it over.
 *  2. The fake API answers that turn 401 (the token was renewed elsewhere) → PPM rebuilds the
 *     subprocess, resumes with the continuation nudge (never the earlier message), counts the chat
 *     busy through the rebuild, and the notification gets its answer.
 *  3. (Observation) a CLI killed while a background command runs, then resumed: does it replay an
 *     empty task-notification result, and does the hook run for it?
 *
 * Run: bun tests/e2e/self-opened-turn-real-cli-e2e.ts   (no browser; spawns its own child)
 * PPM_SELF_TURN_KEEP=1 keeps the sandbox.
 */
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, realpathSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

// ---------------------------------------------------------------- parent: isolate, then re-run
if (!process.env.PPM_SELF_TURN_CHILD) {
  const sandbox = mkdtempSync(join(tmpdir(), "ppm-self-turn-e2e-"));
  const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), project = join(sandbox, "project");
  for (const dir of [ppm, home, project]) mkdirSync(dir, { recursive: true });
  const env: Record<string, string | undefined> = {
    ...process.env, PPM_SELF_TURN_CHILD: "1", PPM_HOME: ppm, HOME: home, USERPROFILE: home,
    CLAUDE_CONFIG_DIR: join(home, ".claude"), PPM_SELF_TURN_PROJECT: project, PPM_SELF_TURN_REAL_HOME: homedir(),
    DISABLE_TELEMETRY: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  };
  for (const key of ["PPM_ALLOW_PROD_DB", "PPM_LIVE_HOME", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_BASE_URL"]) delete env[key];
  const child = spawn(process.execPath, [import.meta.path], { env: env as NodeJS.ProcessEnv, stdio: "inherit" });
  const code: number = await new Promise((r) => child.on("exit", (c) => r(c ?? 1)));
  if (!process.env.PPM_SELF_TURN_KEEP) { try { rmSync(sandbox, { recursive: true, force: true }); } catch { /* Windows may hold a file */ } }
  else console.log(`sandbox kept: ${sandbox}`);
  process.exit(code);
}

// ---------------------------------------------------------------- child: guard the isolation
const canonical = (p: string) => realpathSync(p).replace(/\\/g, "/").toLowerCase();
const realHome = canonical(process.env.PPM_SELF_TURN_REAL_HOME!);
const ppmHome = canonical(process.env.PPM_HOME!);
if (canonical(process.env.HOME!) === realHome || ppmHome === `${realHome}/.ppm` || ppmHome.startsWith(`${realHome}/.ppm/`)) {
  throw new Error("refusing the real home or PPM directory");
}
const projectDir = process.env.PPM_SELF_TURN_PROJECT!;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until<T>(label: string, fn: () => T | undefined | false | Promise<T | undefined | false>, timeoutMs = 90_000): Promise<T> {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    const v = await fn();
    if (v) return v as T;
    await sleep(100);
  }
  throw new Error(`timeout: ${label}`);
}
const results: Array<{ check: string; ok: boolean; detail?: string }> = [];
function check(name: string, ok: boolean, detail?: string) {
  results.push({ check: name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
const observations: string[] = [];
const observe = (line: string) => { observations.push(line); console.log(`NOTE ${line}`); };

// ---------------------------------------------------------------- fake Anthropic API
const enc = new TextEncoder();
const sse = (event: string, data: unknown) => enc.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
type Block = { type: "text"; text: string } | { type: "tool_use"; name: string; input: Record<string, unknown> };
function reply(block: Block): Response {
  const stream = new ReadableStream<Uint8Array>({
    start(c) {
      c.enqueue(sse("message_start", { type: "message_start", message: {
        id: `msg_fake_${crypto.randomUUID().slice(0, 8)}`, type: "message", role: "assistant", model: "claude-sonnet-5",
        content: [], stop_reason: null, stop_sequence: null,
        usage: { input_tokens: 10, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 },
      } }));
      if (block.type === "text") {
        c.enqueue(sse("content_block_start", { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }));
        c.enqueue(sse("content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: block.text } }));
      } else {
        const id = `toolu_${crypto.randomUUID().replace(/-/g, "").slice(0, 20)}`;
        c.enqueue(sse("content_block_start", { type: "content_block_start", index: 0, content_block: { type: "tool_use", id, name: block.name, input: {} } }));
        c.enqueue(sse("content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(block.input) } }));
      }
      c.enqueue(sse("content_block_stop", { type: "content_block_stop", index: 0 }));
      c.enqueue(sse("message_delta", { type: "message_delta", delta: { stop_reason: block.type === "tool_use" ? "tool_use" : "end_turn", stop_sequence: null }, usage: { output_tokens: 5 } }));
      c.enqueue(sse("message_stop", { type: "message_stop" }));
      c.close();
    },
  });
  return new Response(stream, { headers: { "content-type": "text/event-stream" } });
}
const textOf = (content: unknown): string =>
  typeof content === "string" ? content : Array.isArray(content) ? content.map((b: any) => (b?.type === "text" ? b.text : "")).join("\n") : "";
const hasToolResult = (content: unknown) => Array.isArray(content) && content.some((b: any) => b?.type === "tool_result");

interface MainRequest { at: number; status: number; newestUser: string; notificationInHistory: boolean; kind: string }
const issued = ["sk-ant-oat01-fake-0"];
const mainRequests: MainRequest[] = [];
/** A hold the test arms: the next matching request waits on it, and `held` says it is waiting. */
class Hold {
  armed = false; held = false; private open!: () => void; private gate = new Promise<void>((r) => { this.open = r; });
  arm() { this.armed = true; }
  async waitHere() { this.armed = false; this.held = true; await this.gate; this.held = false; }
  release() { this.open(); }
}
const hold401 = new Hold();
const holdNudge = new Hold();

const api = Bun.serve({
  hostname: "127.0.0.1", port: 0, idleTimeout: 0,
  async fetch(req) {
    const url = new URL(req.url);
    const token = (req.headers.get("authorization") ?? "").replace(/^Bearer\s+/i, "") || req.headers.get("x-api-key") || "";
    if (url.pathname === "/v1/oauth/token" && req.method === "POST") {
      const next = `sk-ant-oat01-fake-${issued.length}`;
      issued.push(next);
      return Response.json({ access_token: next, refresh_token: `refresh-${issued.length}`, expires_in: 28800, token_type: "Bearer" });
    }
    if (url.pathname.endsWith("/count_tokens")) return Response.json({ input_tokens: 10 });
    if (url.pathname !== "/v1/messages" || req.method !== "POST") return Response.json({});
    const body: any = await req.json().catch(() => ({}));
    const messages: any[] = body.messages ?? [];
    const isMain = Array.isArray(body.tools) && body.tools.length > 0;
    const lastUser = [...messages].reverse().find((m) => m.role === "user");
    const newestUser = lastUser ? textOf(lastUser.content) : "";
    const notificationInHistory = messages.some((m) => m.role === "user" && textOf(m.content).includes("<task-notification>"));
    const lastIsToolResult = !!lastUser && hasToolResult(lastUser.content);
    const kind = !isMain ? "side"
      : lastIsToolResult ? "tool-result"
      : /START-BG-LONG/.test(newestUser) ? "start-long"
      : /START-BG/.test(newestUser) ? "start"
      : /Continue from where you left off/.test(newestUser) ? "nudge"
      : /<task-notification>/.test(newestUser) ? "notification"
      : "other";
    const revoked = token !== issued[issued.length - 1];
    const record: MainRequest = { at: Date.now(), status: revoked ? 401 : 200, newestUser: newestUser.slice(-400), notificationInHistory, kind };
    if (isMain) mainRequests.push(record);
    if (revoked) {
      if (isMain && (kind === "notification" || kind === "nudge") && hold401.armed) await hold401.waitHere();
      return Response.json({ type: "error", error: { type: "authentication_error", message: "OAuth access token has been revoked." } }, { status: 401 });
    }
    if (!isMain) return reply({ type: "text", text: "Probe session" });
    if (kind === "start") return reply({ type: "tool_use", name: "Bash", input: { command: "sleep 6 && echo plateau-done", description: "wait for plateau", run_in_background: true } });
    if (kind === "start-long") return reply({ type: "tool_use", name: "Bash", input: { command: "sleep 120 && echo long-done", description: "long wait", run_in_background: true } });
    if (kind === "tool-result") return reply({ type: "text", text: "WAITING in the background" });
    if ((kind === "nudge" || kind === "notification") && holdNudge.armed) await holdNudge.waitHere();
    if (kind === "nudge" || kind === "notification") return reply({ type: "text", text: "NOTIFIED: the plateau run finished" });
    return reply({ type: "text", text: `OK ${kind}` });
  },
});
process.env.ANTHROPIC_BASE_URL = `http://127.0.0.1:${api.port}`;
// PPM's own refresh grant goes to the fake too; nothing may reach the real endpoint with a made-up token.
const realFetch = globalThis.fetch;
globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
  const u = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
  if (u.startsWith("https://api.anthropic.com/") || u.startsWith("https://console.anthropic.com/")) {
    const path = new URL(u).pathname;
    if (path.endsWith("/oauth/token")) return realFetch(`${process.env.ANTHROPIC_BASE_URL}/v1/oauth/token`, init);
    return Promise.resolve(new Response("not in probe", { status: 404 }));
  }
  return realFetch(input as any, init);
}) as typeof fetch;

// ---------------------------------------------------------------- PPM, imported after isolation
const { spawnTracker } = await import("../../src/services/memory-diagnostics-spawns.ts");
spawnTracker.install();
const { PromptTurnBinder } = await import("../../src/providers/claude-prompt-turn-binder.ts");
/** Every prompt the CLI's UserPromptSubmit hook reported, as the hook hands it to the binder. */
const hookPrompts: Array<{ at: number; prompt: string }> = [];
const originalBind = PromptTurnBinder.prototype.bind;
PromptTurnBinder.prototype.bind = function (sessionId: string, promptId: unknown, prompt: unknown) {
  hookPrompts.push({ at: Date.now(), prompt: String(prompt ?? "").slice(0, 200) });
  return originalBind.call(this, sessionId, promptId, prompt);
};

const { configService } = await import("../../src/services/config.service.ts");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
const ai = configService.get("ai");
configService.set("ai", {
  ...ai, default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false,
  providers: { ...ai.providers, claude: { ...ai.providers.claude, type: "agent-sdk", permission_mode: "bypassPermissions", model: "claude-sonnet-5" } },
});
const { accountService } = await import("../../src/services/account.service.ts");
const account = accountService.add({
  email: "self-turn@probe.test", label: "Probe account", accessToken: issued[0]!, refreshToken: "refresh-0",
  expiresAt: Math.floor(Date.now() / 1000) + 8 * 3600,
});
const { projectService } = await import("../../src/services/project.service.ts");
projectService.add(projectDir, "probe");
const { chatService } = await import("../../src/services/chat.service.ts");
const { providerRegistry } = await import("../../src/providers/registry.ts");
const { chatLifecycle } = await import("../../src/services/chat-control/chat-lifecycle.ts");
const { chatWebSocket, chatSocketData, releaseQuietSubprocesses, listRunningSessions } = await import("../../src/server/ws/chat.ts");
const { logs } = await (async () => {
  // Every PPM log line, to read what the provider said about empty results and recoveries.
  const lines: string[] = [];
  for (const level of ["log", "info", "warn", "error"] as const) {
    const orig = console[level].bind(console);
    console[level] = (...args: unknown[]) => { lines.push(args.map(String).join(" ")); orig(...args); };
  }
  return { logs: lines };
})();

const provider = providerRegistry.get("claude") as any;
const session = await chatService.createSession("claude", { projectPath: projectDir, projectName: "probe" });
let sessionId = session.id;
const events: any[] = [];
const socket = { data: chatSocketData(sessionId, "probe", new URLSearchParams()), send: (json: string) => events.push(JSON.parse(json)) } as any;
const ended: any[] = [];
chatLifecycle.on("turn_ended", (e: any) => { ended.push(e); });
chatLifecycle.on("migrated", (e: any) => { if (e.oldSessionId === sessionId) sessionId = e.newSessionId; });

let exitCode = 0;
try {
  chatWebSocket.open(socket);
  await chatWebSocket.message(socket, JSON.stringify({ type: "message", content: "START-BG run the plateau in the background" }));
  await until("first turn ends", () => ended.find((e) => e.sessionId === sessionId && e.outcome === "done"));
  check("turn 1 started the background command and ended", mainRequests.some((r) => r.kind === "tool-result"));

  // The token is renewed elsewhere while the background command runs: the CLI keeps the old one,
  // as on 09/12. A chat with background work is not restarted onto the new token.
  await accountService.refreshAccessToken(account.id, false, true);
  check("the CLI survived the renewal (background work keeps it)", provider.hasStreamingSession(sessionId) === true);

  hold401.arm();
  const endedBefore = ended.length;
  await until("the CLI's own notification turn reaches the API", () => hold401.held, 60_000);
  const notifHook = hookPrompts.find((h) => h.prompt.includes("<task-notification>"));
  check("1a. the CLI ran UserPromptSubmit for the task notification", !!notifHook, notifHook?.prompt.slice(0, 80));
  check("1b. PPM counts the chat busy during the CLI's own turn", provider.isTurnInFlight(sessionId) === true);
  check("1c. ...while the chat's phase is still idle", !listRunningSessions().some((s: any) => s.sessionId === sessionId));
  // Measured without releasing: the quiet-release picks are read, then the chat is checked alive.
  check("1d. the idle release passes it over", !pickedIdleProbe());
  check("1e. the subprocess is still there", provider.hasStreamingSession(sessionId) === true);

  holdNudge.arm();
  hold401.release();
  await until("the rebuilt CLI's request reaches the API", () => holdNudge.held, 60_000);
  const resumed = mainRequests.filter((r) => r.status === 200).at(-1)!;
  check("2a. PPM recovered from the 401 by rebuilding", logs.some((l) => /auth recovery/.test(l)));
  check("2b. the rebuild resumed with the nudge", resumed.kind === "nudge", `newest user text: ${JSON.stringify(resumed.newestUser.slice(-120))}`);
  check("2c. the old message was not sent again", !mainRequests.slice(mainRequests.findIndex((r) => r.kind === "notification")).some((r) => /START-BG/.test(r.newestUser)));
  check("2d. the notification is in what the model sees", resumed.notificationInHistory);
  check("2e. PPM counts the chat busy through the rebuild", provider.isTurnInFlight(sessionId) === true);
  check("2f. the idle release passes it over", !pickedIdleProbe());
  holdNudge.release();
  const answered = await until("the notification turn ends", () => ended.slice(endedBefore).find((e) => e.sessionId === sessionId));
  check("2g. the notification turn ended done with the model's answer", answered.outcome === "done" && /NOTIFIED/.test(answered.finalText ?? ""), `${answered.outcome} ${JSON.stringify(answered.finalText ?? "")}`);
  await sleep(500);
  check("2h. afterwards the chat is not busy", provider.isTurnInFlight(sessionId) === false);
  check("2i. no error reached the chat", !events.some((e) => e.type === "error"), events.filter((e) => e.type === "error").map((e) => e.message).join(" | "));

  // ---- 3. observation: kill the CLI while a background command runs, then talk to it again.
  try {
    const endedBefore3 = ended.length;
    await chatWebSocket.message(socket, JSON.stringify({ type: "message", content: "START-BG-LONG run the long job in the background" }));
    await until("long-job turn ends", () => ended.slice(endedBefore3).find((e) => e.sessionId === sessionId));
    const pids = spawnTracker.pidsForSession(sessionId, "claude");
    if (!pids.length) observe("3: no CLI pid tracked for the session; crash observation skipped");
    else {
      const hooksBefore = hookPrompts.length, logsBefore = logs.length, reqBefore = mainRequests.length;
      for (const pid of pids) { try { process.kill(pid, "SIGKILL"); } catch { /* gone */ } }
      await until("crash retry rebuilds", () => logs.slice(logsBefore).some((l) => /crash|exited|rebuilt the subprocess/.test(l)), 30_000).catch(() => undefined);
      await sleep(4000);
      const endedBefore4 = ended.length;
      await chatWebSocket.message(socket, JSON.stringify({ type: "message", content: "HELLO after the crash" }));
      await until("turn after the crash ends", () => ended.slice(endedBefore4).find((e) => e.sessionId === sessionId), 60_000).catch(() => undefined);
      await sleep(1500);
      observe(`3: log lines after kill: ${logs.slice(logsBefore).filter((l) => /crash|exited|empty task-notification|nothing re-sent|resum/i.test(l)).map((l) => l.slice(0, 160)).join(" || ") || "(none matched)"}`);
      observe(`3: hook prompts after kill: ${JSON.stringify(hookPrompts.slice(hooksBefore).map((h) => h.prompt.slice(0, 60)))}`);
      observe(`3: API requests after kill: ${JSON.stringify(mainRequests.slice(reqBefore).map((r) => `${r.status}:${r.kind}`))}`);
      for (const r of mainRequests.slice(reqBefore)) observe(`3: request newest user text: ${JSON.stringify(r.newestUser.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "").slice(-300))}`);
      check("3a. the crash retry resumed the chat (no \"already in use\")", !logs.slice(logsBefore).some((l) => /already in use/.test(l)));
      observe(`3: empty task-notification result ignored: ${logs.slice(logsBefore).some((l) => /ignoring empty task-notification/.test(l))}`);
      observe(`3: busy afterwards: ${provider.isTurnInFlight(sessionId)}`);
    }
  } catch (e) {
    observe(`3: observation failed: ${(e as Error).message}`);
  }
} catch (e) {
  console.error(`probe failed: ${(e as Error).stack ?? e}`);
  exitCode = 1;
} finally {
  try { chatWebSocket.close(socket); } catch { /* ignore */ }
  try { provider.abortQuery?.(sessionId, "probe_done"); } catch { /* ignore */ }
  api.stop(true);
}

const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
for (const o of observations) console.log(`observation: ${o}`);
process.exit(exitCode || (failed.length ? 1 : 0));

/** Whether the quiet release WOULD pick this chat, asked without releasing anything. */
function pickedIdleProbe(): boolean {
  // Nothing may actually be released mid-check: the abort is swallowed for this chat, so a pick
  // (which would be the bug) is read without killing the CLI the rest of the probe needs.
  const abort = chatService.abortQuery.bind(chatService);
  let picked = false;
  (chatService as any).abortQuery = (p: string, id: string, reason: string, origin?: string) => {
    if (id === sessionId) { picked = true; return; }
    return abort(p, id, reason, origin as any);
  };
  try {
    picked = releaseQuietSubprocesses({ idleMinutes: 10, pressure: "none", now: Date.now() + 11 * 60_000 })
      .some((p: any) => p.sessionId === sessionId) || picked;
  } finally {
    (chatService as any).abortQuery = abort;
  }
  return picked;
}
