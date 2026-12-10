import type { CollabApprovalOutcome } from "../session-collab/collab-approval-broker.ts";
import type { SessionCollabModeApproval } from "../../shared/session-collab.ts";
import { CHAT_MODE_LABELS, isChatPermissionMode, isModeRaise, type ChatPermissionMode } from "../../shared/chat-permission-mode.ts";
import type { ApprovalSummary } from "../../shared/assistant-approval.ts";

/**
 * Changing one chat's permission mode, for the PPM Assistant, a manager chat (`session_set_mode`)
 * and `ppm chat mode`. One decision for all three:
 *
 * - Lowering a mode (or keeping it) needs nobody's approval: it is applied at once.
 * - Raising it shows the user a card first — in the asking chat for an AI, in the changed chat for
 *   the command — answered once in PPM or on Telegram. Nothing here can answer it: the card goes
 *   through the session tools' broker, which Full mode and remembered rules never answer for this
 *   kind. Refused when nobody can be asked.
 * - Bypass is allowed once per project: the first card allowing a chat of the project into Bypass
 *   records it (`recordBypassAllowed`), and later raises to Bypass there ask nothing. A project whose
 *   new chats start in Bypass counts as allowed. Revoked in Project menu → Permissions. Every other
 *   raise asks each time.
 * - The PPM Assistant's own chats and chats an extension bound with a tool policy are refused:
 *   their mode is decided by their policy, not by a stored mode.
 *
 * Where the new mode takes effect is up to the chat socket (`applyChatPermissionMode`): stored at
 * once, and a live subprocess takes it at once, its running turn included — Claude from the turn's
 * next tool call, Codex after a pause between two tool calls (never mid-command), when PPM then
 * continues the chat. A subprocess that cannot switch is restarted at its first idle moment instead,
 * and its running turn finishes in the old mode.
 */

export type ChatModeAskedBy = "assistant" | "manager" | "cli";

export interface ChatModeTarget {
  sessionId: string;
  providerId: string;
  title: string;
  projectName: string;
  /** The project's folder; needed for the per-project Bypass approval. */
  projectPath?: string;
  /** A PPM Assistant chat: its mode is its policy's. */
  assistant?: boolean;
  /** An extension bound it with a tool policy: the mode is clamped by the policy. */
  boundByExtension?: boolean;
}

export interface ChatModeChangeEnv {
  /** The mode the chat runs in now (a running subprocess's, else stored, project, provider default). */
  currentMode(sessionId: string, providerId: string): string;
  /** Shows the card in `askIn`'s chat and waits for the user's answer. */
  approve(askIn: string, input: SessionCollabModeApproval, signal?: AbortSignal): Promise<CollabApprovalOutcome>;
  /** Stores the mode and puts it in force (`applyChatPermissionMode`). */
  apply(sessionId: string, mode: ChatPermissionMode): Promise<AppliedMode> | AppliedMode;
  /** Whether the user already allowed Bypass for the target's project. Absent: never. */
  bypassAllowed?(target: ChatModeTarget): boolean;
  /** Records that the user allowed Bypass for the target's project, after its card. */
  recordBypassAllowed?(target: ChatModeTarget): void;
}

/** Where the mode took effect, as the chat socket put it in force (`AppliedChatMode`). */
export interface AppliedMode {
  sessionId: string;
  restart: "none" | "now" | "after-turn";
  /** The running subprocess took it without a restart: from its next tool call, or after a pause between two. */
  live?: "next_tool_call" | "safe_point" | "next_turn";
  /** With `safe_point`: a spawned agent runs, so the turn keeps its old mode until the agent finishes. */
  waitingFor?: "agent";
}

export interface ChatModeChangeRequest {
  target: ChatModeTarget;
  mode: ChatPermissionMode;
  askedBy: ChatModeAskedBy;
  /** The chat whose approval slot shows the card when the change is a raise. */
  askIn: string;
  /** Why, in the asker's words; shown on the card. */
  reason?: string;
  signal?: AbortSignal;
}

export type ChatModeChangeResult =
  | { ok: true; changed: false; sessionId: string; mode: string }
  | {
    ok: true; changed: true; sessionId: string; from: string; to: ChatPermissionMode; raised: boolean;
    /** Who allowed it: nobody needed to (a lower), the user on this card, or the project's Bypass approval. */
    allowedBy: "none" | "card" | "project";
    restart: "none" | "now" | "after-turn";
    live?: "next_tool_call" | "safe_point" | "next_turn";
    waitingFor?: "agent";
  }
  | { ok: false; refusal: "assistant_session" | "bound" | "not_allowed"; message: string; from?: string; to?: string };

const label = (mode: string): string => (isChatPermissionMode(mode) ? CHAT_MODE_LABELS[mode] : mode);
const ASKER: Record<ChatModeAskedBy, string> = {
  assistant: "PPM Assistant",
  manager: "This project's manager chat",
  cli: "The ppm command",
};
/** What allowing a Bypass card also allows, stated on it. */
const BYPASS_FOR_PROJECT = (project: string): string =>
  `Chats in ${project} can be moved to Bypass without asking again. Revoke it in the project's menu → Permissions.`;
const BYPASS_WARNING = "Bypass runs every tool without asking: whatever this chat does next will not ask you first.";
const REASON_MAX = 500;
/** When an allowed change applies, as the card states it. */
const TAKES_EFFECT = "At once, a running turn included: from its next step (a Codex chat is paused between two steps, once no command is running, and goes on; while it runs an agent, after the agent finishes)";

/** What the raise card shows, built from what the server checked. */
export function modeChangeSummary(req: ChatModeChangeRequest, from: string): ApprovalSummary {
  const { target, mode } = req;
  const reason = req.reason?.trim().slice(0, REASON_MAX);
  return {
    headline: `Give "${target.title}" more rights: ${label(from)} → ${label(mode)}`,
    facts: [
      { label: "Chat", value: `${target.title} (${target.sessionId})` },
      { label: "Project", value: target.projectName },
      { label: "Now", value: label(from) },
      { label: "After", value: label(mode) },
      { label: "Asked by", value: ASKER[req.askedBy] },
      { label: "Takes effect", value: TAKES_EFFECT },
      ...(mode === "bypassPermissions" ? [{ label: "After this", value: BYPASS_FOR_PROJECT(target.projectName) }] : []),
    ],
    ...(reason ? { body: { label: "Why", text: reason, format: "text" as const } } : {}),
    ...(mode === "bypassPermissions" ? { warning: BYPASS_WARNING } : {}),
  };
}

export async function changeChatMode(env: ChatModeChangeEnv, req: ChatModeChangeRequest): Promise<ChatModeChangeResult> {
  const { target, mode } = req;
  if (target.assistant) {
    return { ok: false, refusal: "assistant_session", message: "A PPM Assistant chat runs under its own permission setting (Settings → PPM Assistant), not a chat mode." };
  }
  if (target.boundByExtension) {
    return { ok: false, refusal: "bound", message: "An extension manages this chat's permissions with a tool policy, so its mode cannot be changed here." };
  }
  const from = env.currentMode(target.sessionId, target.providerId);
  if (from === mode) return { ok: true, changed: false, sessionId: target.sessionId, mode };
  const raised = isModeRaise(from, mode);
  let allowedBy: "none" | "card" | "project" = "none";
  // Bypass, once allowed for the project, asks nothing more there.
  if (raised && mode === "bypassPermissions" && env.bypassAllowed?.(target)) allowedBy = "project";
  else if (raised) {
    const input: SessionCollabModeApproval = {
      kind: "mode", targetSessionId: target.sessionId, targetTitle: target.title, projectName: target.projectName,
      providerId: target.providerId, fromMode: from, toMode: mode, askedBy: req.askedBy, summary: modeChangeSummary(req, from),
    };
    const answer = await env.approve(req.askIn, input, req.signal);
    if (!answer.allowed) return { ok: false, refusal: "not_allowed", message: `The mode was not changed. ${answer.message}`, from, to: mode };
    allowedBy = "card";
  }
  // Read again after the card: the chat may have been given another mode while the user read it.
  const now = allowedBy === "card" ? env.currentMode(target.sessionId, target.providerId) : from;
  if (now !== from) {
    return {
      ok: false, refusal: "not_allowed", from: now, to: mode,
      message: `The mode was not changed: the chat moved from ${label(from)} to ${label(now)} while the card was open. Ask again if it is still needed.`,
    };
  }
  // The card said allowing it covers the project's chats from then on.
  if (allowedBy === "card" && mode === "bypassPermissions") env.recordBypassAllowed?.(target);
  const applied = await env.apply(target.sessionId, mode);
  return {
    ok: true, changed: true, sessionId: applied.sessionId, from, to: mode, raised, allowedBy, restart: applied.restart,
    ...(applied.live ? { live: applied.live } : {}),
    ...(applied.waitingFor ? { waitingFor: applied.waitingFor } : {}),
  };
}

/** One line saying what happened, for the AI's tool result and the command's output. */
export function describeModeChange(result: ChatModeChangeResult, title: string): string {
  if (!result.ok) return result.message;
  if (!result.changed) return `"${title}" already runs in ${label(result.mode)}; nothing changed.`;
  const when = result.live === "next_tool_call"
    ? "It applies at once: the chat's next step, in the running turn too, runs in the new mode."
    : result.live === "safe_point" && result.waitingFor === "agent"
      ? "The chat is running an agent: its turn keeps the old mode until the agent finishes, then stops and PPM continues the chat in the new mode."
      : result.live === "safe_point"
      ? "It applies at once: the running turn stops between two steps, once no command is running, and PPM continues the chat in the new mode."
      : result.restart === "after-turn"
        ? "Its running turn finishes in the old mode; the new one applies from its next turn."
        : result.restart === "now"
          ? "Its idle session was restarted, so its next message starts in the new mode."
          : "Its next message starts in the new mode.";
  const who = result.allowedBy === "card" ? " (the user allowed it)"
    : result.allowedBy === "project" ? " (the user had allowed Bypass for this project)" : "";
  return `"${title}" changed from ${label(result.from)} to ${label(result.to)}${who}. ${when}`;
}
