/**
 * "What is this chat working on": the open task each chat is named the working session of, for
 * views that show many chats at once (the org chart). One query over the `working_session_id`
 * index for every chat asked, where `listTasks({ workingSessionId })` reads the whole open list
 * and filters it in JS.
 */
import { getDb, resolveMigratedSession, sessionIdAliases } from "../db.service.ts";

export interface WorkingTask {
  id: string;
  number: number;
  title: string;
  projectKey: string;
}

/** SQLite's default limit on bound parameters is far above this; batches keep each query small. */
const BATCH = 400;

/**
 * For each chat in `sessionIds`, its open task in a switched-on project — the most recently
 * updated one when it works on several — keyed by the chat's canonical id. A task names the
 * chat by whatever id it had when it was assigned, so every alias of each chat is matched.
 */
export function workingTasksForSessions(sessionIds: Iterable<string>): Map<string, WorkingTask> {
  const owner = new Map<string, string>();
  for (const id of sessionIds) {
    const canonical = resolveMigratedSession(id);
    for (const alias of sessionIdAliases(canonical)) owner.set(alias, canonical);
  }
  const out = new Map<string, WorkingTask & { updatedAt: number }>();
  const aliases = [...owner.keys()];
  for (let i = 0; i < aliases.length; i += BATCH) {
    const chunk = aliases.slice(i, i + BATCH);
    const rows = getDb().query(
      `SELECT t.id, t.number, t.title, t.project_key, t.working_session_id, t.updated_at
       FROM tasks t JOIN task_projects p ON p.project_key = t.project_key AND p.enabled = 1
       LEFT JOIN task_statuses s ON s.id = t.status_id
       WHERE t.deleted_at IS NULL AND (s.base_group IS NULL OR s.base_group <> 'closed')
         AND t.working_session_id IN (${chunk.map(() => "?").join(", ")})`,
    ).all(...chunk) as Array<{ id: string; number: number; title: string; project_key: string; working_session_id: string; updated_at: number }>;
    for (const r of rows) {
      const chat = owner.get(r.working_session_id);
      if (!chat) continue;
      const seen = out.get(chat);
      if (seen && seen.updatedAt >= r.updated_at) continue;
      out.set(chat, { id: r.id, number: r.number, title: r.title, projectKey: r.project_key, updatedAt: r.updated_at });
    }
  }
  return new Map([...out].map(([chat, { updatedAt: _, ...task }]) => [chat, task]));
}
