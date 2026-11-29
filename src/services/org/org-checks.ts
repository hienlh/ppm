/**
 * The checks every org chart write shares: which project a name is, whether a chat is an agent,
 * and whom an agent may report to or which department it may join. Kept apart from the writes so
 * the routes and, later, the AI's tools reach the same answers.
 */
import { basename } from "node:path";
import { projectKey } from "../project-name-for-path.ts";
import {
  cleanOrgLabel, isOrgIcon, ORG_DEFAULT_ICON, ORG_TITLE_MAX, type OrgIcon,
} from "../../shared/org.ts";
import { getOrgDepartmentRow, getOrgMemberRow, type OrgMemberRow } from "./org-db.ts";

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

/** What the org service needs from the rest of PPM; tests pass their own. */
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

export function createOrgChecks(env: OrgEnv) {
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
    const manager = env.managerOf(key);
    // The manager reports to the Assistant whatever its own row says (a chat can become manager
    // after it joined under someone), so every chain ends there.
    if (superior === manager) return superior;
    const row = memberOf(superior);
    if (!row || row.archivedAt !== null || row.projectKey !== key) {
      throw new OrgError("A superior must be an agent of the same project, its manager chat or the PPM Assistant");
    }
    // Walk up from the new superior: reaching the member means the chain would loop.
    let next: string | null = row.superiorSessionId ? env.resolve(row.superiorSessionId) : null;
    for (let i = 0; next && next !== manager && i < MAX_CHAIN; i++) {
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

  return { project, nameForKey, memberOf, requireMember, title, icon, checkSuperior, checkDepartment, checkHead };
}
