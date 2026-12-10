/**
 * `open_for_user` against the live server: the manager table, the device registry, the sessions
 * database, the editor's read rules, the `/ws/global` broker, PPM's link for a phone and the
 * Assistant's Telegram bot. Loaded on the first call, so the endpoint's module stays light.
 */
import { getSessionProjectPath, getSessionProvider, resolveMigratedSession } from "../db.service.ts";
import { sessionDisplayTitle } from "../session-display-title.ts";
import { managerChats } from "../assistant-managers/manager-chats.service.ts";
import { notificationLink } from "../notification-link.ts";
import { resolveTabTarget } from "../tab-tools-mcp/tab-target.ts";
import { userDevices } from "./user-device-registry.ts";
import { userOpenBroker } from "./open-for-user-broker.ts";
import { createOpenForUserLimiter, type OpenForUserEnv } from "./open-for-user-tool.ts";

/** `/project/<name>/editor/<path>`: the address the app opens a project's file at. */
export function fileOpenPath(projectName: string, filePath: string): string {
  return `/project/${encodeURIComponent(projectName)}/editor/${filePath.split("/").map(encodeURIComponent).join("/")}`;
}

export const liveOpenForUserEnv: OpenForUserEnv = {
  now: () => Date.now(),
  isManager: (sessionId) => managerChats.isManagerChat(sessionId),
  device: (sessionId, now) => userDevices.current(sessionId, now),
  session(id) {
    const sessionId = resolveMigratedSession(id);
    const projectPath = getSessionProjectPath(sessionId);
    if (!projectPath) return null;
    return { sessionId, projectPath, providerId: getSessionProvider(sessionId) ?? "claude", title: sessionDisplayTitle(sessionId) || "Chat" };
  },
  resolveFile: (path, binding) => resolveTabTarget(path, binding),
  openInBrowser: (clientId, request) => userOpenBroker.open(clientId, request),
  link: (target) => notificationLink(target.filePath
    ? { project: "", sessionId: "", path: fileOpenPath(target.projectName, target.filePath) }
    : { project: target.projectName, sessionId: target.sessionId ?? "", ...(target.providerId ? { providerId: target.providerId } : {}) }),
  async sendTelegramLink(chatId, label, url) {
    const { assistantTelegramBridge } = await import("../assistant-telegram/assistant-telegram.service.ts");
    return assistantTelegramBridge.sendLink(chatId, label, url);
  },
};

export const liveOpenForUserLimiter = createOpenForUserLimiter();
