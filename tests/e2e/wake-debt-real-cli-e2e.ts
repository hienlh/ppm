/**
 * A wake of a chat that a turn must answer (`woken`, `child-wake-debts.ts`), checked against the
 * REAL Claude provider and CLI. The tracker assumes the CLI answers a background task's
 * notification with a turn of its own that ends in a `done` (so PPM emits `turn_ended`), and that
 * the task's end reaches PPM before that turn ends. Only the CLI can confirm either, so this runs
 * one CLI against a fake Anthropic API with made-up tokens, in a temp HOME / PPM_HOME /
 * CLAUDE_CONFIG_DIR, and drives the handed-off work checker on a clock it moves by hand:
 *
 *  1. A background command ends and the API answers the CLI's own turn: `woken` is said, that turn
 *     ends with `turn_ended`, and the checker tells the manager nothing, even 6 minutes later.
 *  2. A second background command ends and the API never answers that turn: once the deadline has
 *     passed on the checker's clock, the manager is told exactly once, however many ticks follow.
 *
 * Run: bun tests/e2e/wake-debt-real-cli-e2e.ts   (no browser, no fixed port; spawns its own child)
 * PPM_WAKE_PROBE_KEEP=1 keeps the sandbox.
 */
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, realpathSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

// ---------------------------------------------------------------- parent: isolate, then re-run
if (!process.env.PPM_WAKE_PROBE_CHILD) {
  const sandbox = mkdtempSync(join(tmpdir(), "ppm-wake-probe-"));
  const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), project = join(sandbox, "project");
  for (const dir of [ppm, home, project]) mkdirSync(dir, { recursive: true });
  const env: Record<string, string | undefined> = {
    ...process.env, PPM_WAKE_PROBE_CHILD: "1", PPM_HOME: ppm, HOME: home, USERPROFILE: home,
    CLAUDE_CONFIG_DIR: join(home, ".claude"), PPM_WAKE_PROBE_PROJECT: project, PPM_WAKE_PROBE_REAL_HOME: homedir(),
    DISABLE_TELEMETRY: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  };
  for (const key of ["PPM_ALLOW_PROD_DB", "PPM_LIVE_HOME", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_BASE_URL"]) delete env[key];
  const child = spawn(process.execPath, [import.meta.path], { env: env as NodeJS.ProcessEnv, stdio: "inherit" });
  const code: number = await new Promise((r) => child.on("exit", (c) => r(c ?? 1)));
  if (!process.env.PPM_WAKE_PROBE_KEEP) { try { rmSync(sandbox, { recursive: true, force: true }); } catch { /* Windows may hold a file */ } }
  else console.log(`sandbox kept: ${sandbox}`);
  process.exit(code);
}

// ---------------------------------------------------------------- child: guard the isolation
const canonical = (p: string) => realpathSync(p).replace(/\\/g, "/").toLowerCase();
const realHome = canonical(process.env.PPM_WAKE_PROBE_REAL_HOME!);
const ppmHome = canonical(process.env.PPM_HOME!);
if (canonical(process.env.HOME!) === realHome || ppmHome === `${realHome}/.ppm` || ppmHome.startsWith(`${realHome}/.ppm/`)) {
  throw new Error("refusing the real home or PPM directory");
}
const projectDir = process.env.PPM_WAKE_PROBE_PROJECT!;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until<T>(label: string, fn: () => T | undefined | false, timeoutMs = 90_000): Promise<T> {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    const v = fn();
    if (v) return v as T;
    await sleep(100);
  }
  throw new Error(`timeout: ${label}`);
}
const results: Array<{ check: string; ok: boolean }> = [];
function check(name: string, ok: boolean, detail?: string) {
  results.push({ check: name, ok });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
const notes: string[] = [];
const note = (line: string) => { notes.push(line); console.log(`NOTE ${line}`); };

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

/** Requests of the main loop, by kind, with when they arrived. */
const mainRequests: Array<{ at: number; kind: string }> = [];
/** While set, the CLI's notification turn is never answered (case 2). */
let hangNotifications = false;
let releaseHung!: () => void;
const hung = new Promise<void>((r) => { releaseHung = r; });
let notificationsHeld = 0;

const api = Bun.serve({
  hostname: "127.0.0.1", port: 0, idleTimeout: 0,
  async fetch(req) {
    const url = new URL(req.url);
    if (url.pathname === "/v1/oauth/token") return Response.json({ access_token: "sk-ant-oat01-fake-0", refresh_token: "refresh-0", expires_in: 28800, token_type: "Bearer" });
    if (url.pathname.endsWith("/count_tokens")) return Response.json({ input_tokens: 10 });
    if (url.pathname !== "/v1/messages" || req.method !== "POST") return Response.json({});
    const body: any = await req.json().catch(() => ({}));
    const messages: any[] = body.messages ?? [];
    const isMain = Array.isArray(body.tools) && body.tools.length > 0;
    if (!isMain) return reply({ type: "text", text: "Probe session" });
    const lastUser = [...messages].reverse().find((m) => m.role === "user");
    const newestUser = lastUser ? textOf(lastUser.content) : "";
    const kind = lastUser && hasToolResult(lastUser.content) ? "tool-result"
      : /START-BG/.test(newestUser) ? "start"
      : /<task-notification>/.test(newestUser) ? "notification"
      : "other";
    mainRequests.push({ at: Date.now(), kind });
    if (kind === "start") return reply({ type: "tool_use", name: "Bash", input: { command: "sleep 3 && echo plateau-done", description: "wait for plateau", run_in_background: true } });
    if (kind === "tool-result") return reply({ type: "text", text: "WAITING in the background" });
    if (kind === "notification" && hangNotifications) {
      notificationsHeld++;
      await hung;
      return Response.json({ type: "error", error: { type: "api_error", message: "probe over" } }, { status: 500 });
    }
    if (kind === "notification") return reply({ type: "text", text: "NOTIFIED: the plateau run finished" });
    return reply({ type: "text", text: `OK ${kind}` });
  },
});
process.env.ANTHROPIC_BASE_URL = `http://127.0.0.1:${api.port}`;
// Nothing may reach the real endpoints with a made-up token.
const realFetch = globalThis.fetch;
globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
  const u = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
  if (u.startsWith("https://api.anthropic.com/") || u.startsWith("https://console.anthropic.com/")) {
    return Promise.resolve(new Response("not in probe", { status: 404 }));
  }
  return realFetch(input as any, init);
}) as typeof fetch;

// ---------------------------------------------------------------- PPM, imported after isolation
const { configService } = await import("../../src/services/config.service.ts");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
const ai = configService.get("ai");
configService.set("ai", {
  ...ai, default_provider: "claude", new_chat_provider_mode: "default", share_provider_context: false,
  providers: { ...ai.providers, claude: { ...ai.providers.claude, type: "agent-sdk", permission_mode: "bypassPermissions", model: "claude-sonnet-5" } },
});
const { accountService } = await import("../../src/services/account.service.ts");
accountService.add({
  email: "wake-probe@probe.test", label: "Probe account", accessToken: "sk-ant-oat01-fake-0", refreshToken: "refresh-0",
  expiresAt: Math.floor(Date.now() / 1000) + 8 * 3600,
});
const { projectService } = await import("../../src/services/project.service.ts");
projectService.add(projectDir, "probe");
const { chatService } = await import("../../src/services/chat.service.ts");
const { providerRegistry } = await import("../../src/providers/registry.ts");
const { chatLifecycle } = await import("../../src/services/chat-control/chat-lifecycle.ts");
const { chatWebSocket, chatSocketData } = await import("../../src/server/ws/chat.ts");
const { createChildCheckRunner } = await import("../../src/services/ppm-tasks/child-check/child-check-runner.ts");
const { liveChildCheckEnv } = await import("../../src/services/ppm-tasks/child-check/child-check-env.ts");
const { WAKE_ANSWER_MS } = await import("../../src/services/ppm-tasks/child-check/child-wake-debts.ts");

const provider = providerRegistry.get("claude") as any;
const session = await chatService.createSession("claude", { projectPath: projectDir, projectName: "probe" });
let sessionId = session.id;
const socket = { data: chatSocketData(sessionId, "probe", new URLSearchParams()), send: () => {} } as any;
const timeline: Array<{ at: number; what: string; detail?: string }> = [];
chatLifecycle.on("turn_ended", (e) => { if (e.sessionId === sessionId) timeline.push({ at: Date.now(), what: `turn_ended:${e.outcome}`, detail: e.finalText ?? e.error }); });
chatLifecycle.on("woken", (e) => { if (e.sessionId === sessionId) timeline.push({ at: Date.now(), what: `woken:${e.kind}`, detail: e.detail }); });
chatLifecycle.on("migrated", (e) => { if (e.oldSessionId === sessionId) sessionId = e.newSessionId; });

// The checker, live in every part but its clock, whom it tells, and whose chat this is.
let skew = 0;
const told: string[][] = [];
const checker = createChildCheckRunner({
  ...liveChildCheckEnv,
  now: () => Date.now() + skew,
  chatTarget: () => ({ projectKey: "probe", projectName: "probe", managed: true, task: null, chatTitle: "Probe chat" }),
  wake: async (_projectKey, lines) => { told.push(lines); return { ok: true, sessionId: "manager-chat", delivered: "started" }; },
  postCard: () => { throw new Error("no card expected"); },
  memoryWaits: async () => [],
  tellAssistant: () => {},
  emit: () => {},
});
checker.start();
const since = (i: number) => timeline.slice(i);
const wakeLines = () => told.flat().filter((l) => l.includes("no turn has answered"));

let exitCode = 0;
try {
  chatWebSocket.open(socket);

  // ---- 1. The CLI answers its notification with a turn of its own.
  await chatWebSocket.message(socket, JSON.stringify({ type: "message", content: "START-BG run the plateau in the background" }));
  await until("first turn ends", () => timeline.find((t) => t.what === "turn_ended:done"));
  const mark1 = timeline.length;
  await until("the background task's end", () => since(mark1).find((t) => t.what === "woken:background"), 60_000);
  const answered = await until("the CLI's own turn ends", () => since(mark1).find((t) => t.what.startsWith("turn_ended")), 60_000);
  await sleep(500);
  const woken1 = since(mark1).find((t) => t.what === "woken:background")!;
  check("1a. the background task's end is said as `woken`", !!woken1, woken1.detail);
  check("1b. the CLI's own turn for it ends with turn_ended done", answered.what === "turn_ended:done" && /NOTIFIED/.test(answered.detail ?? ""), `${answered.what} ${JSON.stringify(answered.detail ?? "")}`);
  check("1c. `woken` comes before that turn ends", woken1.at <= answered.at, `woken +${woken1.at - timeline[mark1]!.at}ms, turn end +${answered.at - timeline[mark1]!.at}ms`);
  note(`1: order after the first turn: ${since(mark1).map((t) => t.what).join(" → ")}`);
  note(`1: API requests: ${mainRequests.map((r) => r.kind).join(", ")}`);
  for (const minutes of [1, 6, 12]) { skew = minutes * 60_000; await checker.tick(); }
  check("1d. the checker told the manager nothing, 12 minutes on", told.length === 0, JSON.stringify(told));

  // ---- 2. The CLI's notification turn is never answered.
  skew = 0;
  hangNotifications = true;
  const mark2 = timeline.length;
  await chatWebSocket.message(socket, JSON.stringify({ type: "message", content: "START-BG run the plateau again" }));
  await until("second turn ends", () => since(mark2).find((t) => t.what === "turn_ended:done"));
  await until("the second background task's end", () => since(mark2).find((t) => t.what === "woken:background"), 60_000);
  await until("the CLI's notification request reaches the API and hangs", () => notificationsHeld > 0, 60_000);
  await sleep(1000);
  check("2a. no turn ended after the wake", !since(mark2).some((t, i, all) => t.what.startsWith("turn_ended") && i > all.findIndex((x) => x.what === "woken:background")));
  skew = WAKE_ANSWER_MS - 60_000;
  await checker.tick();
  check("2b. not told before the deadline", wakeLines().length === 0);
  for (const minutes of [5, 6, 7, 15, 30]) { skew = minutes * 60_000; await checker.tick(); }
  const lines = wakeLines();
  check("2c. told the manager exactly once after the deadline", lines.length === 1 && told.length === 1, JSON.stringify(told));
  if (lines[0]) note(`2: the line: ${lines[0]}`);
} catch (e) {
  console.error(`probe failed: ${(e as Error).stack ?? e}`);
  exitCode = 1;
} finally {
  checker.stop();
  releaseHung();
  try { chatWebSocket.close(socket); } catch { /* ignore */ }
  try { provider.abortQuery?.(sessionId, "probe_done"); } catch { /* ignore */ }
  await sleep(300);
  api.stop(true);
}

const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
for (const n of notes) console.log(`note: ${n}`);
process.exit(exitCode || (failed.length ? 1 : 0));
