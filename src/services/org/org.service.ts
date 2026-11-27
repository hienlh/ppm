/**
 * The agent org chart's writes: who is an agent, whom each one reports to, and a project's
 * departments. Every rule about the shape of the team lives here so the REST routes and, later,
 * the AI's tools enforce the same ones:
 *
 * - an agent is a chat of the same project that is neither a design nor an Assistant session;
 * - a superior is an agent of the same project, that project's manager chat, or an Assistant
 *   session — so the project's rules always apply to everyone under them — and never a chain that
 *   comes back round to the agent itself;
 * - a project's manager reports only to the Assistant;
 * - a department's head is an agent of that project or its manager.
 *
 * Writes are refused while the feature is off; forgetting a deleted chat is not, since the row
 * must go whatever the switch says.
 */
import { basename } from "node:path";
import {
  getDb, getSessionDesignSlug, getSessionProjectPath, getSessionProvider, resolveMigratedSession, sessionIdAliases,
} from "../db.service.ts";
import { configService } from "../config.service.ts";
import { projectKey } from "../project-name-for-path.ts";
import { isAssistantSession } from "../assistant/assistant-session.ts";
import { createLogger } from "../logger.ts";
import {
  cleanOrgLabel, isOrgIcon, ORG_DEFAULT_ICON, ORG_DEPARTMENT_NAME_MAX, ORG_MAX_DEPARTMENTS_PER_PROJECT,
  ORG_MAX_MEMBERS_PER_PROJECT, ORG_TITLE_MAX, type OrgCreatedByKind, type OrgIcon,
} from "../../shared/org.ts";
import {
  clearOrgDepartmentHeads, countActiveOrgDepartments, countActiveOrgMembers, deleteOrgDepartmentRow, deleteOrgMemberRow,
  findOrgDepartmentByName, getOrgDepartmentRow, getOrgMemberRow, insertOrgDepartmentRow, insertOrgMemberRow,
  listOrgMemberRows, patchOrgDepartmentRow, patchOrgMemberRow, repointOrgSuperiors,
  type OrgDepartmentRow, type OrgMemberPatch, type OrgMemberRow,
} from "./org-db.ts";
import { isOrgEnabled } from "./org-settings.ts";

const log = createLogger("org");

/** How far a superior chain is walked looking for a cycle; deeper than any real team. */
const MAX_CHAIN = 32;

export class OrgError extends Error {
  constructor(message: string, readonly status: 400 | 404 | 409 = 400) {
    super(message);
  }
}

export interface OrgProject {
  name: string;
  path: string;
  key: string;
}

/** What the service needs from the rest of PPM; tests pass their own. */
export interface OrgEnv {
  enabled(): boolean;
  projects(): Array<{ name: string; path: string }>;
  /** The project's manager chat, canonical, or null. */
  managerOf(projectKey: string): string | null;
  isAssistantSession(sessionId: string): boolean;
  /** Where and on what the chat runs, as PPM recorded it; null fields where nothing is recorded. */
  sessionFacts(sessionId: string): { projectPath: string | null; providerId: string | null; designSlug: string | null };
  resolve(sessionId: string): string;
  aliases(sessionId: string): string[];
  changed(projectNames: string[]): void;
  now(): number;
  newId(): string;
}

const realEnv: OrgEnv = {
  enabled: isOrgEnabled,
  projects: () => configService.get("projects"),
  managerOf: (key) => {
    const row = getDb().query("SELECT session_id FROM manager_chats WHERE project_key = ?").get(key) as { session_id: string } | null;
    return row ? resolveMigratedSession(row.session_id) : null;
  },
  isAssistantSession: (id) => isAssistantSession(id),
  sessionFacts: (id) => ({
    projectPath: getSessionProjectPath(id),
    providerId: getSessionProvider(id),
    designSlug: getSessionDesignSlug(id),
  }),
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  // Loaded on use: the announcement reaches the global socket, which loads after the services.
  changed: (projectNames) => {
    void import("./org-announce.ts")
      .then(({ announceOrgChanged }) => announceOrgChanged(projectNames))
      .catch((e) => log.warn(`could not announce an org change: ${(e as Error).message}`));
  },
  now: () => Date.now(),
  newId: () => crypto.randomUUID(),
};

export interface AddMemberInput {
  project: string;
  sessionId: string;
  title: unknown;
  icon?: unknown;
  superiorSessionId?: string | null;
  departmentId?: string | null;
  /** Used only when PPM has no provider recorded for the chat. */
  providerId?: string;
  createdBy?: { kind: OrgCreatedByKind; sessionId?: string | null };
}

export interface UpdateMemberInput {
  title?: unknown;
  icon?: unknown;
  superiorSessionId?: string | null;
  departmentId?: string | null;
}

export interface AddDepartmentInput {
  project: string;
  name: unknown;
  headSessionId?: string | null;
}

export interface UpdateDepartmentInput {
  name?: unknown;
  headSessionId?: string | null;
}

export function createOrgService(env: OrgEnv = realEnv) {
  function requireEnabled(): void {
    if (!env.enabled()) throw new OrgError("The agent org chart is turned off", 409);
  }

  function project(name: string): OrgProject {
    const found = env.projects().find((p) => p.name === name);
    if (!found) throw new OrgError(`No project named "${name}"`, 404);
    return { name: found.name, path: found.path, key: projectKey(found.path) };
  }

  /** The name the chart shows for a project key: the registered project's, else its folder's. */
  function nameForKey(key: string): string {
    return env.projects().find((p) => projectKey(p.path) === key)?.name ?? basename(key);
  }

  function memberOf(sessionId: string): OrgMemberRow | null {
    return getOrgMemberRow(env.aliases(sessionId));
  }

  function requireMember(sessionId: string): OrgMemberRow {
    const row = memberOf(sessionId);
    if (!row) throw new OrgError("That chat is not an agent", 404);
    return row;
  }

  function title(value: unknown): string {
    const text = cleanOrgLabel(value, ORG_TITLE_MAX);
    if (!text) throw new OrgError(`A title is required, one line of at most ${ORG_TITLE_MAX} characters`);
    return text;
  }

  function icon(value: unknown): OrgIcon {
    if (value === undefined || value === null) return ORG_DEFAULT_ICON;
    if (!isOrgIcon(value)) throw new OrgError("That icon is not one an agent can carry");
    return value;
  }

  /**
   * The superior to store for `member` (canonical id) in `key`, or why it may not be. `isManager`
   * is whether the member is that project's manager chat, which reports only to the Assistant.
   */
  function checkSuperior(member: string, key: string, asked: string | null | undefined, isManager: boolean): string | null {
    if (asked === undefined || asked === null || asked === "") return null;
    const superior = env.resolve(asked);
    if (superior === member) throw new OrgError("An agent cannot report to itself");
    if (env.isAssistantSession(superior)) return superior;
    if (isManager) throw new OrgError("A project's manager chat reports only to the PPM Assistant");
    if (superior === env.managerOf(key)) return superior;
    const row = memberOf(superior);
    if (!row || row.archivedAt !== null || row.projectKey !== key) {
      throw new OrgError("A superior must be an agent of the same project, its manager chat or the PPM Assistant");
    }
    // Walk up from the new superior: reaching the member means the chain would loop.
    let next: string | null = row.superiorSessionId ? env.resolve(row.superiorSessionId) : null;
    for (let i = 0; next && i < MAX_CHAIN; i++) {
      if (next === member) throw new OrgError("That would make the agent report to one of its own reports");
      const up = memberOf(next);
      next = up?.superiorSessionId ? env.resolve(up.superiorSessionId) : null;
    }
    return superior;
  }

  function checkDepartment(key: string, id: string | null | undefined): string | null {
    if (id === undefined || id === null || id === "") return null;
    const dept = getOrgDepartmentRow(id);
    if (!dept || dept.archivedAt !== null || dept.projectKey !== key) throw new OrgError("No such department in this project", 404);
    return dept.id;
  }

  function checkHead(key: string, asked: string | null | undefined): string | null {
    if (asked === undefined || asked === null || asked === "") return null;
    const head = env.resolve(asked);
    if (head === env.managerOf(key)) return head;
    const row = memberOf(head);
    if (!row || row.archivedAt !== null || row.projectKey !== key) {
      throw new OrgError("A department's head must be an agent of the project or its manager chat");
    }
    return head;
  }

  /**
   * Takes a chat out of the chart's links: whoever reported to it reports to its own superior (or
   * the default when it had none or is not a member), and departments it led lose their head.
   * Runs in the caller's transaction.
   */
  function unlinkChat(ids: string[], member: OrgMemberRow | null, now: number): void {
    const to = member?.superiorSessionId ?? null;
    repointOrgSuperiors(ids, to && ids.includes(to) ? null : to, now);
    clearOrgDepartmentHeads(ids);
  }

  return {
    nameForKey,

    addMember(input: AddMemberInput): OrgMemberRow {
      requireEnabled();
      const target = project(input.project);
      const sessionId = env.resolve(input.sessionId);
      if (env.isAssistantSession(sessionId)) throw new OrgError("A PPM Assistant session cannot be an agent");
      const facts = env.sessionFacts(sessionId);
      if (facts.designSlug) throw new OrgError("A design chat cannot be an agent");
      if (!facts.projectPath) throw new OrgError(`No chat with that id in ${target.name}`, 404);
      if (projectKey(facts.projectPath) !== target.key) throw new OrgError(`That chat belongs to another project, not ${target.name}`);
      const providerId = facts.providerId ?? input.providerId;
      if (!providerId) throw new OrgError("PPM does not know which provider runs that chat");
      if (memberOf(sessionId)) throw new OrgError("That chat is already an agent", 409);
      if (countActiveOrgMembers(target.key) >= ORG_MAX_MEMBERS_PER_PROJECT) {
        throw new OrgError(`${target.name} already has ${ORG_MAX_MEMBERS_PER_PROJECT} agents`, 409);
      }
      const isManager = env.managerOf(target.key) === sessionId;
      const now = env.now();
      const row: OrgMemberRow = {
        sessionId,
        providerId,
        projectKey: target.key,
        title: title(input.title),
        icon: icon(input.icon),
        superiorSessionId: checkSuperior(sessionId, target.key, input.superiorSessionId, isManager),
        departmentId: checkDepartment(target.key, input.departmentId),
        createdByKind: input.createdBy?.kind ?? "user",
        createdBySession: input.createdBy?.sessionId ? env.resolve(input.createdBy.sessionId) : null,
        createdAt: now,
        updatedAt: now,
        archivedAt: null,
      };
      insertOrgMemberRow(row);
      env.changed([target.name]);
      return row;
    },

    updateMember(sessionId: string, input: UpdateMemberInput): OrgMemberRow {
      requireEnabled();
      const row = requireMember(sessionId);
      const self = env.resolve(row.sessionId);
      const patch: OrgMemberPatch = {};
      if (input.title !== undefined) patch.title = title(input.title);
      if (input.icon !== undefined) patch.icon = icon(input.icon);
      if (input.superiorSessionId !== undefined) {
        patch.superiorSessionId = checkSuperior(self, row.projectKey, input.superiorSessionId, env.managerOf(row.projectKey) === self);
      }
      if (input.departmentId !== undefined) patch.departmentId = checkDepartment(row.projectKey, input.departmentId);
      if (Object.keys(patch).length > 0) {
        patchOrgMemberRow(row.sessionId, patch, env.now());
        env.changed([nameForKey(row.projectKey)]);
      }
      return memberOf(self)!;
    },

    /** Keeps the agent's row and chat but takes it off the active team; its reports move up. */
    archiveMember(sessionId: string): OrgMemberRow {
      requireEnabled();
      const row = requireMember(sessionId);
      if (row.archivedAt !== null) return row;
      const ids = env.aliases(row.sessionId);
      const now = env.now();
      getDb().transaction(() => {
        unlinkChat(ids, row, now);
        patchOrgMemberRow(row.sessionId, { archivedAt: now }, now);
      })();
      env.changed([nameForKey(row.projectKey)]);
      return memberOf(row.sessionId)!;
    },

    /** Brings an archived agent back; a superior that is no longer valid is dropped, not kept. */
    restoreMember(sessionId: string): OrgMemberRow {
      requireEnabled();
      const row = requireMember(sessionId);
      if (row.archivedAt === null) return row;
      if (countActiveOrgMembers(row.projectKey) >= ORG_MAX_MEMBERS_PER_PROJECT) {
        throw new OrgError(`${nameForKey(row.projectKey)} already has ${ORG_MAX_MEMBERS_PER_PROJECT} agents`, 409);
      }
      const self = env.resolve(row.sessionId);
      let superior: string | null = null;
      try {
        superior = checkSuperior(self, row.projectKey, row.superiorSessionId, env.managerOf(row.projectKey) === self);
      } catch {
        superior = null;
      }
      let department: string | null = null;
      try {
        department = checkDepartment(row.projectKey, row.departmentId);
      } catch {
        department = null;
      }
      const now = env.now();
      getDb().query("UPDATE org_members SET archived_at = NULL, superior_session_id = ?, department_id = ?, updated_at = ? WHERE session_id = ?")
        .run(superior, department, now, row.sessionId);
      env.changed([nameForKey(row.projectKey)]);
      return memberOf(self)!;
    },

    /** Takes the role away: the chat stays, as an ordinary chat. */
    removeMember(sessionId: string): boolean {
      requireEnabled();
      const row = requireMember(sessionId);
      const ids = env.aliases(row.sessionId);
      const now = env.now();
      getDb().transaction(() => {
        unlinkChat(ids, row, now);
        deleteOrgMemberRow(row.sessionId);
      })();
      env.changed([nameForKey(row.projectKey)]);
      return true;
    },

    addDepartment(input: AddDepartmentInput): OrgDepartmentRow {
      requireEnabled();
      const target = project(input.project);
      const name = cleanOrgLabel(input.name, ORG_DEPARTMENT_NAME_MAX);
      if (!name) throw new OrgError(`A department name is required, one line of at most ${ORG_DEPARTMENT_NAME_MAX} characters`);
      if (findOrgDepartmentByName(target.key, name)) throw new OrgError(`${target.name} already has a department named "${name}"`, 409);
      if (countActiveOrgDepartments(target.key) >= ORG_MAX_DEPARTMENTS_PER_PROJECT) {
        throw new OrgError(`${target.name} already has ${ORG_MAX_DEPARTMENTS_PER_PROJECT} departments`, 409);
      }
      const row: OrgDepartmentRow = {
        id: env.newId(),
        projectKey: target.key,
        name,
        headSessionId: checkHead(target.key, input.headSessionId),
        createdAt: env.now(),
        archivedAt: null,
      };
      insertOrgDepartmentRow(row);
      env.changed([target.name]);
      return row;
    },

    updateDepartment(id: string, input: UpdateDepartmentInput): OrgDepartmentRow {
      requireEnabled();
      const dept = getOrgDepartmentRow(id);
      if (!dept || dept.archivedAt !== null) throw new OrgError("No such department", 404);
      const patch: Partial<Pick<OrgDepartmentRow, "name" | "headSessionId">> = {};
      if (input.name !== undefined) {
        const name = cleanOrgLabel(input.name, ORG_DEPARTMENT_NAME_MAX);
        if (!name) throw new OrgError(`A department name is required, one line of at most ${ORG_DEPARTMENT_NAME_MAX} characters`);
        const clash = findOrgDepartmentByName(dept.projectKey, name);
        if (clash && clash.id !== dept.id) throw new OrgError(`There is already a department named "${name}"`, 409);
        patch.name = name;
      }
      if (input.headSessionId !== undefined) patch.headSessionId = checkHead(dept.projectKey, input.headSessionId);
      if (Object.keys(patch).length > 0) {
        patchOrgDepartmentRow(id, patch);
        env.changed([nameForKey(dept.projectKey)]);
      }
      return getOrgDepartmentRow(id)!;
    },

    /** Deletes the department; its agents stay, in no department. */
    removeDepartment(id: string): boolean {
      requireEnabled();
      const dept = getOrgDepartmentRow(id);
      if (!dept) throw new OrgError("No such department", 404);
      deleteOrgDepartmentRow(id, env.now());
      env.changed([nameForKey(dept.projectKey)]);
      return true;
    },

    /**
     * A deleted chat leaves the chart: its member row goes, anyone it led reports to its own
     * superior, and departments it headed lose their head. Runs whether or not the feature is on.
     */
    forgetSession(sessionId: string): void {
      const ids = env.aliases(sessionId);
      const row = getOrgMemberRow(ids);
      const now = env.now();
      const touched = new Set<string>();
      if (row) touched.add(row.projectKey);
      for (const m of listOrgMemberRows()) if (m.superiorSessionId && ids.includes(m.superiorSessionId)) touched.add(m.projectKey);
      getDb().transaction(() => {
        unlinkChat(ids, row, now);
        if (row) deleteOrgMemberRow(row.sessionId);
      })();
      if (touched.size > 0) env.changed([...touched].map(nameForKey));
    },
  };
}

export type OrgService = ReturnType<typeof createOrgService>;

export const orgService = createOrgService();
