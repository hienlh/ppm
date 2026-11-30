import type { ChatModeChangeEnv } from "./chat-mode-change.ts";
import { projectBypassAllowed, recordProjectBypassApproval } from "./project-chat-mode.ts";

/**
 * The running server's {@link ChatModeChangeEnv}: the mode a chat runs in as the chat socket knows
 * it, the session tools' card broker (whose `mode` cards neither Full mode nor a remembered rule
 * answers), and the socket's own way of putting a mode in force. Loaded on first use, because the
 * chat socket loads after the modules that call this.
 */
export async function liveChatModeChangeEnv(): Promise<ChatModeChangeEnv> {
  const chat = await import("../../server/ws/chat.ts");
  const { collabApprovalBroker } = await import("../session-collab/collab-approval-broker.ts");
  return {
    currentMode: (sessionId, providerId) => chat.chatTargetMode(sessionId, providerId).mode,
    approve: (askIn, input, signal) => collabApprovalBroker.request(askIn, input, signal),
    apply: (sessionId, mode) => chat.applyChatPermissionMode(sessionId, mode),
    bypassAllowed: (target) => projectBypassAllowed(target.projectPath),
    recordBypassAllowed: (target) => { if (target.projectPath) recordProjectBypassApproval(target.projectPath); },
  };
}

/** Whether an extension bound the chat with a tool policy, which then decides its mode; true when unreadable. */
export async function boundWithToolPolicy(sessionId: string): Promise<boolean> {
  try {
    const { sessionBindingFor } = await import("../extension-session-binding.service.ts");
    return !!sessionBindingFor(sessionId)?.toolPolicy;
  } catch {
    return true;
  }
}
