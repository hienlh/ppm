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
import {
  getDb, getSessionDesignSlug, getSessionProjectPath, getSessionProvider, resolveMigratedSession, sessionIdAliases,
} from "../db.service.ts";
import { configService } from "../config.service.ts";
import { projectKey } from "../project-name-for-path.ts";
import { isAssistantSession } from "../assistant/assistant-session.ts";
import { createLogger } from "../logger.ts";
import {
  cleanOrgLabel, ORG_DEPARTMENT_NAME_MAX, ORG_MAX_DEPARTMENTS_PER_PROJECT, ORG_MAX_MEMBERS_PER_PROJECT, type OrgCreatedByKind,
} from "../../shared/org.ts";
import {
  clearOrgDepartmentHeads, countActiveOrgDepartments, countActiveOrgMembers, deleteOrgDepartmentRow, deleteOrgMemberRow,
  findOrgDepartmentByName, getOrgDepartmentRow, getOrgMemberRow, insertOrgDepartmentRow, insertOrgMemberRow,
  listOrgDepartmentRows, listOrgMemberRows, patchOrgDepartmentRow, patchOrgMemberRow, repointOrgSuperiors,
  type OrgDepartmentRow, type OrgMemberPatch, type OrgMemberRow,
} from "./org-db.ts";
import { createOrgChecks, OrgError, type OrgEnv, type OrgProject } from "./org-checks.ts";
import { isOrgEnabled } from "./org-settings.ts";

export { OrgError, type OrgEnv, type OrgProject } from "./org-checks.ts";

const log = createLogger("org");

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

  const { project, nameForKey, memberOf, requireMember, title, icon, checkSuperior, checkDepartment, checkHead } = createOrgChecks(env);

  /**
   * Takes a chat out of the chart's links: whoever reported to it moves up to its superior when
   * that is another live agent of the project, and otherwise to no explicit superior — which reads
   * as the project's manager, else the Assistant, so a later manager picks them up. Departments it
   * led lose their head. Runs in the caller's transaction.
   */
  function unlinkChat(ids: string[], member: OrgMemberRow | null, now: number): void {
    const up = member?.superiorSessionId ? env.resolve(member.superiorSessionId) : null;
    const upRow = up && !ids.includes(up) ? memberOf(up) : null;
    const to = upRow && upRow.archivedAt === null && upRow.projectKey === member!.projectKey ? up : null;
    repointOrgSuperiors(ids, to, now);
    clearOrgDepartmentHeads(ids);
  }

  /** Whether the row is the project's current manager, whose reports and departments stay put. */
  const isCurrentManager = (row: OrgMemberRow) => env.managerOf(row.projectKey) === env.resolve(row.sessionId);

  return {
    nameForKey,

    /**
     * Whether a new agent with these details would be accepted, before a chat is created for it:
     * the same title, icon, headcount, superior and department checks `addMember` makes, which
     * return the project. A chat created and then refused would be an orphan nobody asked for.
     */
    checkNewAgent(input: Pick<AddMemberInput, "project" | "title" | "icon" | "superiorSessionId" | "departmentId">): OrgProject {
      requireEnabled();
      const target = project(input.project);
      title(input.title);
      icon(input.icon);
      if (countActiveOrgMembers(target.key) >= ORG_MAX_MEMBERS_PER_PROJECT) {
        throw new OrgError(`${target.name} already has ${ORG_MAX_MEMBERS_PER_PROJECT} agents`, 409);
      }
      // The chat does not exist yet, so nothing can be its own superior or sit below it.
      checkSuperior("", target.key, input.superiorSessionId, false);
      checkDepartment(target.key, input.departmentId);
      return target;
    },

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

    /**
     * What `updateMember` would store for this input, every check made and nothing written: the
     * member as it stands and the normalised changes. Lets a card show the exact change before the
     * user is asked; `updateMember` applies it.
     */
    planMemberUpdate(sessionId: string, input: UpdateMemberInput): { row: OrgMemberRow; patch: OrgMemberPatch } {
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
      return { row, patch };
    },

    updateMember(sessionId: string, input: UpdateMemberInput): OrgMemberRow {
      const { row, patch } = this.planMemberUpdate(sessionId, input);
      if (Object.keys(patch).length > 0) {
        patchOrgMemberRow(row.sessionId, patch, env.now());
        env.changed([nameForKey(row.projectKey)]);
      }
      return memberOf(env.resolve(row.sessionId))!;
    },

    /** The chat's member row, archived or not, under any of its ids; null for a chat that is no agent. */
    member(sessionId: string): OrgMemberRow | null {
      return memberOf(sessionId);
    },

    /** Keeps the agent's row and chat but takes it off the active team; its reports move up. */
    archiveMember(sessionId: string): OrgMemberRow {
      requireEnabled();
      const row = requireMember(sessionId);
      if (row.archivedAt !== null) return row;
      const ids = env.aliases(row.sessionId);
      const now = env.now();
      // Archiving the manager's own title row leaves its team where it is: it is still the manager.
      getDb().transaction(() => {
        if (!isCurrentManager(row)) unlinkChat(ids, row, now);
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
      // Removing the manager's own title row only drops the title: it is still the manager.
      getDb().transaction(() => {
        if (!isCurrentManager(row)) unlinkChat(ids, row, now);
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

    /** Whether the chat holds an agent row, archived or not: such a chat is kept by clean-ups. */
    isMember(sessionId: string): boolean {
      return memberOf(sessionId) !== null;
    },

    /**
     * A deleted chat leaves the chart: its member row goes, anyone it led moves up (see
     * `unlinkChat`), and departments it headed lose their head. A deleted manager is already gone
     * from `manager_chats` here, so its reports fall back to no explicit superior. Runs whether or
     * not the feature is on.
     */
    forgetSession(sessionId: string): void {
      const ids = env.aliases(sessionId);
      const row = getOrgMemberRow(ids);
      const now = env.now();
      const touched = new Set<string>();
      if (row) touched.add(row.projectKey);
      for (const m of listOrgMemberRows()) if (m.superiorSessionId && ids.includes(m.superiorSessionId)) touched.add(m.projectKey);
      for (const d of listOrgDepartmentRows()) if (d.headSessionId && ids.includes(d.headSessionId)) touched.add(d.projectKey);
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
