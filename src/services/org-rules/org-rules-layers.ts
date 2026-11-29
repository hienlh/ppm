/**
 * Which layers of rules a chat receives. A chat is one of three things to the org rules:
 *
 * - an agent or a project's manager chat: global, project, its department, the `reports` layer of
 *   every superior from the farthest to the nearest, and its own `self` layer;
 * - a child chat (created by an org chat, `spawned_by`): global, project and the `reports` layers
 *   of its creator and of the creator's superiors — no department and no self;
 * - anything else gets none.
 *
 * Superiors are read through `resolveReportsTo`, never from `superior_session_id`: the manager
 * reports only to the Assistant whatever its row says.
 */
import { getDb, getSessionTitle, resolveMigratedSession, sessionIdAliases } from "../db.service.ts";
import { isAssistantSession } from "../assistant/assistant-session.ts";
import { getMainSession } from "../assistant/assistant-main-session.ts";
import { configService } from "../config.service.ts";
import { isOrgEnabled } from "../org/org-settings.ts";
import { resolveReportsTo } from "../org/org-reports-to.ts";
import { childrenOf as childrenOfSession } from "../session-collab/session-links.service.ts";
import { getOrgMemberRow, listOrgMemberRows, type OrgMemberRow } from "../org/org-db.ts";
import { projectKey as keyOfPath } from "../project-name-for-path.ts";
import { ORG_GLOBAL_SCOPE_ID } from "../../shared/org.ts";
import type { OrgRuleScope, OrgRulesSubjectKind } from "../../shared/org-rules.ts";

/** How far a chain of superiors or of `spawned_by` is followed; deeper than any real team. */
const MAX_CHAIN = 32;
const MAX_SPAWN_WALK = 8;

/** What the rules code needs from the rest of PPM; tests pass their own. */
export interface OrgRulesEnv {
  enabled(): boolean;
  projects(): Array<{ name: string; path: string }>;
  /** Every manager chat, canonical session id, by project key. */
  managers(): Array<{ projectKey: string; sessionId: string }>;
  mainAssistant(): string | null;
  isAssistantSession(sessionId: string): boolean;
  resolve(sessionId: string): string;
  aliases(sessionId: string): string[];
  /** The chat that created this one, canonical, or null when a person did. */
  spawnedBy(sessionId: string): string | null;
  /** PPM's title for the chat, or null. */
  chatTitle(sessionId: string): string | null;
  /** The chats this one created, canonical. */
  childrenOf(sessionId: string): string[];
}

export const liveOrgRulesEnv: OrgRulesEnv = {
  enabled: isOrgEnabled,
  projects: () => configService.get("projects"),
  managers: () => (getDb().query("SELECT project_key, session_id FROM manager_chats").all() as Array<{ project_key: string; session_id: string }>)
    .map((r) => ({ projectKey: r.project_key, sessionId: resolveMigratedSession(r.session_id) })),
  mainAssistant: () => getMainSession()?.sessionId ?? null,
  isAssistantSession: (id) => isAssistantSession(id),
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  spawnedBy: (id) => {
    const row = getDb().query("SELECT spawned_by FROM session_metadata WHERE session_id = ?").get(resolveMigratedSession(id)) as { spawned_by: string | null } | null;
    return row?.spawned_by ? resolveMigratedSession(row.spawned_by) : null;
  },
  chatTitle: (id) => getSessionTitle(id) ?? null,
  childrenOf: (id) => childrenOfSession(id),
};

export interface RulesSubject {
  kind: Exclude<OrgRulesSubjectKind, "project">;
  sessionId: string;
  projectKey: string;
  /** The department the chat belongs to (agents and managers only). */
  departmentId: string | null;
  /** Superiors whose `reports` layers apply, farthest first. */
  superiors: string[];
}

/** The project key a registered project name stands for, or null. */
export function keyOfProjectName(env: OrgRulesEnv, name: string): string | null {
  const found = env.projects().find((p) => p.name === name);
  return found ? keyOfPath(found.path) : null;
}

/** An active agent row for the chat, under any of its ids. */
function activeMember(env: OrgRulesEnv, sessionId: string): OrgMemberRow | null {
  const row = getOrgMemberRow(env.aliases(sessionId));
  return row && row.archivedAt === null ? row : null;
}

/** Superiors of an org chat, nearest first, ending at the Assistant when there is one. */
function superiorsNearestFirst(env: OrgRulesEnv, sessionId: string, key: string): string[] {
  const managers = new Map(env.managers().map((m) => [m.projectKey, m.sessionId]));
  const out: string[] = [];
  const seen = new Set<string>([sessionId]);
  let cur = sessionId;
  let curKey = key;
  for (let i = 0; i < MAX_CHAIN; i++) {
    const row = getOrgMemberRow(env.aliases(cur));
    const reports = resolveReportsTo(cur, row?.superiorSessionId ?? null, {
      manager: managers.get(curKey) ?? null,
      assistantId: env.mainAssistant(),
      isActiveMember: (id) => activeMember(env, id)?.projectKey === curKey,
      isAssistantSession: (id) => env.isAssistantSession(id),
      resolve: (id) => env.resolve(id),
    });
    if (!reports.sessionId || seen.has(reports.sessionId)) break;
    out.push(reports.sessionId);
    seen.add(reports.sessionId);
    if (reports.kind === "assistant") break;
    cur = reports.sessionId;
    curKey = activeMember(env, cur)?.projectKey ?? curKey;
  }
  return out;
}

/** The org chat (manager or active agent) that `sessionId` is, with its project key; null for any other chat. */
function orgChatOf(env: OrgRulesEnv, sessionId: string): { kind: "manager" | "agent"; projectKey: string; member: OrgMemberRow | null } | null {
  const manager = env.managers().find((m) => m.sessionId === sessionId);
  const member = activeMember(env, sessionId);
  if (manager) return { kind: "manager", projectKey: manager.projectKey, member };
  if (member) return { kind: "agent", projectKey: member.projectKey, member };
  return null;
}

/** Whether the chat is a project's manager chat or an active agent. */
export function isOrgChat(env: OrgRulesEnv, sessionId: string): boolean {
  return orgChatOf(env, sessionId) !== null;
}

/** How the chat relates to the org, or null when no org rules apply to it. */
export function subjectOf(env: OrgRulesEnv, sessionId: string): RulesSubject | null {
  const id = env.resolve(sessionId);
  if (env.isAssistantSession(id)) return null;
  const own = orgChatOf(env, id);
  if (own) {
    return {
      kind: own.kind, sessionId: id, projectKey: own.projectKey,
      departmentId: own.member?.departmentId ?? null,
      superiors: superiorsNearestFirst(env, id, own.projectKey).reverse(),
    };
  }
  // A chat an org chat created: found by walking `spawned_by` up to the nearest org chat.
  let ancestor = env.spawnedBy(id);
  for (let i = 0; ancestor && i < MAX_SPAWN_WALK; i++) {
    const creator = orgChatOf(env, ancestor);
    if (creator) {
      return {
        kind: "child", sessionId: id, projectKey: creator.projectKey, departmentId: null,
        // The creator is the child's nearest superior, and its own superiors sit above it.
        superiors: [...superiorsNearestFirst(env, ancestor, creator.projectKey).reverse(), ancestor],
      };
    }
    ancestor = env.spawnedBy(ancestor);
  }
  return null;
}

/** The layers a subject receives, outermost first. */
export function layerScopes(subject: RulesSubject): OrgRuleScope[] {
  const scopes: OrgRuleScope[] = [
    { kind: "global", id: ORG_GLOBAL_SCOPE_ID },
    { kind: "project", id: subject.projectKey },
  ];
  if (subject.departmentId) scopes.push({ kind: "dept", id: subject.departmentId });
  for (const id of subject.superiors) scopes.push({ kind: "reports", id });
  if (subject.kind !== "child") scopes.push({ kind: "self", id: subject.sessionId });
  return scopes;
}

/** Every manager chat and active agent, canonical, once each: the chats rules are written for. */
export function listOrgChats(env: OrgRulesEnv): Array<{ sessionId: string; projectKey: string }> {
  const out = new Map<string, string>();
  for (const m of env.managers()) out.set(m.sessionId, m.projectKey);
  for (const row of listOrgMemberRows()) {
    if (row.archivedAt !== null) continue;
    const id = env.resolve(row.sessionId);
    if (!out.has(id)) out.set(id, row.projectKey);
  }
  return [...out].map(([sessionId, projectKey]) => ({ sessionId, projectKey }));
}

/** The child chat an org chat's subject would have, for checking what such a chat would be sent. */
export function childOf(subject: RulesSubject): RulesSubject {
  return {
    kind: "child", sessionId: `child-of:${subject.sessionId}`, projectKey: subject.projectKey, departmentId: null,
    superiors: [...subject.superiors, subject.sessionId],
  };
}
