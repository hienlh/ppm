import { configService } from "../config.service.ts";
import { getSessionProjectPath, sessionIdAliases } from "../db.service.ts";
import {
  PROJECT_BYPASS_APPROVAL_KEY, projectBypassApprovalOf, projectDefaultModeOf, type ChatPermissionMode,
} from "../../shared/chat-permission-mode.ts";

/**
 * The mode a project starts its new chats in (Project menu → Permissions), as the server reads
 * it: the `defaultPermissionMode` key of the project's settings JSON. Null when the project sets
 * none, when the path is not a registered project (the PPM Assistant's own work dir is not one),
 * and when the settings cannot be read — a failed read must never pick a mode.
 *
 * Where it applies (a chat with no mode of its own): `chat.service.ts` before a turn, the chat
 * socket's greeting and its idea of a chat's mode (`chat-deliver-user-message.ts`), the session
 * tools (`collab-context.ts`), and `/chat/prepare` for a new tab.
 */
export function projectDefaultModeForPath(projectPath: string | null | undefined): ChatPermissionMode | null {
  if (!projectPath) return null;
  try {
    if (!configService.get("projects").some((p) => p.path === projectPath)) return null;
    return projectDefaultModeOf(configService.getProjectSettings(projectPath));
  } catch {
    return null;
  }
}

/**
 * Whether raising a chat of the project to Bypass needs no card: the user allowed it once for the
 * project on a card, which only the server records. The project's mode for new chats is not enough,
 * because anything holding PPM's token can set that one (an AI chat through `ppm projects settings`).
 * False when unreadable.
 */
export function projectBypassAllowed(projectPath: string | null | undefined): boolean {
  if (!projectPath) return false;
  try {
    if (!configService.get("projects").some((p) => p.path === projectPath)) return false;
    return projectBypassApprovalOf(configService.getProjectSettings(projectPath)) !== null;
  } catch {
    return false;
  }
}

/** Records that the user allowed Bypass for the project's chats on a mode card. Only the server writes it. */
export function recordProjectBypassApproval(projectPath: string): void {
  configService.setProjectSettings(projectPath, { [PROJECT_BYPASS_APPROVAL_KEY]: { at: new Date().toISOString() } });
}

/** The project default of the project a session belongs to, under any id the session has had. */
export function projectDefaultModeForSession(sessionId: string): ChatPermissionMode | null {
  try {
    for (const id of sessionIdAliases(sessionId)) {
      const path = getSessionProjectPath(id);
      if (path) return projectDefaultModeForPath(path);
    }
  } catch {
    // An unreadable database answers "no project default", as a missing one does.
  }
  return null;
}
