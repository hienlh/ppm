import type { Command } from "commander";
import { inAiChat } from "../../services/ai-chat-env.ts";
import { serverRequest, ServerDownError } from "../utils/ppm-server-client.ts";
import { CHAT_MODE_LABELS, CHAT_PERMISSION_MODES, isModeRaise, parseChatPermissionMode } from "../../shared/chat-permission-mode.ts";
import type { ChatModeChangeResponse } from "../../shared/chat-mode-change-api.ts";
import { C, fail, resolveChatTarget, run, sessionSub, type ChatTarget } from "./chat-cmd-request.ts";

/**
 * `ppm chat mode <session-id> <mode>`: switches one chat's permission mode through the running PPM
 * (`POST /chat/sessions/:id/permission-mode`). Making a chat stricter happens at once. Giving it
 * more rights shows a card in that chat — in PPM, and on Telegram where the chat's cards go — and
 * the command waits for the user's answer (up to an hour; Ctrl+C gives up and takes the card back).
 *
 * From an AI chat's shell a raise is refused before anything is asked (advisory, like every "refused
 * from an AI chat" in the CLI): the PPM Assistant and manager chats have `session_set_mode` for that.
 * With no PPM running a lowered mode is stored directly; a raise is refused, since nobody can be asked.
 */

/** How long the command waits for the user's answer to the card: the card's own hour, and a margin. */
const RAISE_WAIT_MS = 61 * 60_000;
const MODES_HELP = CHAT_PERMISSION_MODES.join(", ");

const label = (mode: string): string => CHAT_MODE_LABELS[mode as keyof typeof CHAT_MODE_LABELS] ?? mode;

/** Stores a lowered mode with no server running: no subprocess exists to restart. */
async function storeDirectly(t: ChatTarget, mode: string): Promise<void> {
  const db = await import("../../services/db.service.ts");
  const current = db.getStoredPermissionModeAnyAlias(t.id);
  if (!current || isModeRaise(current, mode)) {
    fail("No PPM is running, so nobody can approve giving this chat more rights. Start PPM and run this again.");
  }
  console.error(`${C.dim}No PPM is running: storing the mode directly.${C.reset}`);
  db.setSessionPermissionMode(t.id, mode);
  console.log(`${C.green}Mode:${C.reset} ${t.id} ${label(current)} → ${label(mode)}. Its next message starts in it.`);
}

export async function changeChatModeCommand(t: ChatTarget, rawMode: string, reason?: string): Promise<void> {
  const mode = parseChatPermissionMode(rawMode);
  if (!mode) fail(`"${rawMode}" is not a mode; use one of: ${MODES_HELP} (or ask, edits, bypass)`);
  let result: ChatModeChangeResponse;
  try {
    // A raise is decided on the server, from the mode the chat really runs in; the shell's mark
    // only stops an AI from asking at all.
    if (inAiChat()) {
      const db = await import("../../services/db.service.ts");
      const stored = db.getStoredPermissionModeAnyAlias(t.id);
      if (!stored || isModeRaise(stored, mode)) {
        fail("Not run from an AI chat: giving a chat more rights is the user's call. PPM Assistant and manager chats can ask with session_set_mode; anyone else, ask the user.");
      }
    }
    console.error(`${C.dim}If this gives the chat more rights, a card asks the user in that chat (PPM, Telegram) and this waits for the answer.${C.reset}`);
    result = await serverRequest<ChatModeChangeResponse>(
      "POST", `/project/${encodeURIComponent(t.project)}${sessionSub(t.id, "/permission-mode")}`,
      { mode, ...(reason ? { reason } : {}) },
      { timeoutMs: RAISE_WAIT_MS, progress: true },
    );
  } catch (e) {
    if (e instanceof ServerDownError) return storeDirectly(t, mode);
    throw e;
  }
  if (!result.changed) {
    console.log(`${C.dim}${result.message}${C.reset}`);
    return;
  }
  console.log(`${C.green}Mode:${C.reset} ${result.sessionId} ${label(result.from)} → ${label(result.to)}${result.allowedBy === "card" ? " (allowed on the card)" : result.allowedBy === "project" ? " (Bypass already allowed for this project)" : ""}`);
  console.log(`${C.dim}${result.message}${C.reset}`);
}

export function registerChatModeCommand(chat: Command): void {
  chat
    .command("mode <session-id> <mode>")
    .description(`Switch a chat's permission mode (${MODES_HELP}); more rights wait for the user's approval on a card`)
    .option("-p, --project <name>", "The chat's project (default: the one PPM recorded for it)")
    .option("--reason <text>", "Why, shown on the card when the chat gets more rights")
    .action((id: string, mode: string, opts: { project?: string; reason?: string }) =>
      run(async () => changeChatModeCommand(await resolveChatTarget(id, opts.project), mode, opts.reason))());
}
