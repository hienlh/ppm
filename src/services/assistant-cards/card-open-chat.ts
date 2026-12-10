/**
 * The chat a manager's report card opens for the user: the chat the report named (`aboutChat`),
 * else the chat working on the report's task (`aboutTask`), as `pickCardOpenChat` decides. Read
 * live every time a card is read, so a task handed to another chat since the card was filed opens
 * that chat, and a renamed chat shows its new title. Only a chat of the card's own project counts:
 * a session id stored on a card is never a way into another project.
 */
import { getSessionProjectPath, getSessionProvider, resolveMigratedSession } from "../db.service.ts";
import { sessionDisplayTitle } from "../session-display-title.ts";
import { projectKey as keyOf } from "../project-name-for-path.ts";
import { getTask } from "../ppm-tasks/ppm-tasks-read.ts";
import { pickCardOpenChat, type CardOpenChat } from "../../shared/assistant-cards.ts";
import type { CardRow } from "./assistant-cards-db.ts";

/** What the resolver reads; the live database by default, swapped in tests. */
export interface CardOpenChatEnv {
  /** The chat as PPM knows it now, or null when PPM has no record of it. */
  session(id: string): { sessionId: string; projectKey: string; providerId: string; title: string } | null;
  /** A task's project and working chat; null for a task that is gone. */
  task(id: string): { projectKey: string; workingSessionId: string | null } | null;
}

const DEFAULT_PROVIDER = "claude";

export const liveCardOpenChatEnv: CardOpenChatEnv = {
  session(id) {
    // A Codex chat renamed during its first turn is found under the id it goes by now.
    const sessionId = resolveMigratedSession(id);
    const path = getSessionProjectPath(sessionId);
    if (!path) return null;
    return {
      sessionId, projectKey: keyOf(path),
      providerId: getSessionProvider(sessionId) ?? DEFAULT_PROVIDER,
      title: sessionDisplayTitle(sessionId) || "Chat",
    };
  },
  task(id) {
    const task = getTask(id);
    if (!task || task.deletedAt !== null) return null;
    return { projectKey: task.projectKey, workingSessionId: task.workingSessionId };
  },
};

export function resolveCardOpenChat(
  row: Pick<CardRow, "kind" | "sessionId" | "projectKey" | "payload">, env: CardOpenChatEnv = liveCardOpenChatEnv,
): CardOpenChat | null {
  const project = row.projectKey;
  if (!project) return null;
  const chatOf = (id: string | null | undefined): Omit<CardOpenChat, "via"> | null => {
    if (!id) return null;
    const found = env.session(id);
    if (!found || found.projectKey !== project) return null;
    return { sessionId: found.sessionId, providerId: found.providerId, title: found.title };
  };
  const manager = row.sessionId ? resolveManager(row.sessionId, env) : null;
  const card = { kind: row.kind, sessionId: manager };
  const named = chatOf(row.payload.aboutChat?.sessionId);
  let taskChat: Omit<CardOpenChat, "via"> | null = null;
  const about = row.payload.aboutTask;
  if (about) {
    const task = env.task(about.taskId);
    if (task && task.projectKey === project) {
      const chat = chatOf(task.workingSessionId);
      if (chat) taskChat = { ...chat, taskRef: about.ref };
    }
  }
  return pickCardOpenChat(card, named, taskChat);
}

/** The manager chat under the id it goes by now, so a renamed manager is still recognised as itself. */
function resolveManager(id: string, env: CardOpenChatEnv): string {
  return env.session(id)?.sessionId ?? id;
}
