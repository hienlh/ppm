/**
 * Whose a chat is, for the chat alerts (`child-chat-alerts.ts`): its project, whether that
 * project's manager handed it work, and the open task it works on. Read from the database each
 * time, on the checker's tick — never from a lifecycle listener.
 */
import { basename } from "node:path";
import { getDb, getSessionDesignSlug, getSessionProjectPath, getSessionTitle, resolveMigratedSession, sessionIdAliases } from "../../db.service.ts";
import { isAssistantSession } from "../../assistant/assistant-session.ts";
import { parentOf } from "../../session-collab/session-links.service.ts";
import { projectKey, projectNameForPath } from "../../project-name-for-path.ts";
import { managerSessionFor } from "../ppm-tasks-write.ts";
import type { ChatTarget } from "./child-chat-alerts.ts";

/** How far up the chain of creators a chat is followed looking for its manager. */
const MAX_ANCESTRY = 32;

/** Whether `ancestor` created this chat, directly or through chats it created. */
function descendsFrom(sessionId: string, ancestor: string): boolean {
  let at: string | null = sessionId;
  for (let i = 0; i < MAX_ANCESTRY && at; i++) {
    at = parentOf(at);
    if (at === ancestor) return true;
  }
  return false;
}

/** The newest open task of the project this chat works on (under any id it went by), or null. */
function openTaskWorkedBy(key: string, sessionId: string): ChatTarget["task"] {
  const ids = sessionIdAliases(sessionId);
  const row = getDb().query(
    `SELECT t.id, t.number, t.title, t.project_key FROM tasks t LEFT JOIN task_statuses s ON s.id = t.status_id
     WHERE t.project_key = ? AND t.deleted_at IS NULL AND t.working_session_id IN (${ids.map(() => "?").join(", ")})
       AND (s.base_group IS NULL OR s.base_group <> 'closed')
     ORDER BY t.number DESC LIMIT 1`,
  ).get(key, ...ids) as { id: string; number: number; title: string; project_key: string } | null;
  return row ? { id: row.id, number: row.number, title: row.title, projectKey: row.project_key } : null;
}

/**
 * Whether another chat handed this one work: it opened it, or the chat works on an open task.
 * Never for a PPM Assistant session, a Design chat or the project's manager chat.
 */
export function worksForAnotherChat(raw: string): boolean {
  const sessionId = resolveMigratedSession(raw);
  if (isAssistantSession(sessionId) || getSessionDesignSlug(sessionId)) return false;
  const path = getSessionProjectPath(sessionId);
  if (!path) return false;
  const key = projectKey(path);
  if (managerSessionFor(key) === sessionId) return false;
  return parentOf(sessionId) !== null || openTaskWorkedBy(key, sessionId) !== null;
}

export function liveChatTarget(raw: string): ChatTarget | null {
  const sessionId = resolveMigratedSession(raw);
  if (isAssistantSession(sessionId)) return null;
  const path = getSessionProjectPath(sessionId);
  if (!path) return null;
  const key = projectKey(path);
  const manager = managerSessionFor(key);
  const task = openTaskWorkedBy(key, sessionId);
  // A Design chat lives in its design's tab and takes no nudges; the manager's own chat is not its child.
  const managed = manager !== null && manager !== sessionId && !getSessionDesignSlug(sessionId)
    && (task !== null || descendsFrom(sessionId, manager));
  return { projectKey: key, projectName: projectNameForPath(path) ?? basename(path), managed, task, chatTitle: getSessionTitle(sessionId) };
}
