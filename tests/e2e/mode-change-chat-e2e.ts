/**
 * A mode changed mid-turn, end to end through the chat socket: the REAL Claude CLI, driven by PPM's
 * own provider and chat socket (Smart approvals, `liveMode`, the approval slot), against a fake
 * Anthropic API that turns the prompt's `RUN:` lines into Bash calls.
 *
 *   PPM_HOME=<scratch dir> bun tests/e2e/mode-change-chat-e2e.ts
 *
 * 1. The user picks Bypass in the mode picker while the first command's card is up: the second
 *    command runs without a card.
 * 2. A script schedule's socket (origin `scheduler`, as `ctx.ai.chat` connects) sends Bypass while
 *    the first card is up: the second command still asks.
 */
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { startBashScriptApi } from "./fixtures/bash-script-anthropic-api.ts";

if (!process.env.PPM_HOME) {
  console.error("Run with PPM_HOME set to a scratch directory: PPM_HOME=<scratch> bun tests/e2e/mode-change-chat-e2e.ts");
  process.exit(2);
}
// This may run from inside a Claude Code session, whose own variables make a child CLI wait on it.
for (const key of Object.keys(process.env)) {
  if (/^CLAUDE|^ANTHROPIC|^OPENAI|^CODEX/.test(key)) delete process.env[key];
}
const sandbox = mkdtempSync(join(process.env.PPM_E2E_SCRATCH ?? tmpdir(), "ppm-mode-chat-e2e-"));
const project = join(sandbox, "project");
mkdirSync(project, { recursive: true });
const api = startBashScriptApi();
process.env.ANTHROPIC_BASE_URL = api.url;
process.env.ANTHROPIC_API_KEY = "sk-ant-api03-fake-mode-chat-e2e";
process.env.CLAUDE_CONFIG_DIR = join(sandbox, ".claude");
process.env.DISABLE_TELEMETRY = "1";
process.env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1";

const { configService } = await import("../../src/services/config.service.ts");
configService.load();
const ai = configService.get("ai");
configService.set("ai", { ...ai, providers: { ...ai.providers, claude: { ...ai.providers.claude, type: "agent-sdk", model: "claude-sonnet-5", max_turns: 12 } } });
configService.set("projects", [{ name: "e2e", path: project }] as never);
const { chatService } = await import("../../src/services/chat.service.ts");
const { chatWebSocket } = await import("../../src/server/ws/chat.ts");

const results: { name: string; ok: boolean }[] = [];
const check = (name: string, ok: boolean, detail?: unknown) => {
  results.push({ name, ok });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${ok || detail === undefined ? "" : `\n     ${JSON.stringify(detail)}`}`);
};
const until = async (test: () => boolean, what: string, ms = 60_000) => {
  const start = Date.now();
  while (!test()) {
    if (Date.now() - start > ms) throw new Error(`timed out waiting for ${what}`);
    await Bun.sleep(25);
  }
};

function connect(sessionId: string, data: Record<string, unknown> = {}) {
  const messages: any[] = [];
  const socket = { data: { type: "chat", sessionId, projectName: "e2e", ...data }, send: (json: string) => messages.push(JSON.parse(json)) };
  chatWebSocket.open(socket as any);
  return {
    messages,
    send: (msg: unknown) => chatWebSocket.message(socket as any, JSON.stringify(msg)),
    close: () => chatWebSocket.close(socket as any),
    cards: () => messages.filter((m) => m.type === "approval_request" && m.tool === "Bash"),
    done: () => messages.some((m) => m.type === "done"),
  };
}

const PROMPT = "RUN: bun -e 1\nRUN: bun -e 2";

/** A chat in Ask with a turn whose first command's card is up; `between` runs before it is allowed. */
async function scenario(between: (sessionId: string, tab: ReturnType<typeof connect>) => Promise<void>) {
  const session = await chatService.createSession("claude", { projectName: "e2e", projectPath: project });
  const tab = connect(session.id);
  await tab.send({ type: "message", content: PROMPT, permissionMode: "default" });
  await until(() => tab.cards().length === 1, "the first command's card");
  await between(session.id, tab);
  // Allow whatever card is up now; a second card, if one comes, is denied.
  const first = tab.cards()[0];
  await tab.send({ type: "approval_response", requestId: first.requestId, approved: true });
  await until(() => tab.done() || tab.cards().length > 1, "the turn's end or a second card");
  const second = tab.cards()[1];
  if (second) {
    await tab.send({ type: "approval_response", requestId: second.requestId, approved: false });
    await until(() => tab.done(), "the turn's end");
  }
  const outputs = tab.messages.filter((m) => m.type === "tool_result").map((m) => ({ isError: !!m.isError, output: String(m.output).slice(0, 120) }));
  tab.close();
  // Its CLI would otherwise stay warm and hold the scratch folder open.
  chatService.abortQuery("claude", session.id, "e2e", "ws");
  return { cards: tab.cards().length, outputs };
}

try {
  const picked = await scenario(async (_id, tab) => {
    await tab.send({ type: "set_permission_mode", mode: "bypassPermissions" });
    await Bun.sleep(300);
  });
  check("picker: only the command before the pick asked", picked.cards === 1, picked);
  check("picker: both commands ran", picked.outputs.length === 2 && picked.outputs.every((o) => !o.isError), picked.outputs);

  const scripted = await scenario(async (id) => {
    const script = connect(id, { origin: "scheduler" });
    await script.send({ type: "set_permission_mode", mode: "bypassPermissions" });
    await Bun.sleep(300);
    script.close();
  });
  check("script socket: the second command still asked", scripted.cards === 2, scripted);
  check("script socket: the denied second command did not run", scripted.outputs[1]?.isError === true, scripted.outputs);

  // What `ctx.ai.chat` really sends into a chat that already exists: a message with the schedule's mode.
  const messaged = await scenario(async (id) => {
    const script = connect(id, { origin: "scheduler" });
    await script.send({ type: "message", content: "note from a script", permissionMode: "bypassPermissions" });
    await Bun.sleep(300);
    script.close();
  });
  check("script message: the second command still asked", messaged.cards === 2, messaged);
} catch (e) {
  check(`ran to the end (${(e as Error).message})`, false);
} finally {
  api.stop();
  // A CLI that has just been stopped can hold the folder for a moment on Windows.
  for (let i = 0; i < 20; i++) {
    try { rmSync(sandbox, { recursive: true, force: true }); break; } catch { await Bun.sleep(250); }
  }
}

const failed = results.filter((r) => !r.ok);
console.log(failed.length ? `${failed.length} of ${results.length} checks failed` : `all ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
