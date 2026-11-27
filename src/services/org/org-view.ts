/**
 * `GET /api/org`: the whole chart in one light read — each project's manager, departments, agents
 * and the chats they started — with what each chat is doing now. Nothing here writes; every
 * figure is read again on each call, so the chart never holds state of its own to go stale.
 */
import { basename } from "node:path";
import { configService } from "../config.service.ts";
import { getDb, getSessionProvider, getSessionTitles, resolveMigratedSession, sessionIdAliases } from "../db.service.ts";
import { projectKey } from "../project-name-for-path.ts";
import { getMainSession } from "../assistant/assistant-main-session.ts";
import { workingTasksForSessions, type WorkingTask } from "../ppm-tasks/ppm-tasks-working-session.ts";
import { formatTaskRef } from "../../shared/ppm-tasks-refs.ts";
import {
  ORG_CHILDREN_LISTED, type OrgChatInfo, type OrgChatState, type OrgChildChat, type OrgDepartment, type OrgMemberView,
  type OrgProjectView, type OrgReportsTo, type OrgView,
} from "../../shared/org.ts";
import { listOrgDepartmentRows, listOrgMemberRows, type OrgMemberRow } from "./org-db.ts";
import { isOrgEnabled } from "./org-settings.ts";

export interface OrgViewEnv {
  enabled(): boolean;
  projects(): Array<{ name: string; path: string }>;
  /** Every manager chat, canonical, by project key. */
  managers(): Array<{ projectKey: string; sessionId: string; providerId: string }>;
  mainAssistantSession(): string | null;
  isAssistantSession(sessionId: string): boolean;
  /** The chat's live phase and whether a card waits on the user; null when no turn state is held. */
  liveState(sessionId: string): { phase: string; waitingFor: string | null } | null;
  resolve(sessionId: string): string;
  aliases(sessionId: string): string[];
  providerOf(sessionId: string): string | null;
  titles(sessionIds: string[]): Record<string, string>;
  scheduleCounts(sessionIds: string[]): Map<string, number>;
  workingTasks(sessionIds: string[]): Map<string, WorkingTask>;
  /** Chats the session created, canonical, newest first. */
  childrenOf(sessionId: string): string[];
}

/** Session schedules per chat, every alias of a chat counted under its canonical id. */
function scheduleCounts(sessionIds: string[]): Map<string, number> {
  const owner = new Map<string, string>();
  for (const id of sessionIds) for (const alias of sessionIdAliases(id)) owner.set(alias, id);
  const out = new Map<string, number>();
  const aliases = [...owner.keys()];
  if (aliases.length === 0) return out;
  const rows = getDb().query(
    `SELECT target_session_id AS id, COUNT(*) AS n FROM schedules
     WHERE kind = 'session' AND target_session_id IN (${aliases.map(() => "?").join(", ")}) GROUP BY target_session_id`,
  ).all(...aliases) as Array<{ id: string; n: number }>;
  for (const r of rows) {
    const chat = owner.get(r.id);
    if (chat) out.set(chat, (out.get(chat) ?? 0) + r.n);
  }
  return out;
}

function childrenOf(sessionId: string): string[] {
  const aliases = sessionIdAliases(sessionId);
  const rows = getDb().query(
    `SELECT session_id FROM session_metadata WHERE migrated_to IS NULL AND spawned_by IN (${aliases.map(() => "?").join(", ")})
     ORDER BY created_at DESC, session_id`,
  ).all(...aliases) as Array<{ session_id: string }>;
  return [...new Set(rows.map((r) => resolveMigratedSession(r.session_id)))];
}

/** Loaded on use: the chat registry loads after the services that build this view. */
let liveStateOf: ((id: string) => { phase: string; waitingFor: string | null } | null) | null = null;
async function loadLiveState(): Promise<void> {
  if (liveStateOf) return;
  const { collabLiveState } = await import("../../server/ws/chat.ts");
  liveStateOf = (id) => {
    const live = collabLiveState(id);
    return live ? { phase: live.phase, waitingFor: live.waitingFor } : null;
  };
}

export async function liveOrgViewEnv(): Promise<OrgViewEnv> {
  await loadLiveState();
  const { isAssistantSession } = await import("../assistant/assistant-session.ts");
  return {
    enabled: isOrgEnabled,
    projects: () => configService.get("projects"),
    managers: () => (getDb().query("SELECT project_key, session_id, provider_id FROM manager_chats").all() as
      Array<{ project_key: string; session_id: string; provider_id: string }>)
      .map((r) => ({ projectKey: r.project_key, sessionId: resolveMigratedSession(r.session_id), providerId: r.provider_id })),
    mainAssistantSession: () => getMainSession()?.sessionId ?? null,
    isAssistantSession: (id) => isAssistantSession(id),
    liveState: (id) => liveStateOf?.(id) ?? null,
    resolve: resolveMigratedSession,
    aliases: (id) => sessionIdAliases(id),
    providerOf: getSessionProvider,
    titles: getSessionTitles,
    scheduleCounts,
    workingTasks: (ids) => workingTasksForSessions(ids),
    childrenOf,
  };
}

/** `needs` wins over `working`: a turn stopped on a card is waiting on the user, not working. */
export function orgChatState(live: { phase: string; waitingFor: string | null } | null): OrgChatState {
  if (!live) return "idle";
  if (live.waitingFor) return "needs";
  return live.phase && live.phase !== "idle" ? "working" : "idle";
}

export function buildOrgView(env: OrgViewEnv, filter?: { project?: string }): OrgView {
  const projects = env.projects();
  const nameOfKey = (key: string) => projects.find((p) => projectKey(p.path) === key)?.name ?? basename(key);
  const pathOfKey = (key: string) => projects.find((p) => projectKey(p.path) === key)?.path ?? key;

  const managers = new Map(env.managers().map((m) => [m.projectKey, m]));
  const members = listOrgMemberRows().map((m) => ({ ...m, sessionId: env.resolve(m.sessionId) }));
  const departments = listOrgDepartmentRows().filter((d) => d.archivedAt === null);

  // Project keys in PPM's own order first, then any key only the chart still names.
  const keys: string[] = [];
  const addKey = (k: string) => { if (!keys.includes(k)) keys.push(k); };
  for (const p of projects) {
    const k = projectKey(p.path);
    if (managers.has(k) || members.some((m) => m.projectKey === k) || departments.some((d) => d.projectKey === k)) addKey(k);
  }
  for (const m of members) addKey(m.projectKey);
  for (const d of departments) addKey(d.projectKey);
  const wanted = filter?.project ? keys.filter((k) => nameOfKey(k) === filter.project) : keys;

  // Every chat the view will describe, so titles, schedules and tasks are read in one go each.
  const orgChats = new Set<string>();
  for (const k of wanted) {
    const m = managers.get(k);
    if (m) orgChats.add(m.sessionId);
    for (const member of members) if (member.projectKey === k) orgChats.add(member.sessionId);
  }
  const childLists = new Map<string, { listed: string[]; total: number }>();
  for (const parent of orgChats) {
    const all = env.childrenOf(parent).filter((id) => !orgChats.has(id));
    childLists.set(parent, { listed: all.slice(0, ORG_CHILDREN_LISTED), total: all.length });
  }
  const described = [...orgChats, ...[...childLists.values()].flatMap((c) => c.listed)];
  const titles = env.titles(described);
  const schedules = env.scheduleCounts(described);
  const tasks = env.workingTasks(described);

  const info = (sessionId: string, providerId: string | null): OrgChatInfo => {
    const task = tasks.get(sessionId);
    return {
      sessionId,
      providerId: providerId ?? env.providerOf(sessionId) ?? "claude",
      chatTitle: titles[sessionId] ?? null,
      state: orgChatState(env.liveState(sessionId)),
      schedules: schedules.get(sessionId) ?? 0,
      currentTask: task ? { id: task.id, ref: formatTaskRef(task.number, nameOfKey(task.projectKey)), title: task.title } : null,
    };
  };

  const assistantId = env.mainAssistantSession();
  const reportsTo = (member: OrgMemberRow, k: string, active: Set<string>): OrgReportsTo => {
    const manager = managers.get(k)?.sessionId ?? null;
    const chosen = member.superiorSessionId ? env.resolve(member.superiorSessionId) : null;
    // The manager reports only to the Assistant, whatever its row kept from before it was manager.
    if (member.sessionId === manager) {
      return { kind: "assistant", sessionId: chosen && env.isAssistantSession(chosen) ? chosen : assistantId };
    }
    if (chosen && chosen !== member.sessionId) {
      if (active.has(chosen)) return { kind: "member", sessionId: chosen };
      if (chosen === manager) return { kind: "manager", sessionId: chosen };
      if (env.isAssistantSession(chosen)) return { kind: "assistant", sessionId: chosen };
    }
    if (manager && manager !== member.sessionId) return { kind: "manager", sessionId: manager };
    return { kind: "assistant", sessionId: assistantId };
  };

  const views: OrgProjectView[] = wanted.map((k) => {
    const name = nameOfKey(k);
    const manager = managers.get(k);
    const mine = members.filter((m) => m.projectKey === k);
    const active = new Set(mine.filter((m) => m.archivedAt === null).map((m) => m.sessionId));
    const ordered = [...mine.filter((m) => m.archivedAt === null), ...mine.filter((m) => m.archivedAt !== null)];
    const memberViews: OrgMemberView[] = ordered.map((m) => {
      const { sessionId: _s, providerId: _p, ...live } = info(m.sessionId, m.providerId);
      return {
        sessionId: m.sessionId,
        providerId: m.providerId,
        projectName: name,
        title: m.title,
        icon: m.icon,
        superiorSessionId: m.superiorSessionId ? env.resolve(m.superiorSessionId) : null,
        departmentId: m.departmentId,
        createdByKind: m.createdByKind,
        createdBySession: m.createdBySession,
        createdAt: m.createdAt,
        updatedAt: m.updatedAt,
        archivedAt: m.archivedAt,
        ...live,
        reportsTo: reportsTo(m, k, active),
      };
    });
    // A manager holding a member row is one parent, not two.
    const parents = [...new Set([...(manager ? [manager.sessionId] : []), ...mine.map((m) => m.sessionId)])];
    const children: OrgChildChat[] = [];
    const childCounts: Record<string, number> = {};
    for (const parent of parents) {
      const list = childLists.get(parent);
      if (!list || list.total === 0) continue;
      childCounts[parent] = list.total;
      for (const id of list.listed) children.push({ ...info(id, null), parentSessionId: parent });
    }
    const depts: OrgDepartment[] = departments.filter((d) => d.projectKey === k).map((d) => ({
      id: d.id,
      projectName: name,
      name: d.name,
      headSessionId: d.headSessionId ? env.resolve(d.headSessionId) : null,
      createdAt: d.createdAt,
    }));
    return {
      name,
      path: pathOfKey(k),
      manager: manager ? info(manager.sessionId, manager.providerId) : null,
      departments: depts,
      members: memberViews,
      children,
      childCounts,
    };
  });

  return { enabled: env.enabled(), assistant: { sessionId: assistantId }, projects: views };
}
