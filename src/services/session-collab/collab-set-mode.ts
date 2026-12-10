import { textResult, type Json } from "../mcp-http-endpoint.ts";
import { SESSION_SET_MODE_TOOL } from "../../shared/chat-mode-tool.ts";
import { CHAT_PERMISSION_MODES, parseChatPermissionMode } from "../../shared/chat-permission-mode.ts";
import { changeChatMode, describeModeChange, type ChatModeChangeEnv, type ChatModeTarget } from "../chat-mode/chat-mode-change.ts";
import { resolveTarget, type CollabCaller, type CollabEnv } from "./collab-context.ts";
import { jsonResult } from "./collab-status.ts";

/**
 * `session_set_mode`: the PPM Assistant (any registered project) or a project's manager chat (its
 * own project, itself included) switches one chat to another permission mode. Every other chat is
 * refused. Lowering is applied at once; raising waits on a card in the caller's chat that only the
 * user can answer (`chat-mode-change.ts`).
 */

export const MAX_MODE_REASON_CHARS = 500;

export function sessionSetModeToolDefinition() {
  return {
    name: SESSION_SET_MODE_TOOL,
    description:
      "Change one chat's permission mode. Only the PPM Assistant (any project) and a project's manager chat (its own "
      + "project) may call it. Modes, least to most permissive: plan, default (ask before edits), acceptEdits (edit "
      + "without asking), bypassPermissions (run every tool without asking). Making a chat stricter happens at once. "
      + "Giving it more rights shows the user a card and waits for their answer; you cannot allow it yourself, so say "
      + "why in `reason`. Bypass is asked once per project: after the user allows it, other chats of that project move "
      + "to Bypass without a card. The new mode applies at once, to a turn already running too: a Claude chat runs its next "
      + "step in it; a Codex chat is paused between two steps, once no command or write it knows of is running, and "
      + "PPM continues it in the new mode (while it runs a spawned agent, only after that agent finishes). "
      + "`takes_effect` in the result says which happened.",
    inputSchema: {
      type: "object",
      properties: {
        session_id: { type: "string", description: "The chat to change (a manager may also name its own id)." },
        mode: { type: "string", enum: [...CHAT_PERMISSION_MODES], description: "The mode the chat should run in." },
        reason: { type: "string", description: `Why, in one or two sentences the user reads on the card (at most ${MAX_MODE_REASON_CHARS} characters). Needed when giving more rights.` },
      },
      required: ["session_id", "mode"],
      additionalProperties: false,
    },
  };
}

/**
 * When the change applies, for the caller: `now` (the running CLI took it: its next step runs in
 * it), `after_pause` (the running turn stops between two steps and PPM continues the chat in it),
 * `after_agent` (a Codex chat runs a spawned agent: the turn keeps its old mode until the agent
 * finishes, then pauses and goes on in the new one),
 * `next_message` (nothing was running, or an idle session was restarted), `next_turn` (it could not
 * switch live, so the running turn finishes in the old mode).
 */
function takesEffect(result: { restart: string; live?: string; waitingFor?: string }): "now" | "after_pause" | "after_agent" | "next_message" | "next_turn" {
  if (result.live === "next_tool_call") return "now";
  if (result.live === "safe_point" && result.waitingFor === "agent") return "after_agent";
  if (result.live === "safe_point") return "after_pause";
  return result.restart === "after-turn" ? "next_turn" : "next_message";
}

export interface SetModeDeps {
  change: ChatModeChangeEnv;
  /** Whether an extension bound the chat with a tool policy. */
  boundByExtension(sessionId: string): boolean | Promise<boolean>;
}

const NOT_ALLOWED = "Only PPM Assistant and a project's manager chat can change a chat's permission mode. "
  + "Ask the user to switch it in that chat's mode picker instead.";

/** Whether `caller` is its project's manager chat now. */
function isManagerOf(env: CollabEnv, caller: CollabCaller): boolean {
  const id = env.canonical(caller.sessionId);
  return (env.managers?.() ?? []).some((m) => env.canonical(m.sessionId) === id);
}

/** The chat to change: the caller itself (a manager), else a chat the caller's session tools reach. */
function targetOf(env: CollabEnv, caller: CollabCaller, rawId: unknown): ChatModeTarget | string {
  if (typeof rawId === "string" && env.canonical(rawId) === env.canonical(caller.sessionId)) {
    return { sessionId: caller.sessionId, providerId: caller.providerId, title: caller.title, projectName: caller.projectName, projectPath: caller.projectPath };
  }
  const resolved = resolveTarget(env, caller, rawId);
  if (!resolved.ok) return resolved.message;
  const t = resolved.value;
  return { sessionId: t.sessionId, providerId: t.providerId, title: t.title || t.sessionId, projectName: t.projectName, projectPath: t.projectPath };
}

export async function sessionSetModeTool(
  env: CollabEnv, caller: CollabCaller, args: Record<string, unknown>, signal: AbortSignal, deps: SetModeDeps,
): Promise<Json> {
  const assistant = caller.kind === "assistant";
  if (!assistant && !isManagerOf(env, caller)) return textResult(NOT_ALLOWED, true);
  const mode = parseChatPermissionMode(args.mode);
  if (!mode) return textResult(`\`mode\` must be one of: ${CHAT_PERMISSION_MODES.join(", ")}.`, true);
  if (args.reason !== undefined && typeof args.reason !== "string") return textResult("`reason` must be text.", true);
  const reason = typeof args.reason === "string" ? args.reason.slice(0, MAX_MODE_REASON_CHARS) : undefined;
  const target = targetOf(env, caller, args.session_id);
  if (typeof target === "string") return textResult(target, true);
  const result = await changeChatMode(deps.change, {
    target: { ...target, boundByExtension: await deps.boundByExtension(target.sessionId) },
    mode, askedBy: assistant ? "assistant" : "manager", askIn: caller.sessionId, reason, signal,
  });
  const message = describeModeChange(result, target.title);
  if (!result.ok) {
    return jsonResult({
      ok: false, session_id: target.sessionId, provider: target.providerId, title: target.title, project: target.projectName,
      ...(result.from ? { from: result.from } : {}), to: result.to ?? mode, refused: result.refusal, message,
    }, true);
  }
  return jsonResult(result.changed
    ? {
      ok: true, session_id: result.sessionId, provider: target.providerId, title: target.title, project: target.projectName, from: result.from, to: result.to,
      changed: true, approved_by_user: result.allowedBy === "card", ...(result.allowedBy === "project" ? { bypass_allowed_for_project: true } : {}), takes_effect: takesEffect(result), message,
    }
    : {
      ok: true, session_id: result.sessionId, provider: target.providerId, title: target.title, project: target.projectName,
      from: result.mode, to: result.mode, changed: false, message,
    });
}
