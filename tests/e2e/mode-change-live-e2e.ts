/**
 * A chat's mode changed in the middle of a turn decides the turn's very next tool call, end to
 * end: PPM's own Claude provider drives the REAL Claude CLI against a fake Anthropic API that turns
 * the prompt's `RUN:` lines into Bash calls, one per request, and the mode is changed between two
 * of them with `setLivePermissionMode` — what the mode picker, `session_set_mode` and a message
 * carrying another mode all end in.
 *
 *   PPM_HOME=<scratch dir> bun tests/e2e/mode-change-live-e2e.ts
 *
 * 1. Raised mid-turn: a Smart chat asks before its first command; switched to Bypass while that
 *    card is up, its second command runs without a card.
 * 2. Lowered mid-turn: a Bypass chat runs its first command; switched to Ask before the second is
 *    decided, the second asks, and a denied card keeps it from running.
 *
 * Before the change both fail: the CLI kept the mode it started with for the whole turn (a second
 * card in 1, none in 2).
 */
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { startBashScriptApi } from "./fixtures/bash-script-anthropic-api.ts";

if (!process.env.PPM_HOME) {
  console.error("Run with PPM_HOME set to a scratch directory: PPM_HOME=<scratch> bun tests/e2e/mode-change-live-e2e.ts");
  process.exit(2);
}

// This may run from inside a Claude Code session, whose own variables make a child CLI wait on
// that session instead of answering.
for (const key of Object.keys(process.env)) {
  if (/^CLAUDE|^ANTHROPIC|^OPENAI|^CODEX/.test(key)) delete process.env[key];
}
const sandbox = mkdtempSync(join(process.env.PPM_E2E_SCRATCH ?? tmpdir(), "ppm-mode-live-e2e-"));
const project = join(sandbox, "project");
mkdirSync(project, { recursive: true });

/** Gates the fake API's answer to the request that follows tool call `n` (`done === n`). */
const gates = new Map<number, Promise<void>>();
const api = startBashScriptApi({ beforeAnswer: (done) => gates.get(done) });
process.env.ANTHROPIC_BASE_URL = api.url;
process.env.ANTHROPIC_API_KEY = "sk-ant-api03-fake-mode-live-e2e";
process.env.CLAUDE_CONFIG_DIR = join(sandbox, ".claude");
process.env.DISABLE_TELEMETRY = "1";
process.env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1";

const { configService } = await import("../../src/services/config.service.ts");
configService.load();
const ai = configService.get("ai");
configService.set("ai", { ...ai, providers: { ...ai.providers, claude: { ...ai.providers.claude, type: "agent-sdk", model: "claude-sonnet-5", max_turns: 12 } } });
const { ClaudeAgentSdkProvider } = await import("../../src/providers/claude-agent-sdk.ts");

const results: { name: string; ok: boolean }[] = [];
const check = (name: string, ok: boolean, detail?: unknown) => {
  results.push({ name, ok });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${ok || detail === undefined ? "" : `\n     ${JSON.stringify(detail)}`}`);
};

interface TurnLog { approvals: string[]; results: Array<{ isError?: boolean; output: string }>; done?: string }

/** One turn of two commands; `onApproval` answers each card, in order. */
async function turn(provider: InstanceType<typeof ClaudeAgentSdkProvider>, sessionId: string, mode: string,
  onApproval: (n: number, requestId: string) => Promise<void>): Promise<TurnLog> {
  const log: TurnLog = { approvals: [], results: [] };
  const deadline = setTimeout(() => { console.log("FAIL the turn did not finish in 90 s", JSON.stringify(log)); process.exit(1); }, 90_000);
  for await (const ev of provider.sendMessage(sessionId, "RUN: bun -e 1\nRUN: bun -e 2", { permissionMode: mode })) {
    if (ev.type === "approval_request") {
      log.approvals.push(ev.tool);
      await onApproval(log.approvals.length, ev.requestId);
    }
    if (ev.type === "tool_result") log.results.push({ isError: ev.isError, output: ev.output.slice(0, 200) });
    if (ev.type === "done") { log.done = ev.resultSubtype ?? "success"; break; }
  }
  clearTimeout(deadline);
  return log;
}

try {
  // 1. Smart, raised to Bypass while the first command's card is up.
  {
    const provider = new ClaudeAgentSdkProvider();
    const session = await provider.createSession({ projectPath: project });
    let switched: unknown;
    const log = await turn(provider, session.id, "acceptEdits", async (n, requestId) => {
      if (n === 1) switched = await (provider as any).setLivePermissionMode?.(session.id, "bypassPermissions");
      provider.resolveApproval(requestId, true);
    });
    check("raised: the running CLI took Bypass", (switched as { ok?: boolean })?.ok === true, switched);
    check("raised: only the command before the switch asked", log.approvals.length === 1, log.approvals);
    check("raised: both commands ran and the turn ended", log.done === "success" && log.results.length === 2 && log.results.every((r) => !r.isError), log);
    provider.abortQuery(session.id, "e2e");
  }

  // 2. Bypass, lowered to Ask between the two commands.
  {
    const provider = new ClaudeAgentSdkProvider();
    const session = await provider.createSession({ projectPath: project });
    let switched: unknown;
    let release!: () => void;
    // The CLI is told about call 2 only once the mode has changed.
    gates.set(1, new Promise<void>((r) => (release = r)));
    const seen = api.requests.length;
    const lowered = (async () => {
      while (!api.requests.slice(seen).some((r) => r.results.length >= 1)) await Bun.sleep(20);
      switched = await (provider as any).setLivePermissionMode?.(session.id, "default");
      release();
    })();
    const log = await turn(provider, session.id, "bypassPermissions", async (_n, requestId) => {
      provider.resolveApproval(requestId, false);
    });
    await lowered;
    gates.delete(1);
    check("lowered: the running CLI took Ask", (switched as { ok?: boolean })?.ok === true, switched);
    check("lowered: the first command ran without a card, the second asked", log.approvals.length === 1 && log.results[0]?.isError !== true, log);
    check("lowered: the denied second command did not run", log.results[1]?.isError === true && /denied/i.test(log.results[1]?.output ?? ""), log.results[1]);
    provider.abortQuery(session.id, "e2e");
  }
} finally {
  api.stop();
  rmSync(sandbox, { recursive: true, force: true });
}

const failed = results.filter((r) => !r.ok);
console.log(failed.length ? `${failed.length} of ${results.length} checks failed` : `all ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
