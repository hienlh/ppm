// A stand-in for the Claude CLI behind the SDK (step 4 tests, query_ops.rs): it speaks the stream-json control
// protocol the SDK drives, writes what it was started with to FAKE_CLI_LOG, and on a user message asks the SDK's
// canUseTool and the PreToolUse hook the SDK registered, then answers with both replies.
import { appendFileSync, readFileSync } from "node:fs";

const logPath = process.env.FAKE_CLI_LOG ?? "";
const record = (entry: unknown) => {
  if (logPath) appendFileSync(logPath, `${JSON.stringify(entry)}\n`);
};
const at = process.argv.indexOf("--mcp-config");
const mcpPath = at >= 0 ? process.argv[at + 1] : null;
let mcpConfig: unknown = null;
try {
  if (mcpPath) mcpConfig = JSON.parse(readFileSync(mcpPath, "utf8"));
} catch {}
record({ argv: process.argv.slice(2), env: process.env, mcpConfig, pid: process.pid });

// A CLI stuck in a turn: SIGTERM does nothing, and a timer keeps it alive once its input has closed. With
// FAKE_CLI_TERM_DELAY_MS it takes that long to exit on SIGTERM (a CLI writing the end of its transcript) and says so.
const termDelay = Number(process.env.FAKE_CLI_TERM_DELAY_MS ?? 0);
const stuck = process.env.FAKE_CLI_IGNORE_TERM === "1" || termDelay > 0;
if (stuck) setInterval(() => {}, 1000);
if (process.env.FAKE_CLI_IGNORE_TERM === "1") process.on("SIGTERM", () => {});
else if (termDelay > 0)
  process.on("SIGTERM", () =>
    setTimeout(() => {
      record({ exitedOnTerm: process.pid });
      process.exit(0);
    }, termDelay),
  );

const write = (frame: unknown) => process.stdout.write(`${JSON.stringify(frame)}\n`);
const sessionAt = Math.max(process.argv.indexOf("--session-id"), process.argv.indexOf("--resume"));
const sessionId = sessionAt >= 0 ? process.argv[sessionAt + 1] : "no-session";

let hookIds: Record<string, string[]> = {};
const waiting = new Map<string, (response: any) => void>();
let n = 0;
function ask(request: Record<string, unknown>): Promise<any> {
  const request_id = `cli-${++n}`;
  return new Promise((resolve) => {
    waiting.set(request_id, resolve);
    write({ type: "control_request", request_id, request });
  });
}

async function turn(text: string) {
  write({ type: "system", subtype: "init", session_id: sessionId, cwd: process.cwd(), tools: [] });
  const replies: unknown[] = [];
  // As the CLI does before a turn: each UserPromptSubmit hook, timed from the ask to the answer.
  const hookMs: number[] = [];
  for (const id of hookIds.UserPromptSubmit ?? []) {
    const asked = performance.now();
    replies.push(await ask({ subtype: "hook_callback", callback_id: id, input: { hook_event_name: "UserPromptSubmit", prompt: text, prompt_id: `p-${n}` } }));
    hookMs.push(Math.round(performance.now() - asked));
  }
  if (text === "tool") {
    const input = { command: "ls" };
    replies.push(await ask({ subtype: "can_use_tool", tool_name: "Bash", input, tool_use_id: "tu1", permission_suggestions: [] }));
    for (const id of hookIds.PreToolUse ?? []) {
      replies.push(await ask({ subtype: "hook_callback", callback_id: id, input: { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: input }, tool_use_id: "tu1" }));
    }
  }
  write({ type: "assistant", session_id: sessionId, message: { role: "assistant", content: [{ type: "text", text: JSON.stringify({ text, replies, hookMs }) }] } });
  write({ type: "result", subtype: "success", session_id: sessionId, num_turns: 1, total_cost_usd: 0, is_error: false, result: "ok" });
  // `promptSuggestions`: the CLI's guess at the next prompt comes after the turn's result.
  if (process.env.FAKE_CLI_SUGGESTION) write({ type: "prompt_suggestion", suggestion: process.env.FAKE_CLI_SUGGESTION, uuid: "s-1", session_id: sessionId });
}

let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk.toString("utf8");
  let i: number;
  while ((i = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, i);
    buffer = buffer.slice(i + 1);
    if (!line.trim()) continue;
    const frame = JSON.parse(line);
    if (frame.type === "control_response") {
      const id = frame.response?.request_id;
      waiting.get(id)?.(frame.response);
      waiting.delete(id);
    } else if (frame.type === "control_request") {
      const req = frame.request ?? {};
      const ok = (response: unknown) => write({ type: "control_response", response: { subtype: "success", request_id: frame.request_id, response } });
      if (req.subtype === "initialize") {
        hookIds = {};
        for (const [event, matchers] of Object.entries((req.hooks ?? {}) as Record<string, any[]>)) {
          hookIds[event] = matchers.flatMap((m) => m.hookCallbackIds ?? []);
        }
        record({ initialize: req });
        ok({ commands: [{ name: "fake-command", description: "from the fake", argumentHint: "" }], models: [], account: {}, fake: true });
      } else if (req.subtype === "get_context_usage") ok({ categories: [], fake: true });
      else if (req.subtype === "interrupt") ok({});
      // MCP sign-in and status (step 6): recorded, and answered as the CLI does.
      else if (req.subtype === "mcp_status") {
        record({ mcp: req });
        ok({ mcpServers: [{ name: "fake-mcp", status: "needs-auth", scope: "user" }] });
      } else if (req.subtype === "mcp_authenticate") {
        record({ mcp: req });
        ok({ requiresUserAction: true, authUrl: "https://auth.example/authorize", callbackExpected: true, redirectScheme: req.redirectUri ? "custom" : "localhost", state: "fake-state" });
      } else if (req.subtype === "mcp_oauth_callback_url" || req.subtype === "mcp_reconnect") {
        record({ mcp: req });
        ok({});
      }
      // A side question is never answered, so the test can abort it.
      else if (req.subtype === "side_question") record({ sideQuestion: req.question, request_id: frame.request_id });
      else write({ type: "control_response", response: { subtype: "error", request_id: frame.request_id, error: `fake CLI: ${req.subtype}` } });
    } else if (frame.type === "control_cancel_request") {
      record({ cancel: frame.request_id });
    } else if (frame.type === "user") {
      record({ user: frame });
      const content = frame.message?.content;
      // A string prompt reaches the CLI as text blocks (the SDK's `query({prompt: string})`).
      const text = typeof content === "string" ? content : Array.isArray(content) ? content.filter((b: any) => b?.type === "text").map((b: any) => b.text).join("") : "";
      void turn(text);
    }
  }
});
// A CLI stuck in a turn does not end with its input: only SIGTERM (after its delay) or the group kill ends it.
process.stdin.on("end", () => {
  if (!stuck) process.exit(0);
});
